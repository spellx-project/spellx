// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(feature = "selftest")]
use alloc::boxed::Box;
use core::fmt::{self, Write};
#[cfg(feature = "selftest")]
use core::time::Duration;

use framework::arch;
use framework::executor;
#[cfg(feature = "selftest")]
use framework::timer::Timer;
use serial::Serial;

mod board {
    include!(concat!(env!("OUT_DIR"), "/board.rs"));
}

static CONSOLE: framework::spin::SpinLock<Option<board::Device>> =
    framework::spin::SpinLock::new(None);

fn console_write(bytes: &[u8]) {
    if let Some(mut guard) = CONSOLE.try_lock() {
        if let Some(device) = guard.as_mut() {
            let _ = executor::block_on(device.write(bytes));
        }
    }
}

struct ConsoleWriter;

impl fmt::Write for ConsoleWriter {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        framework::console::write(text.as_bytes());
        Ok(())
    }
}

fn print_args(args: fmt::Arguments<'_>) {
    let mut writer = ConsoleWriter;
    let _ = writer.write_fmt(args);
}

fn on_off(value: bool) -> &'static str {
    if value {
        "on"
    } else {
        "off"
    }
}

fn print_platform(memory: &framework::mm::MemoryInfo) {
    print_args(format_args!("boot: mode={}\n", arch::mode_name()));
    print_args(format_args!(
        "memory: total={} free={} reserved={}\n",
        memory.stats.total, memory.stats.free, memory.stats.reserved
    ));
    #[cfg(target_arch = "aarch64")]
    print_args(format_args!(
        "protections: wxn={} uxn={} pxn={} pan={}\n",
        on_off(memory.protections.wxn),
        on_off(memory.protections.uxn),
        on_off(memory.protections.pxn),
        on_off(memory.protections.pan)
    ));
    #[cfg(target_arch = "riscv64")]
    print_args(format_args!(
        "protections: wx={} sum={} mxr={} svpbmt={}\n",
        on_off(memory.protections.wxn),
        on_off(!memory.protections.sum_clear),
        on_off(!memory.protections.mxr_clear),
        on_off(memory.protections.svpbmt)
    ));
}

#[cfg(feature = "selftest")]
async fn selftest_echo() -> bool {
    framework::console::write(b"selftest: echo ready\n");
    let mut buffer = [0u8; 1];
    let result = {
        let mut guard = CONSOLE.lock();
        match guard.as_mut() {
            Some(device) => device.read(&mut buffer).await,
            None => Err(serial::SerialError::Unsupported),
        }
    };
    match result {
        Ok(1) => {
            if let Some(&byte) = buffer.first() {
                framework::console::write(b"selftest: echo ");
                framework::console::write(&[byte]);
                framework::console::write(b"\n");
                return true;
            }
            false
        }
        _ => false,
    }
}

#[cfg(feature = "selftest")]
async fn run_selftest() -> bool {
    let before_sleep = Timer::now();
    Timer::sleep(Duration::from_millis(100)).await;
    let after_sleep = Timer::now();
    let elapsed = after_sleep.saturating_sub(before_sleep);
    let sleep_ok = elapsed >= Duration::from_millis(95) && elapsed <= Duration::from_millis(1500);
    print_args(format_args!(
        "selftest: sleep elapsed_us={}\n",
        elapsed.as_micros()
    ));

    let echo_ok = selftest_echo().await;
    print_args(format_args!("selftest: echo ok={}\n", echo_ok));

    let before = framework::mm::frame::GLOBAL.stats();
    for iteration in 0u8..16 {
        let value = Box::new([iteration; 1024]);
        let kept = core::hint::black_box(value);
        drop(kept);
    }
    let after = framework::mm::frame::GLOBAL.stats();
    let alloc_ok = before.total == after.total
        && before.reserved == after.reserved
        && before.free == after.free;
    print_args(format_args!(
        "selftest: alloc total={} free={} reserved={} restored={}\n",
        after.total, after.free, after.reserved, alloc_ok
    ));

    sleep_ok && echo_ok && alloc_ok
}

fn kmain(context: framework::BootContext) -> ! {
    framework::trap::init();
    let log = framework::log::global();

    let memory = match framework::mm::kernel::init(&context) {
        Ok(memory) => memory,
        Err(error) => {
            log.error(format_args!("memory init failed: {error}"));
            let bytes = log.as_bytes();
            framework::console::write(bytes);
            let _ = framework::pstore::write_error_record(bytes);
            arch::halt();
        }
    };

    let (mut board, required_failure) = board::probe(context.devicetree(), log);
    if let Some(device) = board.serial.take() {
        *CONSOLE.lock() = Some(device);
        framework::console::set_writer(console_write);
    }

    if required_failure.is_some() {
        let bytes = log.as_bytes();
        if !bytes.is_empty() {
            framework::console::write(bytes);
        }
        let _ = framework::pstore::write_error_record(bytes);
        arch::halt();
    }

    let bytes = log.as_bytes();
    if !bytes.is_empty() {
        framework::console::write(bytes);
    }
    framework::console::write(b"SpellX\n");
    print_platform(&memory);

    #[cfg(feature = "selftest-wx")]
    {
        framework::console::write(b"selftest: writing kernel text\n");
        framework::mm::selftest_write_text();
    }

    #[cfg(not(feature = "selftest-wx"))]
    {
        if let Err(error) = framework::timer::init(context.devicetree()) {
            print_args(format_args!("timer: init failed: {error}\n"));
        }

        arch::enable_interrupts();

        #[cfg(feature = "selftest")]
        {
            let passed = executor::block_on(run_selftest());
            if passed {
                framework::console::write(b"SELFTEST PASS\n");
            } else {
                framework::console::write(b"SELFTEST FAIL\n");
            }
        }

        arch::halt()
    }
}

framework::entry!(kmain, board::DEVICETREE, board::DESCRIPTION);
