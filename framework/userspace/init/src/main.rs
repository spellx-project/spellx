// SPDX-License-Identifier: GPL-2.0-only

//! SpellX init: starts the menu for the screen and the prompt for the serial port, and starts them
//! again when they crash.

#![no_std]
#![no_main]

use runtime::{abi, ipc, Ring};

runtime::entry!(main);

const MAX_RESTARTS: u32 = 3;

fn fail(log: u64, message: &[u8]) -> ! {
    let _ = runtime::log_line(log, message);
    runtime::exit(1)
}

/// What `init` has got from the kernel.
struct Handles {
    log: u64,
    initramfs: u64,
    display: u64,
    input: u64,
    disks: u64,
    cpus: u64,
    terminal: u64,
}

/// A program that runs as long as `init`.
struct Service {
    name: &'static [u8],
    /// What it gets, with the rights for that.
    handles: [(u64, u32); 5],
    argument: u64,
    process: Option<u64>,
    restarts: u32,
}

impl Service {
    fn start(&mut self, initramfs: u64) -> Result<u64, i64> {
        let image = runtime::initramfs_open(initramfs, self.name)?;
        let mut handles = [0; 5];
        let mut count = 0;
        for (handle, rights) in self.handles.iter().filter(|(_, rights)| *rights != 0) {
            match runtime::handle_duplicate(*handle, *rights) {
                Ok(duplicate) => handles[count] = duplicate,
                Err(error) => {
                    close_all(&handles[..count]);
                    return Err(error);
                }
            }
            count += 1;
        }
        let process = runtime::spawn(image, &handles[..count], self.argument)
            .inspect_err(|_| close_all(&handles[..count]))?;
        // Only the first start is a test of what happens after a crash.
        self.argument = 0;
        self.process = Some(process);
        Ok(process)
    }
}

fn close_all(handles: &[u64]) {
    for handle in handles {
        let _ = runtime::handle_close(*handle);
    }
}

fn has_screen(display: u64) -> bool {
    let mut display = ipc::display::DisplayClient::new(runtime::ChannelTransport::new(display));
    display.get_mode().is_ok()
}

/// Starts `hello` and talks to it.
fn greet(log: u64, initramfs: u64) -> Result<(), i64> {
    let (ours, theirs) = runtime::channel_create()?;
    let its_log = runtime::handle_duplicate(log, abi::RIGHT_WRITE | abi::RIGHT_TRANSFER)?;
    let image = runtime::initramfs_open(initramfs, b"hello")?;
    let hello = runtime::spawn(image, &[its_log, theirs], 0)?;

    runtime::channel_write(ours, b"init\n", &[])?;
    let mut answer = [0; 64];
    for expected in [&b"hello, "[..], &b"init\n"[..]] {
        let (length, _) = runtime::channel_read(ours, &mut answer, &mut [])?;
        if &answer[..length] != expected {
            return Err(abi::ERR_INVALID_ARGUMENT);
        }
        runtime::log_line(log, expected)?;
    }

    // Without the other end of its channel, the program ends.
    runtime::handle_close(ours)?;
    let code = runtime::process_wait(hello)?;
    runtime::handle_close(hello)?;
    if code == 0 { Ok(()) } else { Err(code) }
}

fn supervise(handles: &Handles, test_crash: bool) -> ! {
    const PASS_ON: u32 = abi::RIGHT_TRANSFER;
    let log = handles.log;
    let menu = Service {
        name: b"shell",
        handles: [
            (log, abi::RIGHT_WRITE | PASS_ON),
            (handles.display, abi::RIGHT_READ | abi::RIGHT_WRITE | PASS_ON),
            (handles.input, abi::RIGHT_READ | PASS_ON),
            (0, 0),
            (0, 0),
        ],
        argument: u64::from(test_crash),
        process: None,
        restarts: 0,
    };
    let prompt = Service {
        name: b"prompt",
        handles: [
            (log, abi::RIGHT_WRITE | abi::RIGHT_DUPLICATE | PASS_ON),
            (handles.terminal, abi::RIGHT_READ | abi::RIGHT_WRITE | PASS_ON),
            (handles.initramfs, abi::RIGHT_READ | PASS_ON),
            (handles.disks, abi::RIGHT_READ | abi::RIGHT_EXECUTE | PASS_ON),
            (handles.cpus, abi::RIGHT_WRITE | PASS_ON),
        ],
        argument: 0,
        process: None,
        restarts: 0,
    };
    let mut services = [
        has_screen(handles.display).then_some(menu),
        runtime::handle_rights(handles.terminal).is_ok().then_some(prompt),
    ];

    let Ok(mut ring) = Ring::create(8) else {
        fail(log, b"init: no ring\n");
    };
    let mut running = 0;
    for (id, service) in services.iter_mut().enumerate() {
        let Some(service) = service else {
            continue;
        };
        start(service, handles, &mut ring, id);
        running += 1;
    }
    if running == 0 {
        fail(log, b"init: neither a screen nor a serial port\n");
    }
    while running != 0 {
        if ring.enter(1).is_err() {
            fail(log, b"init: wait failed\n");
        }
        while let Some(end) = ring.pop_completion() {
            let id = end.id as usize;
            let Some(Some(service)) = services.get_mut(id) else {
                continue;
            };
            if let Some(process) = service.process.take() {
                let _ = runtime::handle_close(process);
            }
            if end.status == 0 && end.length == 0 {
                say(log, service.name, b" exited\n");
                running -= 1;
                continue;
            }
            say(log, service.name, b" crashed\n");
            service.restarts += 1;
            if service.restarts > MAX_RESTARTS {
                fail(log, b"init: restart limit\n");
            }
            say(log, service.name, b" restart\n");
            start(service, handles, &mut ring, id);
        }
    }
    runtime::exit(0)
}

