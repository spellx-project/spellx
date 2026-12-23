// SPDX-License-Identifier: GPL-2.0-only

use std::path::PathBuf;
use std::process::Command;
use std::{fs, path::Path};

#[test]
fn a30s_scripts_pass_bash_syntax_check() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scripts = [
        "a30s-autonomous-probe.sh",
        "a30s-boot-image.sh",
        "a30s-fetch-image.sh",
        "a30s-flash.sh",
        "a30s-read-log.sh",
        "a30s-restore.sh",
    ];
    for script in scripts {
        let path = repo_root.join("scripts").join(script);
        assert!(path.is_file(), "missing script {}", path.display());
        let status = Command::new("bash").arg("-n").arg(&path).status();
        assert!(
            matches!(status, Ok(value) if value.success()),
            "bash -n failed or could not run for {}: {:?}",
            path.display(),
            status
        );
    }
}

#[test]
fn qemu_scripts_pass_bash_syntax_check() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scripts = [
        "run-qemu-aarch64.sh",
        "run-qemu-aarch64-relocated.sh",
        "run-qemu-probe.sh",
        "run-qemu-riscv64.sh",
        "run-qemu-selftest.sh",
        "run-qemu-selftest-wx.sh",
    ];
    for script in scripts {
        let path = repo_root.join("scripts").join(script);
        assert!(path.is_file(), "missing script {}", path.display());
        let status = Command::new("bash").arg("-n").arg(&path).status();
        assert!(
            matches!(status, Ok(value) if value.success()),
            "bash -n failed or could not run for {}: {:?}",
            path.display(),
            status
        );
    }
}

fn read_script(repo_root: &Path, name: &str) -> String {
    let path = repo_root.join("scripts").join(name);
    fs::read_to_string(&path).unwrap_or_default()
}

#[test]
fn a30s_scripts_use_authoritative_boot_values() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let build = read_script(&repo_root, "a30s-boot-image.sh");
    for value in [
        "--header-version 0",
        "--page-size 2048",
        "--kernel-addr 0x10008000",
        "--ramdisk-addr 0x11000000",
        "--second-addr 0x0",
        "--tags-addr 0x10000100",
        "--os-version 0x1a00017b",
        "--name \"\"",
        "--cmdline \"\"",
        "--dtb-mode none",
        "check --require-kernel-header",
    ] {
        assert!(
            build.contains(value),
            "a30s-boot-image.sh is missing {value:?}"
        );
    }
    assert!(build.contains("SPDX-License-Identifier: GPL-2.0-only"));
}

#[test]
fn a30s_flashing_scripts_only_target_boot_partition() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    for name in ["a30s-flash.sh", "a30s-restore.sh"] {
        let script = read_script(&repo_root, name);
        assert!(
            script.contains("heimdall flash --BOOT"),
            "{name} must flash BOOT over Heimdall"
        );
        for forbidden in [
            "heimdall flash --RECOVERY",
            "heimdall flash --DTBO",
            "heimdall flash --VBMETA",
            "heimdall flash --KERNEL",
            "sudo ",
        ] {
            assert!(
                !script.contains(forbidden),
                "{name} must not contain {forbidden:?}"
            );
        }
        assert!(
            script.contains("SPDX-License-Identifier: GPL-2.0-only"),
            "{name} is missing the SPDX header"
        );
    }
    let flash = read_script(&repo_root, "a30s-flash.sh");
    assert!(flash.contains("saved original BOOT backup"));
    assert!(flash.contains("Type \"flash\" to confirm"));
    let restore = read_script(&repo_root, "a30s-restore.sh");
    assert!(restore.contains("Type \"restore\" to confirm"));
    assert!(restore.contains("--save-backup"));
    assert!(restore.contains("--twrp"));
    assert!(restore.contains("/dev/block/by-name/boot"));
    assert!(restore.contains("adb -s \"$serial\" reboot recovery"));
}

#[test]
fn autonomous_script_supports_probe_and_selftest_selection() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = read_script(&repo_root, "a30s-autonomous-probe.sh");
    for required in [
        "--image",
        "--marker",
        "--selftest",
        "boot-selftest.img",
        "SELFTEST PASS",
        "boot-probe.img",
        "probe: runtime_base=",
        "--restore",
        "a30s-flash.sh",
        "a30s-read-log.sh",
        "a30s-restore.sh",
        "--twrp",
        "rev-parse --show-toplevel",
        "trap cleanup_after_failure EXIT",
        "restore_done=true",
    ] {
        assert!(
            script.contains(required),
            "a30s-autonomous-probe.sh is missing {required:?}"
        );
    }
    assert!(
        !script.contains("heimdall flash"),
        "a30s-autonomous-probe.sh must flash only through a30s-flash.sh"
    );
    assert!(
        script.contains("SPDX-License-Identifier: GPL-2.0-only"),
        "a30s-autonomous-probe.sh is missing the SPDX header"
    );
}

#[test]
fn read_log_script_supports_pstore_and_serial() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = read_script(&repo_root, "a30s-read-log.sh");
    assert!(script.contains("/sys/fs/pstore"));
    assert!(script.contains("--serial-port"));
    assert!(script.contains("/dev/ttyUSB"));
    assert!(script.contains("SPDX-License-Identifier: GPL-2.0-only"));
    assert!(!script.contains("sudo "));
    assert!(!script.contains("heimdall "));
}

