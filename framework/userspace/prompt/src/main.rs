// SPDX-License-Identifier: GPL-2.0-only

//! Reads commands from the serial port and carries them out, see docs/console.md.

#![no_std]
#![no_main]

mod disk;
mod line;

use disk::Disk;
use line::{Input, Key, Line};
use runtime::{abi, Ring};

runtime::entry!(main);

const HELP: &[u8] = b"help               this list
echo <text>        print the text
uptime             time since the start of the machine
cpus [on|off <n>]  list the CPUs, or switch one on or off
disks              list the partitions
use <partition>    take the files from a partition, by its number or name
ls [folder]        list the files in a folder
cat <file>         print a file
run <program>      start a program of the system, or a file if there is a / in it
Ctrl-C ends a running program, and Ctrl-D ends what is typed for it.
";

/// The serial port. All that comes from files and programs goes through `show`.
#[derive(Clone, Copy)]
struct Terminal(u64);

impl Terminal {
    fn send(self, bytes: &[u8]) {
        if runtime::terminal_write(self.0, bytes).is_err() {
            runtime::exit(1);
        }
    }

    /// Prints text with the ends of lines that a terminal needs. Other control characters
    /// could do anything to the terminal, so they become question marks.
    fn show(self, text: &[u8]) {
        let mut piece = [0; 64];
        let mut length = 0;
        for &byte in text {
            let shown: &[u8] = match byte {
                b'\n' => b"\r\n",
                b'\r' => b"",
                b'\t' | b' '..=b'~' | 0x80.. => &[byte],
                _ => b"?",
            };
            if length + shown.len() > piece.len() {
                self.send(&piece[..length]);
                length = 0;
            }
            piece[length..length + shown.len()].copy_from_slice(shown);
            length += shown.len();
        }
        self.send(&piece[..length]);
    }

    fn show_number(self, mut number: u64) {
        let mut digits = [0; 20];
        let mut start = digits.len();
        loop {
            start -= 1;
            digits[start] = b'0' + (number % 10) as u8;
            number /= 10;
            if number == 0 {
                break;
            }
        }
        self.show(&digits[start..]);
    }

    fn show_error(self, code: i64) {
        self.show(match code {
            abi::ERR_NOT_FOUND => b"not found\n",
            abi::ERR_NOT_DIRECTORY => b"not a folder\n",
            disk::NOT_A_FILE => b"this is a folder\n",
            abi::ERR_ACCESS_DENIED => b"not allowed\n",
            abi::ERR_UNSUPPORTED => b"no file system that the kernel knows\n",
            abi::ERR_DEVICE => b"the disk has failed\n",
            abi::ERR_NO_MEMORY => b"no memory\n",
            abi::ERR_INVALID_ARGUMENT => b"this makes no sense\n",
            _ => {
                self.show(b"error ");
                self.show_number(code.unsigned_abs());
                b"\n"
            }
        });
    }
}

struct Prompt {
    terminal: Terminal,
    log: u64,
    initramfs: u64,
    cpus: u64,
    input: Input,
    disk: Disk,
}

impl Prompt {
    fn carry_out(&mut self, line: &[u8]) -> Result<(), i64> {
        let line = line.trim_ascii();
        let end = line.iter().position(|byte| *byte == b' ');
        let (command, rest) = line.split_at(end.unwrap_or(line.len()));
        let rest = rest.trim_ascii();
        match command {
            b"" => {}
            b"help" => self.terminal.show(HELP),
            b"echo" => {
                self.terminal.show(rest);
                self.terminal.show(b"\n");
            }
            b"uptime" => {
                let seconds = runtime::clock_read() / 1_000_000_000;
                for (number, unit) in [
                    (seconds / 3600, &b" h "[..]),
                    (seconds / 60 % 60, b" min "),
                    (seconds % 60, b" s\n"),
                ] {
                    self.terminal.show_number(number);
                    self.terminal.show(unit);
                }
            }
            b"cpus" => self.cpus(rest)?,
            b"disks" => self.disk.list_partitions(self.terminal)?,
            b"use" => self.disk.choose(rest)?,
            b"ls" => self.disk.list(self.terminal, rest)?,
            b"cat" => self.disk.print(self.terminal, rest)?,
            b"run" => self.run(rest)?,
            _ => self.terminal.show(b"unknown, try help\n"),
        }
        Ok(())
    }

