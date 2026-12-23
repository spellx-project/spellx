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

#[cfg(feature = "selftest")]
mod elf;
#[cfg(feature = "selftest")]
mod userland;

mod board {
    include!(concat!(env!("OUT_DIR"), "/board.rs"));
}

#[cfg(feature = "selftest")]
mod user_images {
    include!(concat!(env!("OUT_DIR"), "/user_images.rs"));
}

#[cfg(all(
    feature = "galaxy-a30s",
    any(feature = "a30s-probe", feature = "selftest")
))]
mod a30s_recovery {
    use core::sync::atomic::{fence, Ordering};

    use framework::fdt::Fdt;
    use framework::mmio::{MmioRegion, Register32};
    use framework::pstore::{PstoreError, RamoopsRegion};
    use s3c2410_wdt::{S3c2410Wdt, Watchdog};

    // Samsung Exynos 7885 reboot interface, from the Samsung 4.4 kernel tree:
    // drivers/staging/samsung/sec_reboot.c sets PMU INFORM2 to SEC_POWER_RESET
    // and PMU INFORM3 to the reset reason for recovery/download; its
    // include/linux/sec_ext.h defines INFORM2 at 0x0808 and INFORM3 at 0x080c.
    // drivers/soc/samsung/exynos-reboot.c also writes SYSIP_DAT0 (0x0810) with
    // REBOOT_MODE_RECOVERY (0xff). arch/arm64/boot/dts/exynos/exynos7885.dtsi
    // sets pmu_base = <0x11c80000>; the A30s live firmware devicetree exposes
    // the same base at /reboot/pmu_base and /system-controller@11c80000.
    const EXYNOS_PMU_INFORM2: Register32<0x0808> = Register32::new();
    const EXYNOS_PMU_INFORM3: Register32<0x080C> = Register32::new();
    const EXYNOS_PMU_SYSIP_DAT0: Register32<0x0810> = Register32::new();
    const EXYNOS_PMU_SWRESET: Register32<0x0400> = Register32::new();
    const SEC_POWER_RESET: u32 = 0x1234_5678;
    const SEC_RESET_REASON_RECOVERY: u32 = 0x1234_5674;
    const REBOOT_MODE_RECOVERY: u32 = 0xFF;

    // Samsung clk-exynos7885.c defines OSCCLK ("fin_pll") as 26 MHz. The
    // A30s watchdog node names this clock as rate_watchdog and timeout-sec=30.
    const OSCCLK_HZ: u32 = 26_000_000;

    // TWRP on this phone reports these ramoops parameters through
    // /sys/module/ramoops/parameters: mem_address=0x92400000,
    // mem_size=0x8000, record_size=0x4000, pmsg_size=0x4000,
    // console_size=0. The Samsung 4.4 ramoops layout places the pmsg
    // persistent_ram zone immediately after the record zone.
    const TWRP_RAMOOPS_RECORD_SIZE: usize = 0x4000;
    const TWRP_RAMOOPS_PMSG_BASE: usize = 0x9240_0000 + TWRP_RAMOOPS_RECORD_SIZE;
    const TWRP_RAMOOPS_PMSG_SIZE: usize = 0x4000;