#[test]
fn fetch_script_verifies_successful_main_ci_artifact_and_provenance() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = read_script(&repo_root, "a30s-fetch-image.sh");
    for required in [
        "SPDX-License-Identifier: GPL-2.0-only",
        "a30s-boot-artifacts",
        "--workflow CI",
        "--event push",
        "--branch main",
        "--status success",
        "headSha",
        "gh auth status",
        "run download",
        ".sha256",
        "ci-verify",
        ".fetched",
        "source=github-actions",
        "artifact=",
        "image_sha256=",
        "boot-selftest.img",
        "boot-probe.img",
        "--commit",
        "--run-id",
        "--output",
        "--name",
    ] {
        assert!(
            script.contains(required),
            "a30s-fetch-image.sh is missing {required:?}"
        );
    }
    assert!(
        !script.contains("ci-mark"),
        "a30s-fetch-image.sh must not create CI markers"
    );
    assert!(
        !script.contains("sudo "),
        "a30s-fetch-image.sh must not request root"
    );
}

#[test]
fn flash_script_requires_fetched_image_sidecars_and_current_head() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = read_script(&repo_root, "a30s-flash.sh");
    for required in [
        ".sha256",
        ".fetched",
        ".ci",
        "image_sha256",
        "source",
        "github-actions",
        "a30s-boot-artifacts",
        "run_id",
        "git -C \"$repo_root\" rev-parse HEAD",
        "current HEAD",
        "provenance commit",
        "ci-verify",
        "--image-sha256",
        "--fetched",
    ] {
        assert!(
            script.contains(required),
            "a30s-flash.sh is missing {required:?}"
        );
    }
}

#[test]
fn fetch_script_rejects_missing_successful_run_without_network(
) -> Result<(), Box<dyn std::error::Error>> {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let temp = TempDir::new("fetch-no-run")?;
    let bin_dir = temp.path.join("bin");
    fs::create_dir_all(&bin_dir)?;
    let fake_gh = bin_dir.join("gh");
    fs::write(
        &fake_gh,
        "#!/usr/bin/env bash\nset -euo pipefail\ncase \"$1 $2\" in\n  'auth status') exit 0 ;;\n  'run list') exit 0 ;;\n  *) echo \"unexpected gh call: $*\" >&2; exit 99 ;;\nesac\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_gh, fs::Permissions::from_mode(0o755))?;
    }
    let path = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = Command::new("bash")
        .arg(repo_root.join("scripts/a30s-fetch-image.sh"))
        .args([
            "--commit",
            "0123456789abcdef0123456789abcdef01234567",
            "--name",
            "boot",
            "--output",
            temp.path.join("out").to_string_lossy().as_ref(),
        ])
        .env("PATH", path)
        .output()?;
    assert!(
        !output.status.success(),
        "fetch should fail without a successful run\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no successful CI workflow run on main found"),
        "unexpected stderr: {stderr}"
    );
    assert!(
        !temp.path.join("out").exists(),
        "fetch must not create the output directory when no run is accepted"
    );
    Ok(())
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "bootimg-script-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn arm64_image_fixture() -> Vec<u8> {
    let mut image = Vec::with_capacity(256);
    image.extend_from_slice(&0xd503_201fu32.to_le_bytes());
    image.extend_from_slice(&[0u8; 4]);
    image.extend_from_slice(&0u64.to_le_bytes());
    image.extend_from_slice(&256u64.to_le_bytes());
    image.extend_from_slice(&0x0au64.to_le_bytes());
    image.extend_from_slice(&[0u8; 24]);
    image.extend_from_slice(&0x644d_5241u32.to_le_bytes());
    image.extend_from_slice(&[0u8; 4]);
    image.resize(256, 0x41);
    image
}

#[test]
fn a30s_boot_image_honors_custom_kernel_and_output() -> Result<(), Box<dyn std::error::Error>> {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let temp = TempDir::new("custom-output")?;
    let kernel = temp.path.join("Image");
    fs::write(&kernel, arm64_image_fixture())?;
    let target_dir = temp.path.join("cargo-target");

    let cases = [
        (
            temp.path.join("separate/custom-boot.img"),
            vec![
                String::from("--kernel"),
                kernel.display().to_string(),
                String::from("--output"),
                temp.path
                    .join("separate/custom-boot.img")
                    .display()
                    .to_string(),
            ],
        ),
        (
            temp.path.join("equals/custom-boot.img"),
            vec![
                format!("--kernel={}", kernel.display()),
                format!(
                    "--output={}",
                    temp.path.join("equals/custom-boot.img").display()
                ),
            ],
        ),
    ];

    for (output_path, args) in cases {
        let output = Command::new("bash")
            .arg(repo_root.join("scripts/a30s-boot-image.sh"))
            .args(&args)
            .env("CARGO_TARGET_DIR", &target_dir)
            .output()?;
        assert!(
            output.status.success(),
            "script failed for output {}: status {:?}\nstdout:\n{}\nstderr:\n{}",
            output_path.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output_path.is_file(),
            "custom output {} was not created",
            output_path.display()
        );
        assert!(
            fs::metadata(&output_path)
                .map(|metadata| metadata.len() > 0)
                .unwrap_or(false),
            "custom output {} is empty",
            output_path.display()
        );
    }
    Ok(())
}

#[test]
fn a30s_boot_image_help_does_not_require_a_kernel() -> Result<(), Box<dyn std::error::Error>> {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = Command::new("bash")
        .arg(repo_root.join("scripts/a30s-boot-image.sh"))
        .arg("--help")
        .env("A30S_KERNEL", "/nonexistent/kernel")
        .output()?;
    assert!(
        output.status.success(),
        "help failed: {:?}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("usage: scripts/a30s-boot-image.sh"));
    Ok(())
}
