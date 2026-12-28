// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

#[path = "../../idl/generated/spellx_ipc.rs"]
#[rustfmt::skip]
mod ipc;

#[cfg(feature = "selftest")]
use alloc::boxed::Box;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;

use framework::arch;
use framework::executor;
use framework::framebuffer::{Framebuffer, FramebufferInfo, TextConsole};
use framework::timer::Timer;

mod alarms;
#[cfg_attr(any(feature = "selftest-wx", feature = "a30s-probe"), allow(dead_code))]
mod disks;
mod elf;
mod files;
#[cfg(feature = "selftest")]
mod latency;
#[cfg_attr(any(feature = "selftest-wx", feature = "a30s-probe"), allow(dead_code))]
mod stuck;
mod tasks;
#[cfg_attr(
    any(feature = "selftest", feature = "selftest-wx", feature = "a30s-probe"),
    allow(dead_code)
)]
mod terminal;
mod transfers;
#[cfg_attr(not(feature = "selftest"), allow(dead_code))]
mod userland;
mod workers;

#[cfg(all(
    feature = "galaxy-a30s",
    feature = "console-shell",
    not(any(feature = "selftest", feature = "a30s-probe"))
))]
mod a30s_keys;

mod board {
    include!(concat!(env!("OUT_DIR"), "/board.rs"));
}

#[cfg_attr(not(feature = "selftest"), allow(dead_code))]
mod user_images {
    include!(concat!(env!("OUT_DIR"), "/user_images.rs"));
}

#[cfg(all(
    feature = "galaxy-a30s",
    any(
        feature = "a30s-probe",
        feature = "selftest",
        feature = "console-shell"
    )
))]
mod a30s_recovery {
    use core::sync::atomic::{fence, Ordering};

    use framework::fdt::Fdt;
    use framework::mmio::{MmioRegion, Register32};
    #[cfg(any(feature = "a30s-probe", feature = "selftest"))]
    use framework::pstore::{PstoreError, RamoopsRegion};
    use framework::spin::SpinLock;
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

    static WATCHDOG: SpinLock<Option<S3c2410Wdt>> = SpinLock::new(None);

    // Samsung clk-exynos7885.c defines OSCCLK ("fin_pll") as 26 MHz. The
    // A30s watchdog node names this clock as rate_watchdog and timeout-sec=30.
    const OSCCLK_HZ: u32 = 26_000_000;

    // TWRP on this phone reports these ramoops parameters through
    // /sys/module/ramoops/parameters: mem_address=0x92400000,
    // mem_size=0x8000, record_size=0x4000, pmsg_size=0x4000,
    // console_size=0. The Samsung 4.4 ramoops layout places the pmsg
    // persistent_ram zone immediately after the record zone.
    #[cfg(any(feature = "a30s-probe", feature = "selftest"))]
    const TWRP_RAMOOPS_RECORD_SIZE: usize = 0x4000;
    #[cfg(any(feature = "a30s-probe", feature = "selftest"))]
    const TWRP_RAMOOPS_PMSG_BASE: usize = 0x9240_0000 + TWRP_RAMOOPS_RECORD_SIZE;
    #[cfg(any(feature = "a30s-probe", feature = "selftest"))]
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
        *WATCHDOG.lock() = Some(driver);
        Ok(timeout_sec)
    }

    #[cfg(not(any(feature = "selftest", feature = "a30s-probe")))]
    pub fn pet_watchdog() {
        let mut guard = WATCHDOG.lock();
        if let Some(driver) = guard.as_mut() {
            let _ = framework::executor::block_on(driver.pet());
        }
    }

    #[cfg(any(feature = "a30s-probe", feature = "selftest"))]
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

static FRAMEBUFFER: framework::spin::SpinLock<Option<TextConsole>> =
    framework::spin::SpinLock::new(None);
static USER_DISPLAY: AtomicBool = AtomicBool::new(false);

fn framebuffer_write(bytes: &[u8]) {
    if USER_DISPLAY.load(Ordering::Acquire) && !framework::console::in_panic() {
        return;
    }
    if let Some(mut guard) = FRAMEBUFFER.try_lock() {
        if let Some(console) = guard.as_mut() {
            let _ = console.write_bytes(bytes);
        }
    }
}

fn console_write(bytes: &[u8]) {
    framebuffer_write(bytes);
    terminal::write_log(bytes);
}

#[cfg(any(
    feature = "auto-reboot",
    feature = "a30s-probe",
    feature = "selftest",
    feature = "selftest-wx"
))]
struct ConsoleWriter;

#[cfg(any(
    feature = "auto-reboot",
    feature = "a30s-probe",
    feature = "selftest",
    feature = "selftest-wx"
))]
impl fmt::Write for ConsoleWriter {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        framework::console::write(text.as_bytes());
        Ok(())
    }
}

/// For what tests and probes report: scripts look for lines that begin with exactly this.
#[cfg(any(
    feature = "auto-reboot",
    feature = "a30s-probe",
    feature = "selftest",
    feature = "selftest-wx"
))]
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
    framework::info!("boot", "mode={}", arch::mode_name());
    framework::info!(
        "memory",
        "total={} free={} reserved={}",
        memory.stats.total,
        memory.stats.free,
        memory.stats.reserved
    );
    #[cfg(target_arch = "aarch64")]
    framework::info!(
        "protections",
        "wxn={} uxn={} pxn={} pan={}",
        on_off(memory.protections.wxn),
        on_off(memory.protections.uxn),
        on_off(memory.protections.pxn),
        on_off(memory.protections.pan)
    );
    #[cfg(target_arch = "riscv64")]
    framework::info!(
        "protections",
        "wx={} sum={} mxr={} svpbmt={}",
        on_off(memory.protections.wxn),
        on_off(!memory.protections.sum_clear),
        on_off(!memory.protections.mxr_clear),
        on_off(memory.protections.svpbmt)
    );
}