    fn with_recovery_fdt<T>(
        dtb: &'static [u8],
        inspect: impl FnOnce(&Fdt<'static>) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let mut fdt: Fdt<'static> = Fdt::empty();
        fdt.parse_into(dtb).map_err(|_| "invalid devicetree")?;
        inspect(&fdt)
    }

    fn pmu_region(dtb: &'static [u8]) -> Result<MmioRegion, &'static str> {
        with_recovery_fdt(dtb, |fdt| {
            let reboot = fdt
                .nodes()
                .find(|node| {
                    node.compatibles()
                        .any(|compatible| compatible == "exynos,reboot")
                })
                .ok_or("missing exynos,reboot node")?;
            let pmu_base = reboot.u32_property("pmu_base").ok_or("missing pmu_base")? as usize;
            let pmu = fdt
                .nodes()
                .find(|node| {
                    node.compatibles()
                        .any(|compatible| compatible == "samsung,exynos7885-pmu")
                })
                .ok_or("missing exynos7885 PMU node")?;
            let region = pmu.mmio().ok_or("missing PMU MMIO region")?;
            if region.base() != pmu_base {
                return Err("PMU base does not match reboot node");
            }
            Ok(region)
        })
    }

    pub fn set_recovery_reason(dtb: &'static [u8]) -> Result<(), &'static str> {
        let region = pmu_region(dtb)?;
        EXYNOS_PMU_INFORM2
            .write(&region, SEC_POWER_RESET)
            .map_err(|_| "PMU INFORM2 write failed")?;
        EXYNOS_PMU_INFORM3
            .write(&region, SEC_RESET_REASON_RECOVERY)
            .map_err(|_| "PMU INFORM3 write failed")?;
        EXYNOS_PMU_SYSIP_DAT0
            .write(&region, REBOOT_MODE_RECOVERY)
            .map_err(|_| "PMU SYSIP_DAT0 write failed")?;
        fence(Ordering::SeqCst);
        Ok(())
    }

    pub fn software_reset(dtb: &'static [u8]) -> Result<(), &'static str> {
        let region = pmu_region(dtb)?;
        EXYNOS_PMU_SWRESET
            .write(&region, 1)
            .map_err(|_| "PMU SWRESET write failed")?;
        fence(Ordering::SeqCst);
        Ok(())
    }

    pub fn arm_watchdog(dtb: &'static [u8]) -> Result<u32, &'static str> {
        let (resources, timeout_sec) = with_recovery_fdt(dtb, |fdt| {
            let watchdog = fdt
                .nodes()
                .find(|node| {
                    node.compatibles()
                        .any(|compatible| compatible == "samsung,exynos8-wdt")
                })
                .ok_or("missing watchdog node")?;
            let timeout_sec = watchdog.u32_property("timeout-sec").unwrap_or(30);
            Ok((watchdog.resources(), timeout_sec))
        })?;
        let mut driver = S3c2410Wdt::probe(resources).map_err(|_| "watchdog probe failed")?;
        driver
            .configure(OSCCLK_HZ, timeout_sec)
            .map_err(|_| "watchdog configure failed")?;
        framework::executor::block_on(driver.start()).map_err(|_| "watchdog start failed")?;
        Ok(timeout_sec)
    }

    pub fn write_twrp_pmsg(message: &[u8], log: &[u8]) -> Result<(), PstoreError> {
        let region = RamoopsRegion::new(
            TWRP_RAMOOPS_PMSG_BASE,
            TWRP_RAMOOPS_PMSG_SIZE,
            TWRP_RAMOOPS_PMSG_SIZE,
            0,
        );
        region.write_panic_record(message, log)
    }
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

#[cfg(all(feature = "auto-reboot", not(feature = "a30s-probe")))]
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
    #[cfg(all(feature = "galaxy-a30s", feature = "a30s-probe"))]
    match a30s_recovery::write_twrp_pmsg(bytes, framework::console::early_log()) {
        Ok(()) => print_args(format_args!("probe: TWRP pmsg record written\n")),
        Err(error) => print_args(format_args!("probe: TWRP pmsg record failed: {error}\n")),
    }
    let seconds = board::AUTO_REBOOT_SECONDS;
    print_args(format_args!("probe: auto-reboot in {seconds}s\n"));
    Timer::busy_wait(Duration::from_secs(seconds));
    print_args(format_args!("probe: delay complete\n"));
    #[cfg(all(feature = "galaxy-a30s", feature = "a30s-probe"))]
    {
        if let Err(error) = a30s_recovery::write_twrp_pmsg(
            b"probe: delay complete\n",
            framework::console::early_log(),
        ) {
            print_args(format_args!(
                "probe: TWRP pmsg delay record failed: {error}\n"
            ));
        }
        if let Err(error) = a30s_recovery::set_recovery_reason(context.devicetree()) {
            print_args(format_args!("probe: recovery reason failed: {error}\n"));
        }
    }
    #[cfg(all(feature = "galaxy-a30s", feature = "a30s-probe"))]
    {
        print_args(format_args!("probe: resetting through PMU SWRESET\n"));
        if let Err(error) = a30s_recovery::software_reset(context.devicetree()) {
            print_args(format_args!("probe: PMU software reset failed: {error}\n"));
            if let Err(error) = a30s_recovery::write_twrp_pmsg(
                b"probe: PMU reset failed, requesting PSCI reset\n",
                framework::console::early_log(),
            ) {
                print_args(format_args!(
                    "probe: TWRP pmsg fallback record failed: {error}\n"
                ));
            }
            print_args(format_args!("probe: resetting through PSCI\n"));
            if let Err(error) = framework::psci::system_reset() {
                print_args(format_args!("probe: PSCI reset returned: {error}\n"));
            }
        }
    }
    #[cfg(not(all(feature = "galaxy-a30s", feature = "a30s-probe")))]
    {
        print_args(format_args!("probe: resetting through PSCI\n"));
        if let Err(error) = framework::psci::system_reset() {
            print_args(format_args!("probe: PSCI reset returned: {error}\n"));
        }
    }
    arch::halt()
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
        let frequency_hz = Timer::frequency_hz();
        let interrupts_before = Timer::interrupt_count();
        let before_sleep = Timer::now();
        Timer::sleep(Duration::from_millis(100)).await;
        let after_sleep = Timer::now();
        let elapsed = after_sleep.saturating_sub(before_sleep);
        let interrupts = Timer::interrupt_count().saturating_sub(interrupts_before);
        let sleep_ok = elapsed >= Duration::from_millis(95)
            && elapsed <= Duration::from_millis(1500)
            && interrupts > 0;
        print_args(format_args!(
            "selftest: timer frequency_hz={frequency_hz} interrupts={interrupts}\n"
        ));
        print_args(format_args!(
            "selftest: sleep elapsed_us={} pass={sleep_ok}\n",
            elapsed.as_micros(),
        ));
        sleep_ok
    } else {
        print_args(format_args!(
            "selftest: timer frequency_hz=0 interrupts=0\n"
        ));
        print_args(format_args!(
            "selftest: sleep skipped (timer unavailable) pass=false\n"
        ));
        false
    };

    let echo_ok = if has_serial {
        selftest_echo().await
    } else {
        print_args(format_args!("selftest: echo skipped (no serial)\n"));
        true
    };
    print_args(format_args!(
        "selftest: echo ok={} skipped={} pass={}\n",
        echo_ok, !has_serial, echo_ok
    ));

    let intervals_ok = if timer_ready {
        let intervals = framework::timer::interval_test(4, Duration::from_millis(2)).await;
        print_args(format_args!(
            "selftest: timer interval ticks={} observed={} period_ticks={} min_ticks={} max_ticks={} mean_ticks={} spread_ticks={} off_count={} missing={} pass={}\n",
            intervals.ticks,
            intervals.observed,
            intervals.period_ticks,
            intervals.min_ticks,
            intervals.max_ticks,
            intervals.mean_ticks,
            intervals.spread_ticks,
            intervals.off_count,
            intervals.missing,
            intervals.pass
        ));
        intervals.pass
    } else {
        print_args(format_args!(
            "selftest: timer interval skipped (timer unavailable) pass=false\n"
        ));
        false
    };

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
        "selftest: alloc total={} free={} reserved={} restored={} pass={}\n",
        after.total, after.free, after.reserved, alloc_ok, alloc_ok
    ));

    userland::init_trap_handler();
    userland::warm_up();
    let user_frames_before = framework::mm::frame::GLOBAL.stats();
    let user_init_ok =
        userland::run_init_scenario(user_images::INIT_IMAGE, user_images::CHILD_IMAGE);
    print_args(format_args!("selftest: user init pass={user_init_ok}\n"));
    let user_selftest_ok = userland::run_selftest_child(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: user selftests pass={user_selftest_ok}\n"
    ));
    let user_fault_ok = userland::run_fault_child(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: user fault isolation pass={user_fault_ok}\n"
    ));
    let user_frames_after = framework::mm::frame::GLOBAL.stats();
    let user_frames_ok = user_frames_before.total == user_frames_after.total
        && user_frames_before.reserved == user_frames_after.reserved
        && user_frames_before.free == user_frames_after.free;
    print_args(format_args!(
        "selftest: user frames total={} free={} reserved={} restored={} pass={}\n",
        user_frames_after.total,
        user_frames_after.free,
        user_frames_after.reserved,
        user_frames_ok,
        user_frames_ok
    ));

