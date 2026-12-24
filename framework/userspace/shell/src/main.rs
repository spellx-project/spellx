// SPDX-License-Identifier: GPL-2.0-only

//! SpellX framebuffer console shell.

#![no_std]
#![no_main]

use runtime::abi;
use runtime::ipc;
use runtime::Surface;

runtime::entry!(main);

const BACKGROUND: u32 = 0xff10_1820;
const FOREGROUND: u32 = 0xffe0_f0ff;
const HIGHLIGHT: u32 = 0xff20_6080;
const PIXEL_FORMAT_A8R8G8B8: u32 = 1;

const COMMANDS: [ipc::shell::Command; 4] = [
    ipc::shell::Command::Help,
    ipc::shell::Command::Keys,
    ipc::shell::Command::Status,
    ipc::shell::Command::About,
];

const NAMES: [&[u8]; 4] = [b"help - list commands", b"keys - key map", b"status - shell state", b"about - spellx shell"];

fn output(log: u64, text: &[u8]) {
    let _ = runtime::log_line(log, text);
}

fn report_selection(events: &mut ipc::shell::ConsoleShellClient<runtime::ChannelTransport>, selected: usize) {
    if let Some(command) = COMMANDS.get(selected).copied() {
        let _ = events.select(command);
    }
}

fn run_command(
    log: u64,
    events: &mut ipc::shell::ConsoleShellClient<runtime::ChannelTransport>,
    selected: usize,
) {
    let Some(command) = COMMANDS.get(selected).copied() else {
        return;
    };
    let _ = events.run(command);
    match command {
        ipc::shell::Command::Help => output(log, b"shell: help: volume up/down selects, power runs\n"),
        ipc::shell::Command::Keys => output(log, b"shell: keys: volume up, volume down, power\n"),
        ipc::shell::Command::Status => output(log, b"shell: status: user console ready\n"),
        ipc::shell::Command::About => output(log, b"shell: about: spellx user shell\n"),
    }
}

fn draw_list(
    surface: &mut Surface,
    selected: usize,
    width: u32,
    list_x: u32,
    list_y: u32,
    row_height: u32,
    scale: u32,
) {
    let mut index = 0usize;
    while index < NAMES.len() {
        let Some(name) = NAMES.get(index) else {
            break;
        };
        let y = list_y.saturating_add((index as u32).saturating_mul(row_height));
        let row_background = if index == selected {
            HIGHLIGHT
        } else {
            BACKGROUND
        };
        surface.fill_rect(0, y, width, row_height, row_background);
        surface.draw_text(
            list_x,
            y.saturating_add(6),
            scale,
            name,
            FOREGROUND,
            row_background,
        );
        index += 1;
    }
}

fn draw_screen(
    surface: &mut Surface,
    selected: usize,
    mode: &ipc::display::Mode,
    scale: u32,
    list_y: u32,
    row_height: u32,
) {
    surface.fill_rect(0, 0, mode.width, mode.height, BACKGROUND);
    surface.draw_text(16, 16, scale, b"SpellX Shell", FOREGROUND, BACKGROUND);
    let footer_y = list_y.saturating_add(4u32.saturating_mul(row_height)).saturating_add(16);
    surface.draw_text(
        16,
        footer_y,
        scale,
        b"Volume Up/Down: select   Power: run",
        FOREGROUND,
        BACKGROUND,
    );
    draw_list(surface, selected, mode.width, 16, list_y, row_height, scale);
}

fn present(
    display: &mut ipc::display::DisplayClient<runtime::ChannelTransport>,
    events: &mut ipc::shell::ConsoleShellClient<runtime::ChannelTransport>,
    memory: u64,
    damage: ipc::display::Damage,
    full: bool,
) -> Result<(), ()> {
    let handle = runtime::handle_duplicate(memory, abi::RIGHT_READ | abi::RIGHT_TRANSFER)
        .map_err(|_| ())?;
    match display.present(handle, damage) {
        Ok(result) => {
            let _ = events.present(ipc::shell::PresentStats {
                full: u32::from(full),
                elapsed_us: result.elapsed_us,
                width: damage.width,
                height: damage.height,
            });
            Ok(())
        }
        Err(_) => {
            let _ = runtime::handle_close(handle);
            Err(())
        }
    }
}