    fn cpus(&mut self, order: &[u8]) -> Result<(), i64> {
        let terminal = self.terminal;
        let (_, in_use) = runtime::thread_cpus(abi::ALL_CPUS)?;
        if order.is_empty() {
            for cpu in 0..32 {
                let Ok((speed, cluster)) = runtime::cpu_info(cpu) else {
                    break;
                };
                terminal.show_number(cpu);
                terminal.show(if in_use >> cpu & 1 != 0 { b": on, " } else { b": off, " });
                terminal.show(b"speed ");
                terminal.show_number(speed);
                terminal.show(b", cluster ");
                terminal.show_number(cluster);
                terminal.show(b"\n");
            }
            return Ok(());
        }
        let (on, number) = match (order.strip_prefix(b"on "), order.strip_prefix(b"off ")) {
            (Some(number), _) => (true, number),
            (_, Some(number)) => (false, number),
            _ => return Err(abi::ERR_INVALID_ARGUMENT),
        };
        let number = core::str::from_utf8(number.trim_ascii()).ok();
        let cpu = number.and_then(|number| number.parse::<u64>().ok());
        let cpu = cpu.ok_or(abi::ERR_INVALID_ARGUMENT)?;
        runtime::cpu_info(cpu)?;
        let set = if on { in_use | 1 << cpu } else { in_use & !(1 << cpu) };
        let (_, now) = runtime::cpus_use(self.cpus, set)?;
        if now != set {
            terminal.show(b"the first one stays on\n");
        }
        Ok(())
    }

    /// Starts a program with the log and a channel to this terminal.
    fn run(&mut self, name: &[u8]) -> Result<(), i64> {
        let image = if name.contains(&b'/') {
            self.disk.load(name)?
        } else {
            runtime::initramfs_open(self.initramfs, name)?
        };
        let log = runtime::handle_duplicate(self.log, abi::RIGHT_WRITE | abi::RIGHT_TRANSFER)?;
        let (ours, theirs) = runtime::channel_create()?;
        let process = runtime::spawn(image, &[log, theirs], 0)?;
        let result = self.accompany(process, ours);
        let _ = runtime::handle_close(ours);
        let _ = runtime::handle_close(process);
        match result? {
            0 => {}
            code => {
                self.terminal.show(b"ended with ");
                self.terminal.show_number(code.unsigned_abs());
                self.terminal.show(b"\n");
            }
        }
        Ok(())
    }