    let stack_size = framework::stack::size();
    let stack_peak = framework::stack::peak_used();
    let stack_ok =
        stack_size > 0 && stack_size <= 64 * 1024 && stack_peak > 0 && stack_peak <= stack_size;
    print_args(format_args!(
        "selftest: stack size={} peak={} pass={}\n",
        stack_size, stack_peak, stack_ok
    ));

    sleep_ok
        && echo_ok
        && intervals_ok
        && alloc_ok
        && stack_ok
        && user_init_ok
        && user_selftest_ok
        && user_fault_ok
        && user_frames_ok
}

#[cfg(all(
    feature = "galaxy-a30s",
    any(feature = "a30s-probe", feature = "selftest")
))]
fn probe_checkpoint(context: &framework::BootContext, label: &[u8]) {
    let mut line = [0u8; 128];
    let Some(len) = framework::boot::format_probe_line(
        &mut line,
        context.kernel_physical_base,
        context.entry_el,
        context.boot_dtb_pointer,
    ) else {
        return;
    };
    let Some(bytes) = line.get(..len) else {
        return;
    };
    let _ = a30s_recovery::write_twrp_pmsg(bytes, label);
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

    #[cfg(all(feature = "galaxy-a30s", feature = "selftest"))]
    let mut watchdog_timeout: Option<u32> = None;

    #[cfg(all(
        feature = "galaxy-a30s",
        any(feature = "a30s-probe", feature = "selftest")
    ))]
    probe_checkpoint(&context, b"\ncheckpoint: mm_ready\n");

    #[cfg(all(
        feature = "galaxy-a30s",
        any(feature = "a30s-probe", feature = "selftest")
    ))]
    {
        if let Some(region) = context.board.probe_pmsg {
            framework::pstore::install_current_ramoops(Some(region));
        }
        probe_checkpoint(&context, b"\ncheckpoint: prepare_start\n");
        match a30s_recovery::set_recovery_reason(context.devicetree()) {
            Ok(()) => log.error(format_args!("a30s recovery: reason set")),
            Err(error) => log.error(format_args!("a30s recovery reason failed: {error}")),
        }
        probe_checkpoint(&context, b"\ncheckpoint: reason_done\n");
        match a30s_recovery::arm_watchdog(context.devicetree()) {
            Ok(timeout_sec) => {
                log.error(format_args!(
                    "a30s recovery: watchdog armed timeout_sec={timeout_sec}"
                ));
                #[cfg(feature = "selftest")]
                {
                    watchdog_timeout = Some(timeout_sec);
                }
            }
            Err(error) => log.error(format_args!("a30s watchdog setup failed: {error}")),
        }
        probe_checkpoint(&context, b"\ncheckpoint: watchdog_done\n");
    }
    #[cfg(all(
        feature = "galaxy-a30s",
        any(feature = "a30s-probe", feature = "selftest")
    ))]
    probe_checkpoint(&context, b"\ncheckpoint: prepare_ready\n");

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
    #[cfg(all(
        feature = "galaxy-a30s",
        any(feature = "a30s-probe", feature = "selftest")
    ))]
    probe_checkpoint(&context, b"\ncheckpoint: framebuffer_ready\n");

    let (mut board, required_failure) = board::probe(context.devicetree(), log);
    let watchdog_bound = board.watchdog.is_some();
    let has_serial = board.serial.is_some();
    #[cfg(not(feature = "selftest"))]
    let _ = has_serial;
    if let Some(device) = board.serial.take() {
        *CONSOLE.lock() = Some(device);
        framework::console::set_writer(console_write);
    }
    if watchdog_bound {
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
                print_args(format_args!(
                    "selftest: boot runtime_base=0x{:x} entry_el={} dtb_pointer=0x{:x}\n",
                    context.kernel_physical_base, context.entry_el, context.boot_dtb_pointer
                ));
                print_args(format_args!(
                    "selftest: memory regions={}\n",
                    context.memory_map.len()
                ));
                for region in context.memory_map.regions() {
                    print_args(format_args!(
                        "selftest: memory base=0x{:x} len=0x{:x}\n",
                        region.base, region.len
                    ));
                }
                let controller_ready = framework::irq::controller_ready();
                match framework::irq::controller_info() {
                    Some(info) => print_args(format_args!(
                        "selftest: irq controller={} version={} grouping={} pass={}\n",
                        info.name, info.version, info.grouping, controller_ready
                    )),
                    None => print_args(format_args!(
                        "selftest: irq controller=none version=0 grouping=none pass=false\n"
                    )),
                }

                let mut platform_ok = controller_ready;
                match framework::psci::park_secondaries(context.devicetree()) {
                    Ok(report) => {
                        let park_ok = report.failed == 0
                            && report.requested == report.parked + report.already_on;
                        print_args(format_args!(
                            "selftest: park requested={} parked={} already_on={} failed={} pass={}\n",
                            report.requested,
                            report.parked,
                            report.already_on,
                            report.failed,
                            park_ok
                        ));
                        platform_ok &= park_ok;
                    }
                    Err(error) => {
                        print_args(format_args!("selftest: park skipped: {error}\n"));
                    }
                }
                let mut passed = executor::block_on(run_selftest(has_serial, timer_ready));
                passed &= platform_ok;
                #[cfg(all(feature = "galaxy-a30s", feature = "selftest"))]
                {
                    let armed = watchdog_timeout.is_some();
                    let timeout_sec = watchdog_timeout.unwrap_or_default();
                    print_args(format_args!(
                        "selftest: watchdog bound={} armed={} timeout_sec={} pass={}\n",
                        watchdog_bound, armed, timeout_sec, armed
                    ));
                    passed &= armed;
                }
                #[cfg(not(all(feature = "galaxy-a30s", feature = "selftest")))]
                print_args(format_args!(
                    "selftest: watchdog bound={} supported=false armed=false timeout_sec=0\n",
                    watchdog_bound
                ));
                let marker: &[u8] = if passed {
                    b"SELFTEST PASS\n"
                } else {
                    b"SELFTEST FAIL\n"
                };
                framework::console::write(marker);
                #[cfg(all(feature = "galaxy-a30s", feature = "selftest"))]
                {
                    if let Err(error) = a30s_recovery::set_recovery_reason(context.devicetree()) {
                        print_args(format_args!("selftest: recovery reason failed: {error}\n"));
                    }
                    print_args(format_args!("selftest: resetting through PMU SWRESET\n"));
                }
                if let Err(error) =
                    framework::pstore::write_record(marker, framework::console::early_log())
                {
                    print_args(format_args!("ramoops: selftest record failed: {error}\n"));
                }
                #[cfg(all(feature = "galaxy-a30s", feature = "selftest"))]
                {
                    if let Err(error) = a30s_recovery::software_reset(context.devicetree()) {
                        print_args(format_args!(
                            "selftest: PMU software reset failed: {error}\n"
                        ));
                        let _ = framework::pstore::write_record(
                            b"selftest: PMU reset failed, requesting PSCI reset\n",
                            framework::console::early_log(),
                        );
                        if let Err(error) = framework::psci::system_reset() {
                            print_args(format_args!("selftest: PSCI reset failed: {error}\n"));
                            let _ = framework::pstore::write_error_record(marker);
                        }
                    }
                    arch::halt();
                }
                #[cfg(not(all(feature = "galaxy-a30s", feature = "selftest")))]
                if !has_serial {
                    if let Err(error) = framework::psci::system_reset() {
                        print_args(format_args!("psci: system reset failed: {error}\n"));
                        let _ = framework::pstore::write_error_record(marker);
                    }
                }
            }

            #[cfg(not(all(feature = "galaxy-a30s", feature = "selftest")))]
            {
                #[cfg(feature = "auto-reboot")]
                auto_reboot("boot");

                #[cfg(not(feature = "auto-reboot"))]
                arch::halt()
            }
        }
    }
}

framework::entry!(kmain, board::DEVICETREE, board::DESCRIPTION);