/// Records the raw firmware answers before the kernel starts any other CPU. The secondaries do
/// not run yet, so one of them is off and its affinity answer says whether the firmware knows
/// the call at all.
#[cfg(target_arch = "aarch64")]
fn log_psci_answers() {
    let version = framework::psci::psci_version_raw();
    let target = (0..framework::cpu::count()).find(|id| {
        *id != framework::cpu::boot() && framework::cpu::hardware_id(*id) != usize::MAX
    });
    match (version, target) {
        (Ok(version), Some(id)) => {
            let hardware_id = framework::cpu::hardware_id(id);
            match framework::psci::affinity_info_raw(hardware_id as u64, 0) {
                Ok(raw) => {
                    framework::info!(
                        "psci",
                        "version={version} affinity_id={id} affinity={raw}"
                    )
                }
                Err(error) => framework::info!(
                    "psci",
                    "version={version} affinity_id={id} affinity={error}"
                ),
            }
        }
        (Ok(version), None) => {
            framework::info!("psci", "version={version} affinity=none")
        }
        (Err(error), _) => framework::info!("psci", "version={error}"),
    }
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

/// Waits until there is enough noise for random numbers, so that no program has to. Returns whether
/// the kernel refused to give any before that.
#[cfg_attr(any(feature = "selftest-wx", feature = "a30s-probe"), allow(dead_code))]
fn collect_noise() -> bool {
    const LIMIT: Duration = Duration::from_secs(2);
    let start = Timer::now();
    let ready_at_once = framework::random::is_ready();
    let refused = framework::random::fill(&mut [0; 8]).is_err();
    let ready = executor::block_on(framework::random::collect(LIMIT));
    let elapsed = Timer::now().saturating_sub(start);
    framework::info!(
        "random",
        "ready={ready} bits={} after_ms={}",
        framework::random::collected(),
        elapsed.as_millis()
    );
    ready && refused != ready_at_once
}

#[cfg(all(
    feature = "console-shell",
    not(any(feature = "selftest", feature = "a30s-probe"))
))]
fn now_micros() -> u64 {
    let frequency = Timer::frequency_hz();
    if frequency == 0 {
        return 0;
    }
    let ticks = framework::arch::timer_counter();
    u64::try_from((u128::from(ticks) * 1_000_000) / u128::from(frequency)).unwrap_or(u64::MAX)
}

#[cfg(all(
    feature = "console-shell",
    not(any(feature = "selftest", feature = "a30s-probe"))
))]
fn run_console_shell(context: &framework::BootContext) -> bool {
    #[cfg(not(feature = "galaxy-a30s"))]
    let _ = context;
    let boot = framework::cpu::current_id();
    let frequency = Timer::frequency_hz();
    #[cfg(feature = "galaxy-a30s")]
    let mut keys = match a30s_keys::Keys::probe(context.devicetree(), board::DEVICETREE) {
        Ok(keys) => {
            framework::info!("console", "keys=ready");
            Some(keys)
        }
        Err(error) => {
            framework::error!("console", "keys=unavailable: {error}");
            None
        }
    };
    terminal::start();
    let init = userland::start_init_from_boot(context, 0);
    // It is not known yet whether the phone's bootloader reports the ramdisk of
    // the boot image, and a boot without a shell would only cost a flash cycle.
    #[cfg(feature = "galaxy-a30s")]
    let init = init.or_else(|error| {
        if !matches!(error, userland::InitLoadError::Missing) {
            return Err(error);
        }
        framework::warning!("initramfs", "none from firmware, using the built-in one");
        userland::start_init_embedded(0)
    });
    let init = match init {
        Ok(key) => key,
        Err(error) => {
            if matches!(error, userland::InitLoadError::Missing) {
                framework::error!("init", "no init found");
            } else {
                framework::error!("init", "{error}");
            }
            framework::info!("console", "shell pass=false");
            return false;
        }
    };
    USER_DISPLAY.store(true, Ordering::Release);
    #[cfg(feature = "galaxy-a30s")]
    {
        let duration = Duration::from_secs(board::AUTO_REBOOT_SECONDS);
        let ticks = framework::timer::duration_to_ticks(frequency, duration).max(1);
        let deadline = framework::arch::timer_counter().saturating_add(ticks);
        let mut next_pet = framework::arch::timer_counter();
        let ok = userland::serve_init(
            boot,
            init,
            deadline,
            || {
                let now = now_micros();
                keys.as_mut()
                    .and_then(|keys| keys.poll(now))
                    .map(|(code, pressed)| userland::InputKey {
                        code,
                        pressed,
                        timestamp: now,
                    })
            },
            || {
                let now = framework::arch::timer_counter();
                if now >= next_pet {
                    a30s_recovery::pet_watchdog();
                    next_pet = now.saturating_add(ticks_per_second(frequency));
                }
            },
        );
        framework::info!("console", "shell pass={ok}");
        ok
    }
    #[cfg(not(feature = "galaxy-a30s"))]
    {
        framework::info!("console", "keys=simulated");
        const SCRIPT: [(u32, bool); 18] = [
            (3, true),
            (3, false),
            (2, true),
            (2, false),
            (3, true),
            (3, false),
            (2, true),
            (2, false),
            (3, true),
            (3, false),
            (1, true),
            (1, false),
            (3, true),
            (3, false),
            (2, true),
            (2, false),
            (3, true),
            (3, false),
        ];
        let ticks =
            framework::timer::duration_to_ticks(frequency, Duration::from_millis(2000)).max(1);
        let deadline = framework::arch::timer_counter().saturating_add(ticks);
        let mut index = 0usize;
        let mut next_event = framework::arch::timer_counter();
        let ok = userland::serve_init(
            boot,
            init,
            deadline,
            || {
                let now = framework::arch::timer_counter();
                if now < next_event {
                    return None;
                }
                let Some(&(code, pressed)) = SCRIPT.get(index) else {
                    return None;
                };
                index = index.saturating_add(1);
                next_event = now.saturating_add(
                    framework::timer::duration_to_ticks(frequency, Duration::from_millis(20))
                        .max(1),
                );
                Some(userland::InputKey {
                    code,
                    pressed,
                    timestamp: now_micros(),
                })
            },
            || {},
        );
        framework::info!("console", "shell pass={ok}");
        ok
    }
}

