// SPDX-License-Identifier: MIT OR Apache-2.0

#![allow(clippy::expect_used, clippy::indexing_slicing)]

#[path = "../generated/spellx_ipc.rs"]
#[rustfmt::skip]
mod ipc;

use ipc::display::{
    Damage, DisplayRequest, DisplayResponse, Error as DisplayError, MemoryReadHandle, Mode,
    PresentResult,
};
use ipc::input::{InputEvent, KeyEvent, KeyState, Lost};
use ipc::shell::{Command, ConsoleShellEvent, PresentStats};
use ipc::{DecodeError, MAX_MESSAGE_BYTES};

#[test]
fn every_declared_type_round_trips() {
    let mode = Mode {
        width: 720,
        height: 1560,
        stride: 2880,
        format: 1,
        flags: 0,
    };
    let mut buffer = [0u8; MAX_MESSAGE_BYTES];
    let len = mode.encode(&mut buffer).expect("mode");
    assert_eq!(Mode::decode(&buffer[..len]).expect("mode decode"), mode);

    let damage = Damage {
        x: 8,
        y: 16,
        width: 64,
        height: 32,
    };
    let len = damage.encode(&mut buffer).expect("damage");
    assert_eq!(
        Damage::decode(&buffer[..len]).expect("damage decode"),
        damage
    );

    let present = PresentResult { elapsed_us: 42 };
    let len = present.encode(&mut buffer).expect("present");
    assert_eq!(
        PresentResult::decode(&buffer[..len]).expect("present decode"),
        present
    );

    let key = KeyEvent {
        code: 1,
        state: KeyState::Pressed,
        timestamp: 123_456,
    };
    let len = key.encode(&mut buffer).expect("key");
    assert_eq!(KeyEvent::decode(&buffer[..len]).expect("key decode"), key);
    assert_eq!(KeyState::from_u32(0), Ok(KeyState::Released));
    assert_eq!(KeyState::Pressed.as_u32(), 1);

    let lost = Lost { dropped: 3 };
    let len = lost.encode(&mut buffer).expect("lost");
    assert_eq!(Lost::decode(&buffer[..len]).expect("lost decode"), lost);

    let stats = PresentStats {
        full: 1,
        elapsed_us: 900,
        width: 720,
        height: 1560,
    };
    let len = stats.encode(&mut buffer).expect("stats");
    assert_eq!(
        PresentStats::decode(&buffer[..len]).expect("stats decode"),
        stats
    );

    assert_eq!(Command::from_u32(2), Ok(Command::Status));
    assert_eq!(Command::Help.as_u32(), 0);
    assert_eq!(Command::About.as_str(), "about");
    assert_eq!(DisplayError::from_u32(2), Ok(DisplayError::AccessDenied));
    assert_eq!(DisplayError::AccessDenied.as_u32(), 2);
    assert_eq!(DisplayError::from_u32(99), Err(DecodeError::InvalidEnum));
}

#[test]
fn requests_and_responses_round_trip() {
    let mut buffer = [0u8; MAX_MESSAGE_BYTES];
    let get_mode = DisplayRequest::GetMode;
    let len = get_mode.encode(&mut buffer).expect("request");
    assert_eq!(
        DisplayRequest::decode(&buffer[..len], 0).expect("decode"),
        get_mode
    );

    let present = DisplayRequest::Present {
        buffer: MemoryReadHandle { index: 0 },
        damage: Damage {
            x: 0,
            y: 0,
            width: 320,
            height: 240,
        },
    };
    let len = present.encode(&mut buffer).expect("present request");
    assert_eq!(
        DisplayRequest::decode(&buffer[..len], 1).expect("decode"),
        present
    );
    assert_eq!(
        DisplayRequest::decode(&buffer[..len], 0),
        Err(DecodeError::InvalidHandle)
    );

    let response = DisplayResponse::Present(Ok(PresentResult { elapsed_us: 15 }));
    let len = response.encode(&mut buffer).expect("response");
    assert_eq!(
        DisplayResponse::decode(&buffer[..len]).expect("decode"),
        response
    );
    let response = DisplayResponse::GetMode(Err(DisplayError::Unsupported));
    let len = response.encode(&mut buffer).expect("response");
    assert_eq!(
        DisplayResponse::decode(&buffer[..len]).expect("decode"),
        response
    );
}

#[test]
fn events_round_trip() {
    let mut buffer = [0u8; MAX_MESSAGE_BYTES];
    for event in [
        InputEvent::Key(KeyEvent {
            code: 2,
            state: KeyState::Released,
            timestamp: 99,
        }),
        InputEvent::Lost(Lost { dropped: 7 }),
    ] {
        let len = event.encode(&mut buffer).expect("event");
        assert_eq!(InputEvent::decode(&buffer[..len]).expect("decode"), event);
    }
    for event in [
        ConsoleShellEvent::Ready,
        ConsoleShellEvent::Select(Command::Keys),
        ConsoleShellEvent::Run(Command::Status),
        ConsoleShellEvent::InputClosed,
        ConsoleShellEvent::Present(PresentStats {
            full: 0,
            elapsed_us: 5,
            width: 32,
            height: 16,
        }),
    ] {
        let len = event.encode(&mut buffer).expect("shell event");
        assert_eq!(
            ConsoleShellEvent::decode(&buffer[..len]).expect("decode"),
            event
        );
    }
}

#[test]
fn truncated_corrupted_and_random_messages_never_panic() {
    let mut valid = [0u8; MAX_MESSAGE_BYTES];
    let length = DisplayRequest::Present {
        buffer: MemoryReadHandle { index: 0 },
        damage: Damage {
            x: 1,
            y: 2,
            width: 3,
            height: 4,
        },
    }
    .encode(&mut valid)
    .expect("encode");
    for cut in 0..length {
        assert!(DisplayRequest::decode(&valid[..cut], 1).is_err());
    }
    for index in 0..length {
        let mut corrupted = valid;
        if let Some(byte) = corrupted.get_mut(index) {
            *byte ^= 0x5a;
        }
        let _ = DisplayRequest::decode(&corrupted[..length], 1);
    }

    let mut state = 0x1234_5678_9abc_def0u64;
    for length in 0..=MAX_MESSAGE_BYTES {
        let mut bytes = [0u8; MAX_MESSAGE_BYTES];
        for slot in bytes.iter_mut().take(length) {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            *slot = (state >> 33) as u8;
        }
        let _ = DisplayRequest::decode(&bytes[..length], 1);
        let _ = DisplayResponse::decode(&bytes[..length]);
        let _ = InputEvent::decode(&bytes[..length]);
        let _ = ConsoleShellEvent::decode(&bytes[..length]);
    }
}