fn start(service: &mut Service, handles: &Handles, ring: &mut Ring, id: usize) {
    let started = service.start(handles.initramfs);
    if !started.is_ok_and(|process| ring.push_process_wait(id as u64, process)) {
        say(handles.log, service.name, b" spawn failed\n");
        runtime::exit(1);
    }
}

/// Logs one line, `init: <name><what>`.
fn say(log: u64, name: &[u8], what: &[u8]) {
    let mut line = [0; 64];
    let mut length = 0;
    for part in [b"init: ", name, what] {
        line[length..length + part.len()].copy_from_slice(part);
        length += part.len();
    }
    let _ = runtime::log_line(log, &line[..length]);
}

fn legacy_handshake(log: u64, initramfs: u64) -> ! {
    let _ = runtime::log_line(log, b"user: init started\n");

    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => fail(log, b"user: init failed: channel_create\n"),
    };
    let event = match runtime::event_create() {
        Ok(handle) => handle,
        Err(_) => fail(log, b"user: init failed: event_create\n"),
    };
    let reduced = match runtime::handle_duplicate(event, abi::RIGHT_SIGNAL | abi::RIGHT_TRANSFER) {
        Ok(handle) => handle,
        Err(_) => fail(log, b"user: init failed: handle_duplicate\n"),
    };
    let child_image = match runtime::initramfs_open(initramfs, b"child") {
        Ok(handle) => handle,
        Err(_) => fail(log, b"user: init failed: initramfs_open\n"),
    };
    let child = match runtime::spawn(child_image, &[b], 0) {
        Ok(handle) => handle,
        Err(_) => fail(log, b"user: init failed: spawn\n"),
    };
    let _ = runtime::log_line(log, b"user: init spawned child\n");
    if runtime::channel_write(a, b"hello", &[reduced]).is_err() {
        fail(log, b"user: init failed: channel_write\n");
    }
    let _ = runtime::log_line(log, b"user: init sent message with handle\n");

    let mut reply = [0u8; 64];
    let mut reply_handles = [0u64; abi::MAX_MESSAGE_HANDLES];
    let (bytes, handle_count) = match runtime::channel_read(a, &mut reply, &mut reply_handles) {
        Ok(value) => value,
        Err(_) => fail(log, b"user: init failed: reply read\n"),
    };
    if bytes != 4 || handle_count != 0 || reply.get(..4) != Some(b"pong".as_slice()) {
        fail(log, b"user: init failed: bad reply\n");
    }
    let _ = runtime::log_line(log, b"user: init got reply\n");

    if runtime::event_wait(event).is_err() {
        fail(log, b"user: init failed: event_wait\n");
    }
    let mut close_buffer = [0u8; 8];
    let mut close_handles = [0u64; abi::MAX_MESSAGE_HANDLES];
    match runtime::channel_read(a, &mut close_buffer, &mut close_handles) {
        Err(abi::ERR_PEER_CLOSED) => {}
        _ => fail(log, b"user: init failed: expected peer close\n"),
    }
    let _ = runtime::log_line(log, b"user: init saw peer close\n");
    match runtime::process_wait(child) {
        Ok(0) => {}
        Ok(_) => fail(log, b"user: init failed: child status\n"),
        Err(_) => fail(log, b"user: init failed: process_wait\n"),
    }
    let _ = runtime::log_line(log, b"user: init child exited\n");
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(event);
    if greet(log, initramfs).is_err() {
        fail(log, b"user: init failed: hello\n");
    }
    let _ = runtime::log_line(log, b"user: init exiting\n");
    runtime::exit(0)
}

fn main(arg: u64) -> ! {
    let handles = Handles {
        log: abi::initial_handle(0),
        initramfs: abi::initial_handle(1),
        display: abi::initial_handle(2),
        input: abi::initial_handle(3),
        disks: abi::initial_handle(4),
        cpus: abi::initial_handle(5),
        // Only with a serial port.
        terminal: abi::initial_handle(6),
    };
    let _ = runtime::log_line(handles.log, b"init: started\n");
    match arg {
        7 => legacy_handshake(handles.log, handles.initramfs),
        _ => supervise(&handles, arg == 1),
    }
}