#[cfg(all(
    feature = "galaxy-a30s",
    feature = "console-shell",
    not(any(feature = "selftest", feature = "a30s-probe"))
))]
fn ticks_per_second(frequency: u64) -> u64 {
    frequency.max(1)
}

#[cfg(not(any(
    feature = "console-shell",
    feature = "selftest",
    feature = "selftest-wx",
    feature = "a30s-probe"
)))]
fn run_plain_init(context: &framework::BootContext) -> bool {
    if context.initramfs.is_none() {
        framework::error!("init", "no init found");
        return false;
    }
    terminal::start();
    let init = match userland::start_init_from_boot(context, 0) {
        Ok(key) => key,
        Err(error) => {
            if matches!(error, userland::InitLoadError::Missing) {
                framework::error!("init", "no init found");
            } else {
                framework::error!("init", "{error}");
            }
            return false;
        }
    };
    USER_DISPLAY.store(true, Ordering::Release);
    let boot = framework::cpu::current_id();
    userland::serve_init(boot, init, u64::MAX, || None, || {})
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
    let Ok(irq) = terminal::listen() else {
        return false;
    };
    framework::console::write(b"selftest: echo ready\n");
    let mut buffer = [0u8; 1];
    loop {
        match terminal::read_ready(&mut buffer) {
            Ok(0) => {}
            Ok(_) => break,
            Err(_) => return false,
        }
        if irq.wait().await.is_err() {
            return false;
        }
    }
    framework::console::write(b"selftest: echo ");
    framework::console::write(&buffer);
    framework::console::write(b"\n");
    true
}

/// Measures 300 timer interrupts, and again up to twice when some came late: a host
/// that pauses QEMU for a moment is no fault of the kernel, and a wrong timer fails
/// every time.
#[cfg(feature = "selftest")]
async fn measure_intervals(allowed_off: u32) -> framework::timer::TimerIntervals {
    let mut attempts = 0;
    loop {
        attempts += 1;
        let result = framework::timer::interval_test_with_off_limit(
            300,
            Duration::from_millis(8),
            allowed_off,
        )
        .await;
        if result.pass || attempts == 3 {
            return result;
        }
    }
}

#[cfg(feature = "selftest")]
static CALLS: framework::spin::IrqSpinLock<Option<framework::log::Text<4096>>> =
    framework::spin::IrqSpinLock::new(None);

/// Keeps the list of calls, from the timer interrupt.
#[cfg(feature = "selftest")]
fn keep_calls(_: usize) -> Duration {
    let mut text = framework::log::Text::new();
    framework::backtrace::write(&mut text);
    *CALLS.lock() = Some(text);
    Duration::MAX
}