fn main(arg: u64) -> ! {
    let log = abi::initial_handle(0);
    let display_handle = abi::initial_handle(1);
    let input_handle = abi::initial_handle(2);

    let mut events = ipc::shell::ConsoleShellClient::new(runtime::ChannelTransport::new(log));
    let mut display =
        ipc::display::DisplayClient::new(runtime::ChannelTransport::new(display_handle));
    let mode = match display.get_mode() {
        Ok(mode) => mode,
        Err(ipc::CallError::Transport(code)) => {
            if code == abi::ERR_ACCESS_DENIED {
                output(log, b"shell: display transport access denied\n");
            } else if code == abi::ERR_BAD_HANDLE {
                output(log, b"shell: display transport bad handle\n");
            } else if code == abi::ERR_PEER_CLOSED {
                output(log, b"shell: display transport peer closed\n");
            } else if code == abi::ERR_UNSUPPORTED {
                output(log, b"shell: display transport unsupported\n");
            } else {
                output(log, b"shell: display transport other\n");
            }
            runtime::exit(1);
        }
        Err(ipc::CallError::Decode(_)) => {
            output(log, b"shell: display decode error\n");
            runtime::exit(1);
        }
        Err(ipc::CallError::Encode(_)) => {
            output(log, b"shell: display encode error\n");
            runtime::exit(1);
        }
        Err(ipc::CallError::Remote(ipc::display::Error::Unsupported)) => {
            output(log, b"shell: display remote unsupported\n");
            runtime::exit(1);
        }
        Err(ipc::CallError::Remote(_)) => {
            output(log, b"shell: display remote other\n");
            runtime::exit(1);
        }
    };
    if mode.format != PIXEL_FORMAT_A8R8G8B8 {
        output(log, b"shell: unsupported pixel format\n");
        runtime::exit(1);
    }
    let Some(size) = usize::try_from(mode.stride)
        .ok()
        .and_then(|stride| stride.checked_mul(usize::try_from(mode.height).ok()?))
    else {
        output(log, b"shell: invalid mode\n");
        runtime::exit(1);
    };
    let memory = match runtime::memory_create(size) {
        Ok(handle) => handle,
        Err(_) => {
            output(log, b"shell: memory_create failed\n");
            runtime::exit(1);
        }
    };
    let address = match runtime::memory_map(memory) {
        Ok(address) => address,
        Err(_) => {
            output(log, b"shell: memory_map failed\n");
            runtime::exit(1);
        }
    };
    let Some(mut surface) = Surface::new(address, mode.width, mode.height, mode.stride) else {
        output(log, b"shell: surface failed\n");
        runtime::exit(1);
    };
    let scale = if mode.width >= 640 { 3 } else { 1 };
    let row_height = 8u32.saturating_mul(scale).saturating_add(20);
    let list_y = 16u32.saturating_add(8u32.saturating_mul(scale)).saturating_add(16);

    let _ = events.ready();
    let mut selected = 0usize;
    report_selection(&mut events, selected);
    draw_screen(&mut surface, selected, &mode, scale, list_y, row_height);
    let full_damage = ipc::display::Damage {
        x: 0,
        y: 0,
        width: mode.width,
        height: mode.height,
    };
    if present(&mut display, &mut events, memory, full_damage, true).is_err() {
        output(log, b"shell: present failed\n");
        runtime::exit(1);
    }
    if arg == 1 {
        output(log, b"shell: crash test\n");
        runtime::trigger_user_fault();
    }
    let damage = ipc::display::Damage {
        x: 0,
        y: list_y.saturating_sub(4),
        width: mode.width,
        height: 4u32.saturating_mul(row_height).saturating_add(8),
    };
    let mut input = ipc::input::InputClient::new(runtime::ChannelTransport::new(input_handle));
    loop {
        match input.next_event() {
            Ok(ipc::input::InputEvent::Key(event)) => {
                if event.state != ipc::input::KeyState::Pressed {
                    continue;
                }
                if event.code == ipc::input::KeyCode::VolumeUp.as_u32() {
                    selected = if selected == 0 {
                        COMMANDS.len() - 1
                    } else {
                        selected - 1
                    };
                    report_selection(&mut events, selected);
                    draw_list(&mut surface, selected, mode.width, 16, list_y, row_height, scale);
                    if present(&mut display, &mut events, memory, damage, false).is_err() {
                        output(log, b"shell: present failed\n");
                        runtime::exit(1);
                    }
                } else if event.code == ipc::input::KeyCode::VolumeDown.as_u32() {
                    selected = (selected + 1) % COMMANDS.len();
                    report_selection(&mut events, selected);
                    draw_list(&mut surface, selected, mode.width, 16, list_y, row_height, scale);
                    if present(&mut display, &mut events, memory, damage, false).is_err() {
                        output(log, b"shell: present failed\n");
                        runtime::exit(1);
                    }
                } else if event.code == ipc::input::KeyCode::Power.as_u32() {
                    run_command(log, &mut events, selected);
                }
            }
            Ok(ipc::input::InputEvent::Lost(_)) => {
                output(log, b"shell: input lost\n");
            }
            Err(ipc::EventError::Transport(abi::ERR_PEER_CLOSED)) => {
                let _ = events.input_closed();
                runtime::exit(0);
            }
            Err(_) => {
                output(log, b"shell: input error\n");
                runtime::exit(1);
            }
        }
    }
}
