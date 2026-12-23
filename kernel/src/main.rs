// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(feature = "selftest")]
use alloc::boxed::Box;
use core::fmt::{self, Write};
#[cfg(any(feature = "selftest", feature = "a30s-probe", feature = "auto-reboot"))]
use core::time::Duration;

use framework::arch;
use framework::executor;
use framework::framebuffer::{FramebufferInfo, TextConsole};
#[cfg(any(feature = "selftest", feature = "a30s-probe", feature = "auto-reboot"))]
use framework::timer::Timer;
use serial::Serial;

mod board {
    include!(concat!(env!("OUT_DIR"), "/board.rs"));
}

static CONSOLE: framework::spin::SpinLock<Option<board::Device>> =
    framework::spin::SpinLock::new(None);
static FRAMEBUFFER: framework::spin::SpinLock<Option<TextConsole>> =
    framework::spin::SpinLock::new(None);

fn framebuffer_write(bytes: &[u8]) {
    if let Some(mut guard) = FRAMEBUFFER.try_lock() {
        if let Some(console) = guard.as_mut() {
            let _ = console.write_bytes(bytes);
        }
    }
}

fn console_write(bytes: &[u8]) {
    framebuffer_write(bytes);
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

#[cfg(any(feature = "a30s-probe", feature = "auto-reboot"))]
fn auto_reboot(prefix: &str) -> ! {
    let seconds = board::AUTO_REBOOT_SECONDS;
    print_args(format_args!("{prefix}: auto-reboot in {seconds}s\n"));
    Timer::busy_wait(Duration::from_secs(seconds));
    print_args(format_args!("{prefix}: resetting through PSCI\n"));
    if let Err(error) = framework::psci::system_reset() {
        print_args(format_args!("{prefix}: PSCI reset returned: {error}\n"));
    }
    arch::halt()
}

#[cfg(feature = "a30s-probe")]
fn run_probe(context: &framework::BootContext) -> ! {
    let mut line = [0u8; 128];
    let Some(len) = framework::boot::format_probe_line(
        &mut line,
        context.kernel_physical_base,
        context.entry_el,
        context.boot_dtb_pointer,
    ) else {
        print_args(format_args!(
            "probe: could not format runtime boot fields\n"
        ));
        arch::halt();
    };
    let bytes = line.get(..len).unwrap_or(&[]);
    let record = framework::pstore::write_record(bytes, framework::console::early_log());
    framework::console::write(bytes);
    if let Err(error) = record {
        print_args(format_args!("probe: ramoops record failed: {error}\n"));
        arch::halt();
    }
    print_args(format_args!("probe: ramoops record written\n"));
    auto_reboot("probe");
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
async fn run_selftest(has_serial: bool, timer_ready: bool) -> bool {
    let sleep_ok = if timer_ready {
        let before_sleep = Timer::now();
        Timer::sleep(Duration::from_millis(100)).await;
        let after_sleep = Timer::now();
        let elapsed = after_sleep.saturating_sub(before_sleep);
        let sleep_ok =
            elapsed >= Duration::from_millis(95) && elapsed <= Duration::from_millis(1500);
        print_args(format_args!(
            "selftest: sleep elapsed_us={}\n",
            elapsed.as_micros()
        ));
        sleep_ok
    } else {
        print_args(format_args!(
            "selftest: sleep skipped (timer unavailable)\n"
        ));
        false
    };

    let echo_ok = if has_serial {
        selftest_echo().await
    } else {
        print_args(format_args!("selftest: echo skipped (no serial)\n"));
        true
    };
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

    // The stock firmware devicetree hands over the display through
    // exynos,dpu_fb_handover, so fall back to the board devicetree geometry.
    if let Ok(mut console) = FramebufferInfo::from_dtb(context.devicetree())
        .or_else(|_| FramebufferInfo::from_dtb(board::DEVICETREE))
        .and_then(TextConsole::open)
    {
        if console.clear().is_ok() {
            *FRAMEBUFFER.lock() = Some(console);
            framework::console::set_writer(console_write);
        }
    }

    let (mut board, required_failure) = board::probe(context.devicetree(), log);
    let has_serial = board.serial.is_some();
    #[cfg(not(feature = "selftest"))]
    let _ = has_serial;
    if let Some(device) = board.serial.take() {
        *CONSOLE.lock() = Some(device);
        framework::console::set_writer(console_write);
    }
    if board.watchdog.is_some() {
        // Leave the S-Boot watchdog active: a hang still resets and ramoops survives.
        print_args(format_args!("watchdog: bound\n"));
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
    match framework::psci::init_from_dtb(context.devicetree()) {
        Ok(conduit) => print_args(format_args!("psci: conduit={conduit:?}\n")),
        Err(error) => print_args(format_args!("psci: {error}\n")),
    }
    print_platform(&memory);

    #[cfg(feature = "a30s-probe")]
    run_probe(&context);

    #[cfg(not(feature = "a30s-probe"))]
    {
        #[cfg(feature = "selftest-wx")]
        {
            framework::console::write(b"selftest: writing kernel text\n");
            framework::mm::selftest_write_text();
        }

        #[cfg(not(feature = "selftest-wx"))]
        {
            let timer_result = framework::timer::init(context.devicetree());
            #[cfg(feature = "selftest")]
            let timer_ready = match timer_result {
                Ok(()) => true,
                Err(error) => {
                    print_args(format_args!("timer: init failed: {error}\n"));
                    false
                }
            };
            #[cfg(not(feature = "selftest"))]
            if let Err(error) = timer_result {
                print_args(format_args!("timer: init failed: {error}\n"));
            }

            arch::enable_interrupts();

            #[cfg(feature = "selftest")]
            {
                match framework::psci::park_secondaries(context.devicetree()) {
                    Ok(report) => print_args(format_args!(
                        "selftest: park requested={} parked={} already_on={} failed={}\n",
                        report.requested, report.parked, report.already_on, report.failed
                    )),
                    Err(error) => print_args(format_args!("selftest: park skipped: {error}\n")),
                }
                let passed = executor::block_on(run_selftest(has_serial, timer_ready));
                let marker: &[u8] = if passed {
                    b"SELFTEST PASS\n"
                } else {
                    b"SELFTEST FAIL\n"
                };
                framework::console::write(marker);
                if let Err(error) =
                    framework::pstore::write_record(marker, framework::console::early_log())
                {
                    print_args(format_args!("ramoops: selftest record failed: {error}\n"));
                }
                if !has_serial {
                    if let Err(error) = framework::psci::system_reset() {
                        print_args(format_args!("psci: system reset failed: {error}\n"));
                        let _ = framework::pstore::write_error_record(marker);
                    }
                }
            }

            #[cfg(feature = "auto-reboot")]
            auto_reboot("boot");

            #[cfg(not(feature = "auto-reboot"))]
            arch::halt()
        }
    }
}

framework::entry!(kmain, board::DEVICETREE, board::DESCRIPTION);