/// An interrupt has to find the function that it interrupted, and the one that called it.
#[cfg(feature = "selftest")]
#[inline(never)]
fn calls_behind_an_interrupt() -> bool {
    framework::timer::watch();
    let start = framework::arch::timer_counter();
    let limit = framework::timer::Timer::frequency_hz();
    let calls = loop {
        if let Some(calls) = CALLS.lock().take() {
            break calls;
        }
        if framework::arch::timer_counter().wrapping_sub(start) > limit {
            return false;
        }
    };
    let text = core::str::from_utf8(calls.as_bytes()).unwrap_or("");
    let pass = text
        .split_once("  interrupted:\n")
        .is_some_and(|(handler, interrupted)| {
            handler.contains(" spellx_exception_entry+0x")
                && interrupted.contains(" spellx::calls_behind_an_interrupt+0x")
                && interrupted.contains(" spellx::kmain+0x")
        });
    if !pass {
        framework::console::write(calls.as_bytes());
    }
    pass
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
        let interval_off_limit = if cfg!(feature = "selftest-light-load") {
            3
        } else {
            0
        };
        let intervals = measure_intervals(interval_off_limit).await;
        print_args(format_args!(
            "selftest: timer interval ticks={} observed={} period_ticks={} min_ticks={} max_ticks={} mean_ticks={} stddev_ticks={} spread_ticks={} late_count={} off_count={} missing={} pass={}\n",
            intervals.ticks,
            intervals.observed,
            intervals.period_ticks,
            intervals.min_ticks,
            intervals.max_ticks,
            intervals.mean_ticks,
            intervals.stddev_ticks,
            intervals.spread_ticks,
            intervals.late_count,
            intervals.off_count,
            intervals.missing,
            intervals.pass
        ));
        let busy_cpus = userland::set_background_busy(true);
        let busy_intervals = measure_intervals(interval_off_limit).await;
        userland::set_background_busy(false);
        print_args(format_args!(
            "selftest: timer interval busy_cpus={} ticks={} observed={} period_ticks={} min_ticks={} max_ticks={} mean_ticks={} stddev_ticks={} spread_ticks={} late_count={} off_count={} missing={} pass={}\n",
            busy_cpus,
            busy_intervals.ticks,
            busy_intervals.observed,
            busy_intervals.period_ticks,
            busy_intervals.min_ticks,
            busy_intervals.max_ticks,
            busy_intervals.mean_ticks,
            busy_intervals.stddev_ticks,
            busy_intervals.spread_ticks,
            busy_intervals.late_count,
            busy_intervals.off_count,
            busy_intervals.missing,
            busy_intervals.pass
        ));
        intervals.pass && busy_intervals.pass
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
    let dma = framework::dma::selftest();
    print_args(format_args!("selftest: dma cache maintenance pass={dma}\n"));
    let read_only = framework::mm::read_only_report();
    let read_only_ok =
        read_only.tables > 0 && read_only.sealed_pages > 0 && read_only.writable == 0;
    print_args(format_args!(
        "selftest: read-only memory tables={} sealed_pages={} writable={} pass={read_only_ok}\n",
        read_only.tables, read_only.sealed_pages, read_only.writable
    ));
    let user_frames_before = framework::mm::frame::GLOBAL.stats();
    let objects_before = framework::mm::heap::objects();
    let user_init_ok =
        userland::run_init_scenario(user_images::INIT_IMAGE, user_images::CHILD_IMAGE);
    print_args(format_args!("selftest: user init pass={user_init_ok}\n"));
    let user_selftest_ok = userland::run_selftest_child(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: user selftests pass={user_selftest_ok}\n"
    ));
    let loader = userland::selftest_init_loader();
    print_args(format_args!(
        "selftest: init loader missing={} malformed={} write_execute={} pass={}\n",
        loader.missing, loader.malformed, loader.write_execute, loader.pass
    ));
    let display = userland::selftest_display();
    print_args(format_args!(
        "selftest: display full_us={} damage_us={} rejected={} reclaimed={} pass={}\n",
        display.full_us, display.damage_us, display.rejected, display.reclaimed, display.pass
    ));
    let input = userland::selftest_input_queue();
    print_args(format_args!(
        "selftest: input queue delivered={} lost={} dropped={} scope={} pass={}\n",
        input.keys, input.lost_events, input.dropped, input.scope, input.pass
    ));
    let unmap = userland::run_unmap_shared_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: unmap shared online={} shootdowns={} acks={} pass={}\n",
        unmap.online, unmap.shootdowns, unmap.acks, unmap.pass
    ));
    let ping = userland::run_ping_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: channel ping across cpus pass={ping}\n"
    ));
    let waiters = userland::selftest_waiters();
    print_args(format_args!(
        "selftest: lists of waiting processes pass={waiters}\n"
    ));
    let exits = userland::run_exit_during_reads_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!("selftest: exit during reads pass={exits}\n"));
    let timers = userland::run_timer_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!("selftest: program timers pass={timers}\n"));
    let restart = userland::run_init_restart_scenario();
    print_args(format_args!("selftest: shell restart pass={restart}\n"));
    let user_fault_ok = userland::run_fault_child(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: user fault isolation pass={user_fault_ok}\n"
    ));
    let abuse = userland::run_abuse_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: malformed system calls pass={abuse}\n"
    ));
    let exhausted = userland::run_exhaust_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: memory exhaustion pass={exhausted}\n"
    ));
    let forgotten = userland::run_forgotten_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: programs without a handle pass={forgotten}\n"
    ));
    let (kill_code, killed) = userland::run_kill_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: ending programs code={kill_code} pass={killed}\n"
    ));
    let (nesting_code, nested) = userland::run_nesting_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: channels in channels code={nesting_code} pass={nested}\n"
    ));
    let (tables_code, tables) = userland::run_collector_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: full tables code={tables_code} pass={tables}\n"
    ));
    let (lending_code, lending) = userland::run_lending_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: lent handles code={lending_code} pass={lending}\n"
    ));
    let (threads_code, threads) = userland::run_threads_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: threads code={threads_code} pass={threads}\n"
    ));
    let (priorities_code, overtaken, priorities) =
        userland::run_priorities_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: priorities of threads code={priorities_code} overtaken={overtaken} pass={priorities}\n"
    ));
    let (reserving_code, reserving) = userland::run_reserving_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: reserved time code={reserving_code} pass={reserving}\n"
    ));
    let (bound_code, bound) = userland::run_binding_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: chosen cpus code={bound_code} pass={bound}\n"
    ));
    let (choice_code, choice) = userland::run_cpu_choice_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: cpus in use code={choice_code} pass={choice}\n"
    ));
    let (watching_code, watching) = userland::run_watching_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: watching programs code={watching_code} pass={watching}\n"
    ));
    let (random_code, random) = userland::run_random_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: random numbers code={random_code} pass={random}\n"
    ));
    let (limits_code, limited) = userland::run_limits_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: limits for groups code={limits_code} pass={limited}\n"
    ));
    let (shares_code, shared) = userland::run_shares_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: shares of groups code={shares_code} pass={shared}\n"
    ));
    let (crowds_code, crowds) = userland::run_crowds_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: random programs code={crowds_code} pass={crowds}\n"
    ));
    let damaged = userland::run_damaged_program_scenario(user_images::INIT_IMAGE);
    print_args(format_args!("selftest: damaged programs pass={damaged}\n"));
    let kernel_tasks = tasks::selftest();
    print_args(format_args!(
        "selftest: kernel tasks finished={} interrupted={} urgent_us={} program_us={} pass={}\n",
        kernel_tasks.finished,
        kernel_tasks.interrupted,
        kernel_tasks.urgent_us,
        kernel_tasks.program_us,
        kernel_tasks.pass
    ));
    let calls_ok = calls_behind_an_interrupt();
    print_args(format_args!(
        "selftest: calls behind an interrupt pass={calls_ok}\n"
    ));
    let (stuck_ms, stuck_ok) = stuck::selftest();
    print_args(format_args!(
        "selftest: stuck cpu found_ms={stuck_ms} pass={stuck_ok}\n"
    ));
    let (sleep_polls, sleeps_ok) = tasks::many_sleeps();
    print_args(format_args!(
        "selftest: many sleeps polls={sleep_polls} pass={sleeps_ok}\n"
    ));
    let latency = latency::run(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "latency: process_us={} syscall_ns={} message_ns={} message_other_cpu_ns={}\n",
        latency.process.as_micros(),
        latency.syscall.as_nanos(),
        latency.message_same_cpu.as_nanos(),
        latency.message_other_cpu.as_nanos()
    ));
    print_args(format_args!(
        "latency: median/worst wake_ns={} wake_busy_ns={} timer_late_ns={}\n",
        latency.wake_idle, latency.wake_busy, latency.timer
    ));
    print_args(format_args!(
        "latency: heap_ns={} heap_all_cpus_ns={}\n",
        latency.heap_one_cpu.as_nanos(),
        latency.heap_all_cpus.as_nanos()
    ));
    print_args(format_args!(
        "latency: fewest/most lock_turns={}/{} lock_wait_us={}\n",
        latency.lock_turns.0,
        latency.lock_turns.1,
        latency.lock_wait.as_micros()
    ));
    print_args(format_args!(
        "selftest: latency measured pass={}\n",
        latency.complete
    ));
    let registers = userland::run_register_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!("selftest: user registers pass={registers}\n"));
    let user_preempt_ok = userland::run_preempt_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: user preemption pass={user_preempt_ok}\n"
    ));
    let late_start = userland::run_late_start_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: late start of a time slice pass={late_start}\n"
    ));
    let placement = userland::run_placement_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: placement online={} small_cpus={} high_cpus={} min_capacity={} max_capacity={} placed_small={} promoted={} returned={} pass={}\n",
        placement.online,
        placement.small_cpus,
        placement.high_cpus,
        placement.min_capacity,
        placement.max_capacity,
        placement.placed_small,
        placement.promoted,
        placement.returned,
        placement.pass
    ));
    let balance = userland::run_balance_scenario(user_images::CHILD_IMAGE);
    print_args(format_args!(
        "selftest: programs spread over cpus programs={} spread_ms={:?} pass={}\n",
        balance.programs, balance.spread_ms, balance.pass
    ));
    let scheduler = userland::scheduler_stats();
    let scheduler_ok = user_preempt_ok
        && placement.pass
        && balance.pass
        && scheduler.small_placements > 0
        && scheduler.tickless_idle_entries > 0;
    print_args(format_args!(
        "selftest: scheduler preemptions={} promotions={} migrations={} small_placements={} tickless_idle={} pass={scheduler_ok}\n",
        scheduler.preemptions,
        scheduler.promotions,
        scheduler.migrations,
        scheduler.small_placements,
        scheduler.tickless_idle_entries
    ));
    let (protected_cpus, unprotected_cpus) = userland::protection_checks();
    let protections_ok = protected_cpus > 1 && unprotected_cpus == 0;
    print_args(format_args!(
        "selftest: cpu protections checked={protected_cpus} lost={unprotected_cpus} pass={protections_ok}\n"
    ));
    // Objects that stay may keep a page of each size class that was free before.
    let restored = || {
        framework::mm::heap::release_cached();
        let frames = framework::mm::frame::GLOBAL.stats();
        framework::mm::heap::objects() == objects_before
            && frames.free + framework::mm::heap::CLASS_COUNT >= user_frames_before.free
    };
    // The CPU that ran the last process may still be dropping its references.
    for _ in 0..100 {
        if restored() {
            break;
        }
        Timer::busy_wait(Duration::from_millis(1));
    }
    let user_frames_ok = restored();
    let user_frames_after = framework::mm::frame::GLOBAL.stats();
    print_args(format_args!(
        "selftest: user memory free_before={} free_after={} objects_before={} objects_after={} pass={}\n",
        user_frames_before.free,
        user_frames_after.free,
        objects_before,
        framework::mm::heap::objects(),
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
    let (kernel_peak, exception_peak) = framework::cpu::secondary_stack_peaks();
    let guarded = framework::cpu::stacks_guarded();
    let cpu_stacks_ok = guarded
        && kernel_peak > 0
        && kernel_peak <= framework::cpu::SECONDARY_KERNEL_STACK_SIZE / 4 * 3
        && exception_peak > 0
        && exception_peak <= framework::cpu::SECONDARY_EXCEPTION_STACK_SIZE / 4 * 3;
    print_args(format_args!(
        "selftest: cpu stacks kernel_peak={kernel_peak} exception_peak={exception_peak} guarded={guarded} pass={cpu_stacks_ok}\n"
    ));

    sleep_ok
        && echo_ok
        && intervals_ok
        && alloc_ok
        && stack_ok
        && cpu_stacks_ok
        && protections_ok
        && user_init_ok
        && user_selftest_ok
        && loader.pass
        && display.pass
        && input.pass
        && unmap.pass
        && ping
        && restart
        && user_fault_ok
        && user_preempt_ok
        && registers
        && read_only_ok
        && kernel_tasks.pass
        && sleeps_ok
        && calls_ok
        && stuck_ok
        && dma
        && latency.complete
        && abuse
        && exhausted
        && forgotten
        && killed
        && nested
        && lending
        && random
        && threads
        && priorities
        && reserving
        && bound
        && choice
        && watching
        && limited
        && tables
        && shared
        && crowds
        && damaged
        && placement.pass
        && scheduler_ok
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

/// For a failure without which the kernel cannot start. There may be no console yet, but a
/// recovery image can read the record.
fn give_up(reason: fmt::Arguments<'_>) -> ! {
    framework::error!("boot", "{reason}");
    let mut record = framework::log::Text::<256>::new();
    let _ = record.write_fmt(format_args!("{reason}\n"));
    let _ = framework::pstore::write_error_record(record.as_bytes());
    arch::halt()
}

fn kmain(context: framework::BootContext) -> ! {
    framework::log::set_filter(context.command_line);
    let memory = match framework::mm::kernel::init(&context) {
        Ok(memory) => memory,
        Err(error) => give_up(format_args!("memory init failed: {error}")),
    };
    let cpu_report = match framework::cpu::init(context.devicetree()) {
        Ok(report) => report,
        Err(error) => give_up(format_args!("cpu init failed: {error}")),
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
        any(
            feature = "a30s-probe",
            feature = "selftest",
            feature = "console-shell"
        )
    ))]
    {
        if let Some(region) = context.board.probe_pmsg {
            framework::pstore::install_current_ramoops(Some(region));
        }
        #[cfg(any(feature = "a30s-probe", feature = "selftest"))]
        probe_checkpoint(&context, b"\ncheckpoint: prepare_start\n");
        match a30s_recovery::set_recovery_reason(context.devicetree()) {
            Ok(()) => framework::info!("a30s", "recovery reason set"),
            Err(error) => framework::error!("a30s", "recovery reason failed: {error}"),
        }
        #[cfg(any(feature = "a30s-probe", feature = "selftest"))]
        probe_checkpoint(&context, b"\ncheckpoint: reason_done\n");
        match a30s_recovery::arm_watchdog(context.devicetree()) {
            Ok(timeout_sec) => {
                framework::info!("a30s", "watchdog armed timeout_sec={timeout_sec}");
                #[cfg(feature = "selftest")]
                {
                    watchdog_timeout = Some(timeout_sec);
                }
            }
            Err(error) => framework::error!("a30s", "watchdog setup failed: {error}"),
        }
        #[cfg(any(feature = "a30s-probe", feature = "selftest"))]
        probe_checkpoint(&context, b"\ncheckpoint: watchdog_done\n");
    }
    #[cfg(all(
        feature = "galaxy-a30s",
        any(feature = "a30s-probe", feature = "selftest")
    ))]
    probe_checkpoint(&context, b"\ncheckpoint: prepare_ready\n");

    // The stock firmware devicetree hands over the display through
    // exynos,dpu_fb_handover, so fall back to the board devicetree geometry.
    let framebuffer_info = FramebufferInfo::from_dtb(context.devicetree())
        .or_else(|_| FramebufferInfo::from_dtb(board::DEVICETREE))
        .ok();
    if let Some(info) = framebuffer_info {
        if let Ok(mut console) = TextConsole::open(info) {
            if console.clear().is_ok() {
                let _ = console.write_bytes(framework::console::early_log());
                *FRAMEBUFFER.lock() = Some(console);
                framework::console::set_writer(console_write);
            }
        }
        if let Ok(framebuffer) = Framebuffer::open(info) {
            userland::install_display(framebuffer);
        }
    }
    #[cfg(all(
        feature = "galaxy-a30s",
        any(feature = "a30s-probe", feature = "selftest")
    ))]
    probe_checkpoint(&context, b"\ncheckpoint: framebuffer_ready\n");

    let (mut board, required_failure) = board::probe(context.devicetree());
    let watchdog_bound = board.watchdog.is_some();
    let has_serial = board.serial.is_some();
    #[cfg(not(feature = "selftest"))]
    let _ = has_serial;
    if let Some(device) = board.serial.take() {
        terminal::install(device);
        framework::console::set_writer(console_write);
    }
    if watchdog_bound {
        // Leave the S-Boot watchdog active: a hang still resets and ramoops survives.
        framework::info!("watchdog", "bound");
    }

    if let Some(failure) = required_failure {
        give_up(format_args!(
            "{}: the board needs this device",
            failure.path
        ));
    }

    framework::console::write(b"SpellX\n");
    #[cfg(target_arch = "aarch64")]
    match framework::psci::init_from_dtb(context.devicetree()) {
        Ok(conduit) => framework::info!("psci", "conduit={conduit:?}"),
        Err(error) => framework::warning!("psci", "{error}"),
    }
    print_platform(&memory);
    match context.initramfs {
        Some(region) => {
            framework::info!("initramfs", "base=0x{:x} len={}", region.base, region.len)
        }
        None => framework::info!("initramfs", "none"),
    }
    framework::info!(
        "cpu",
        "count={} boot={} clusters={} capacity_property={}",
        cpu_report.count,
        cpu_report.boot,
        cpu_report.clusters,
        cpu_report.with_capacity_property
    );
    for id in 0..framework::cpu::count() {
        framework::info!(
            "cpu",
            "id={} hardware_id=0x{:x} cluster={} kind={:?} capacity={} source={}",
            id,
            framework::cpu::hardware_id(id),
            framework::cpu::cluster(id),
            framework::cpu::kind(id),
            framework::cpu::capacity(id),
            framework::cpu::capacity_source(id).name()
        );
    }
    #[cfg(target_arch = "aarch64")]
    log_psci_answers();

    #[cfg(feature = "a30s-probe")]
    run_probe(&context);

    #[cfg(not(feature = "a30s-probe"))]
    {
        #[cfg(feature = "selftest-wx")]
        {
            use framework::mm::ReadOnlyPlace::{PageTable, Sealed, Text};
            let words = context.command_line.unwrap_or("").split_ascii_whitespace();
            let place = match words.filter_map(|word| word.strip_prefix("write=")).next() {
                Some("page-table") => PageTable,
                Some("sealed") => Sealed,
                _ => Text,
            };
            print_args(format_args!("selftest: writing {place:?}\n"));
            framework::mm::selftest_write_read_only(place);
        }

        #[cfg(not(feature = "selftest-wx"))]
        {
            let timer_result = framework::timer::init(context.devicetree());
            #[cfg(feature = "selftest")]
            let timer_ready = match timer_result {
                Ok(()) => true,
                Err(error) => {
                    framework::error!("timer", "init failed: {error}");
                    false
                }
            };
            #[cfg(not(feature = "selftest"))]
            if let Err(error) = timer_result {
                framework::error!("timer", "init failed: {error}");
            }

            framework::timer::init_cpu();
            userland::init_trap_handler();
            #[cfg(feature = "selftest")]
            framework::timer::set_watch_hook(keep_calls);
            #[cfg(not(feature = "selftest"))]
            framework::timer::set_watch_hook(stuck::check_others);
            framework::mm::frame::set_reclaim_hook(storage::cache::release);
            framework::smp::set_secondary_hook(userland::secondary_loop);
            userland::start_tasks();
            framework::random::start(context.devicetree());
            // The last moment for it: the next CPUs come with TLBs of their own.
            if !framework::mm::seal() {
                framework::warning!("memory", "some constants stay writable");
            }
            arch::enable_interrupts();
            let smp_result = framework::smp::start_all();
            #[cfg(not(feature = "selftest"))]
            match smp_result {
                Ok(report) => {
                    framework::info!(
                        "smp",
                        "cpus={} online={} started={} already_online={} failed={}",
                        report.cpus,
                        report.online,
                        report.started,
                        report.already_online,
                        report.failed
                    );
                    if let Some(error) = report.last_error {
                        framework::error!("smp", "last_error={error}");
                    }
                }
                Err(error) => framework::error!("smp", "{error}"),
            }

            disks::start(core::mem::take(&mut board.disks));
            let noise_ok = collect_noise();
            #[cfg(not(feature = "selftest"))]
            let _ = noise_ok;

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
                match smp_result {
                    Ok(report) => {
                        let smp_ok = report.failed == 0 && report.online == report.cpus;
                        print_args(format_args!(
                            "selftest: smp cpus={} online={} started={} already_online={} failed={} pass={}\n",
                            report.cpus,
                            report.online,
                            report.started,
                            report.already_online,
                            report.failed,
                            smp_ok
                        ));
                        if !smp_ok {
                            if let Some(error) = report.last_error {
                                print_args(format_args!("selftest: smp last_error={error}\n"));
                            }
                            for id in 0..report.cpus {
                                print_args(format_args!(
                                    "selftest: smp stage id={} stage={}\n",
                                    id,
                                    framework::smp::stage(id)
                                ));
                            }
                        }
                        platform_ok &= smp_ok;
                        let frequency = framework::timer::Timer::frequency_hz();
                        for target in 0..report.cpus {
                            if target == framework::cpu::current_id()
                                || !framework::cpu::is_online(target)
                            {
                                continue;
                            }
                            match framework::smp::measure_ipi(target) {
                                Ok(ticks) => {
                                    let microseconds = if frequency > 0 {
                                        (u128::from(ticks) * 1_000_000 / u128::from(frequency))
                                            as u64
                                    } else {
                                        0
                                    };
                                    print_args(format_args!(
                                        "selftest: ipi target={} latency_ticks={} latency_us={} pass=true\n",
                                        target, ticks, microseconds
                                    ));
                                }
                                Err(error) => {
                                    print_args(format_args!(
                                        "selftest: ipi target={} error={} pass=false\n",
                                        target, error
                                    ));
                                    platform_ok = false;
                                }
                            }
                        }
                    }
                    Err(error) => {
                        print_args(format_args!(
                            "selftest: smp cpus={} online={} started=0 already_online=0 failed={} pass=false error={error}\n",
                            framework::cpu::count(),
                            framework::cpu::online_count(),
                            framework::cpu::count().saturating_sub(1)
                        ));
                        platform_ok = false;
                    }
                }
                let boot_initramfs_ok = framework::boot::initramfs_bytes(&context)
                    .is_some_and(|bytes| userland::init_image_from_bytes(bytes).is_ok());
                print_args(format_args!(
                    "selftest: boot initramfs pass={boot_initramfs_ok}\n"
                ));
                let mut passed = executor::block_on(run_selftest(has_serial, timer_ready));
                print_args(format_args!("selftest: random start pass={noise_ok}\n"));
                passed &= noise_ok;
                match disks::selftest(framework::boot::initramfs_bytes(&context)) {
                    Some(report) => {
                        print_args(format_args!(
                            "selftest: disks count={} compared={} written={} write_refused={} pass={}\n",
                            report.disks,
                            report.compared,
                            report.written,
                            report.refused,
                            report.pass
                        ));
                        print_args(format_args!(
                            "latency: disk_read_us={} disk_mb_per_s={}\n",
                            report.read_us, report.megabytes_per_second
                        ));
                        passed &= report.pass;
                        print_args(format_args!(
                            "latency: sha256_mb_per_s={} in_hardware={}\n",
                            disks::hash_speed(),
                            framework::sha256::in_hardware()
                        ));
                        print_args(format_args!("latency: random_ns={}\n", disks::random_ns()));
                        let cache =
                            disks::selftest_cache(framework::boot::initramfs_bytes(&context));
                        let [first, again] = cache.speeds;
                        print_args(format_args!(
                            "selftest: file cache first_mb_per_s={first} again_mb_per_s={again} pages={} released={} pass={}\n",
                            cache.pages, cache.released, cache.pass
                        ));
                        passed &= cache.pass;
                        for report in disks::selftest_files(
                            framework::boot::initramfs_bytes(&context),
                            context.command_line,
                        ) {
                            print_args(format_args!(
                                "selftest: files image={} checked={} read={} file_mb_per_s={} started={} pass={}\n",
                                report.image,
                                report.checked,
                                report.files,
                                report.megabytes_per_second,
                                report.started,
                                report.pass
                            ));
                            passed &= report.pass;
                        }
                        let programs = userland::run_disk_scenario(user_images::CHILD_IMAGE);
                        print_args(format_args!(
                            "selftest: programs on disks pass={programs}\n"
                        ));
                        passed &= programs;
                        let root = context.command_line.and_then(disks::selftest_root);
                        let files = root.is_some_and(|root| {
                            userland::run_file_scenario(user_images::CHILD_IMAGE, root)
                        });
                        print_args(format_args!("selftest: programs on files pass={files}\n"));
                        passed &= files;
                        let report = root.map_or_else(userland::FailureReport::default, |root| {
                            userland::run_failure_scenario(user_images::CHILD_IMAGE, root)
                        });
                        print_args(format_args!(
                            "selftest: no memory failures={} unnoticed={} pass={}\n",
                            report.failures, report.unnoticed, report.pass
                        ));
                        passed &= report.pass;
                        let journals = userland::run_journal_scenario(user_images::CHILD_IMAGE);
                        print_args(format_args!("selftest: journals pass={journals}\n"));
                        passed &= journals;
                        let report =
                            userland::run_switching_scenario(user_images::CHILD_IMAGE, root);
                        print_args(format_args!(
                            "selftest: switched cpus off={} on={} slowest_us={} failed={} one={} pass={}\n",
                            report.off, report.on, report.slowest_us, report.failed, report.one, report.pass
                        ));
                        passed &= report.pass;
                        let follow = disks::interrupts_follow_the_work();
                        print_args(format_args!(
                            "selftest: interrupts of disks pass={follow}\n"
                        ));
                        passed &= follow;
                    }
                    None => print_args(format_args!("selftest: disks count=0\n")),
                }
                let task_peak = tasks::stack_peak();
                let task_stacks_ok = task_peak > 0 && task_peak <= tasks::STACK_SIZE / 4 * 3;
                print_args(format_args!(
                    "selftest: task stacks size={} peak={task_peak} pass={task_stacks_ok}\n",
                    tasks::STACK_SIZE
                ));
                passed &= task_stacks_ok;
                let (kinds, orders, all_checked) = framework::spin::orders_checked();
                print_args(format_args!(
                    "selftest: lock order kinds={kinds} orders={orders} pass={all_checked}\n"
                ));
                passed &= all_checked;
                passed &= platform_ok;
                passed &= boot_initramfs_ok;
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
                        framework::error!("psci", "system reset failed: {error}");
                        let _ = framework::pstore::write_error_record(marker);
                    }
                }
            }

            #[cfg(not(all(feature = "galaxy-a30s", feature = "selftest")))]
            {
                #[cfg(feature = "console-shell")]
                {
                    let ok = run_console_shell(&context);
                    #[cfg(feature = "galaxy-a30s")]
                    {
                        let marker: &[u8] = if ok {
                            b"console: shell pass=true\n"
                        } else {
                            b"console: shell pass=false\n"
                        };
                        framework::console::write(marker);
                        if let Err(error) =
                            framework::pstore::write_record(marker, framework::console::early_log())
                        {
                            framework::error!("console", "pstore record failed: {error}");
                        }
                        if let Err(error) = a30s_recovery::set_recovery_reason(context.devicetree())
                        {
                            framework::error!("console", "recovery reason failed: {error}");
                        }
                        framework::info!("console", "resetting through PMU SWRESET");
                        if let Err(error) = a30s_recovery::software_reset(context.devicetree()) {
                            framework::error!("console", "PMU software reset failed: {error}");
                            let _ = framework::pstore::write_record(
                                b"console: PMU reset failed, requesting PSCI reset\n",
                                framework::console::early_log(),
                            );
                            if let Err(error) = framework::psci::system_reset() {
                                framework::error!("console", "PSCI reset failed: {error}");
                            }
                        }
                        arch::halt();
                    }
                    #[cfg(not(feature = "galaxy-a30s"))]
                    {
                        #[cfg(feature = "auto-reboot")]
                        auto_reboot("console");
                        #[cfg(not(feature = "auto-reboot"))]
                        {
                            let _ = ok;
                            userland::run_programs()
                        }
                    }
                }
                #[cfg(not(feature = "console-shell"))]
                {
                    #[cfg(not(any(feature = "selftest", feature = "a30s-probe")))]
                    let _ = run_plain_init(&context);
                    #[cfg(feature = "auto-reboot")]
                    auto_reboot("boot");

                    #[cfg(not(feature = "auto-reboot"))]
                    userland::run_programs()
                }
            }
        }
    }
}

framework::entry!(kmain, board::DEVICETREE, board::DESCRIPTION);