    /// Passes lines to the program and prints what it answers, until it has ended.
    fn accompany(&mut self, process: u64, channel: u64) -> Result<i64, i64> {
        const END: u64 = 1;
        const ANSWER: u64 = 2;
        const TYPED: u64 = 3;
        const CANCELED: u64 = 4;
        const QUIET: u64 = 5;
        const PATIENCE: u64 = 6;
        const MILLISECOND: u64 = 1_000_000;

        let terminal = self.terminal;
        let mut ring = Ring::create(8)?;
        let mut answer = [0u8; abi::MAX_MESSAGE_BYTES];
        let mut line = Line::new();
        let mut code = None;
        let (mut answers, mut typing) = (true, false);
        // What was typed ahead for the prompt stays there while the program ends.
        let mut holding = false;
        let (mut closing, mut killed) = (false, false);
        let enter = |ring: &mut Ring| {
            if ring.enter(1).is_err() {
                // The kernel still has the address of the buffer above.
                runtime::exit(1);
            }
        };
        ring.push_process_wait(END, process);
        ring.push_read(ANSWER, channel, answer.as_mut_ptr() as u64, answer.len() as u64);
        // Its answers can still be on the way when the program has ended.
        while code.is_none() || answers {
            while !holding {
                let Some(key) = self.input.next() else {
                    break;
                };
                match line.press(terminal, key) {
                    Key::Enter => {
                        let mut text = [0; Line::ROOM + 1];
                        let length = line.bytes().len();
                        text[..length].copy_from_slice(line.bytes());
                        text[length] = b'\n';
                        // A program that has ended or does not listen has lost it.
                        let _ = runtime::channel_write(channel, &text[..=length], &[]);
                        line = Line::new();
                    }
                    Key::Interrupt => {
                        let _ = runtime::kill(process);
                        ring.push_cancel(CANCELED, ANSWER);
                        (closing, killed, holding) = (true, true, true);
                    }
                    Key::End => {
                        // Closing our end is how a program learns that nothing more comes, but it
                        // can then answer no more either, so it gets a moment for that.
                        let now = runtime::clock_read();
                        ring.push_wait_until(QUIET, now + 100 * MILLISECOND, 0);
                        ring.push_wait_until(PATIENCE, now + 1000 * MILLISECOND, 0);
                        holding = true;
                    }
                    Key::Other => {}
                }
            }
            if !typing && self.input.is_empty() {
                let (address, length) = self.input.buffer();
                typing = ring.push_read(TYPED, terminal.0, address, length);
            }
            enter(&mut ring);
            while let Some(done) = ring.pop_completion() {
                match done.id {
                    END => code = Some(done.length as i64),
                    ANSWER if done.status == 0 => {
                        terminal.show(&answer[..(done.length as usize).min(answer.len())]);
                        ring.push_read(ANSWER, channel, answer.as_mut_ptr() as u64, answer.len() as u64);
                        if closing {
                            ring.push_cancel(CANCELED, ANSWER);
                        }
                    }
                    ANSWER => {
                        answers = false;
                        let _ = runtime::handle_close(channel);
                    }
                    TYPED => {
                        typing = false;
                        match done.status {
                            0 => self.input.received(done.length as usize),
                            _ => runtime::exit(0),
                        }
                    }
                    QUIET => {
                        closing = true;
                        ring.push_cancel(CANCELED, ANSWER);
                    }
                    PATIENCE => holding = false,
                    _ => {}
                }
            }
        }
        while typing {
            ring.push_cancel(CANCELED, TYPED);
            enter(&mut ring);
            while let Some(done) = ring.pop_completion() {
                if done.id == TYPED {
                    typing = false;
                    if done.status == 0 {
                        self.input.received(done.length as usize);
                    }
                }
            }
        }
        ring.close();
        Ok(if killed { 0 } else { code.unwrap_or(0) })
    }
}

fn main(_argument: u64) -> ! {
    let log = abi::initial_handle(0);
    let terminal = Terminal(abi::initial_handle(1));
    let Ok(disk) = Disk::new(abi::initial_handle(3)) else {
        let _ = runtime::log_line(log, b"prompt: no memory\n");
        runtime::exit(1);
    };
    let mut prompt = Prompt {
        terminal,
        log,
        initramfs: abi::initial_handle(2),
        cpus: abi::initial_handle(4),
        input: Input::new(),
        disk,
    };
    terminal.show(b"\nSpellX. Type help for a list of commands.\n");
    loop {
        terminal.show(b"> ");
        let mut line = Line::new();
        loop {
            let Some(key) = prompt.input.next() else {
                // Nobody can type any more.
                if prompt.input.wait(terminal.0).is_err() {
                    runtime::exit(0);
                }
                continue;
            };
            match line.press(terminal, key) {
                Key::Enter => break,
                Key::Interrupt => {
                    line = Line::new();
                    break;
                }
                Key::End | Key::Other => {}
            }
        }
        if let Err(code) = prompt.carry_out(line.bytes()) {
            terminal.show_error(code);
        }
    }
}
