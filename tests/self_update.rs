use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

#[path = "../src/test_desktop_isolation.rs"]
mod test_desktop_isolation;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
static SEQ: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new(prefix: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("gv_it_update_{prefix}_{}_{id}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn gv_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ぐらびゅ"))
}

#[test]
fn real_process_times_out_before_touching_files_while_parent_is_alive() {
    test_desktop_isolation::assert_isolated_desktop();
    let root = TestDir::new("live_parent");
    let target = root.path().join("ぐらびゅ.exe");
    let old = target.with_extension("exe.old");
    std::fs::write(&target, b"CURRENT").unwrap();
    std::fs::write(&old, b"PREVIOUS").unwrap();
    let pid = std::process::id().to_string();
    let output = Command::new(gv_exe())
        .args(["--apply-update", "--no-ui", "--pid", &pid, "--target"])
        .arg(&target)
        .arg("--work-dir")
        .arg(root.path())
        .current_dir(root.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains(&format!("PID {pid}）の終了待機が時間切れになりました")),
        "{stderr}"
    );
    assert_eq!(std::fs::read(target).unwrap(), b"CURRENT");
    assert_eq!(std::fs::read(old).unwrap(), b"PREVIOUS");
}

#[test]
fn real_process_apply_update_special_chars_and_parent_wait() {
    test_desktop_isolation::assert_isolated_desktop();
    let root = TestDir::new("special");
    let install = root.path().join("John (Work) & 100% 📁");
    let work = root.path().join("work %TEMP% & (1) 📁");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    let target = install.join("ぐらびゅ.exe");
    let staged = work.join("update.exe");
    let extra_src = work.join("ぐらびゅ.default.toml");
    let extra_dst = install.join("ぐらびゅ.default.toml");

    std::fs::write(&target, b"OLD_PLACEHOLDER").unwrap();
    std::fs::copy(gv_exe(), &staged).unwrap();
    std::fs::write(&extra_src, b"NEW_TOML").unwrap();
    std::fs::write(&extra_dst, b"OLD_TOML").unwrap();

    let mut parent = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::ReadLine()",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let parent_pid = parent.id();

    let stderr_log = root.path().join("apply_stderr.log");
    let stderr_file = std::fs::File::create(&stderr_log).unwrap();
    let mut updater = Command::new(&staged)
        .args([
            "--apply-update",
            "--no-ui",
            "--pid",
            &parent_pid.to_string(),
            "--target",
            &target.to_string_lossy(),
            "--work-dir",
            &work.to_string_lossy(),
            "--extra",
            "ぐらびゅ.default.toml",
        ])
        .current_dir(&work)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(stderr_file))
        .spawn()
        .unwrap();

    assert!(parent.try_wait().unwrap().is_none());
    let before_exit = std::fs::read(&target).unwrap() == b"OLD_PLACEHOLDER";
    assert!(parent.wait().unwrap().success());
    let status = updater.wait().unwrap();

    assert!(
        status.success(),
        "stderr: {}",
        std::fs::read_to_string(&stderr_log).unwrap_or_default()
    );
    let dir_name = root.path().file_name().unwrap().to_os_string();
    let _ = Command::new("powershell")
        .env("GV_TEST_DIR_NAME", &dir_name)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-Process | Where-Object { $_.Path -and $_.Path.Contains($env:GV_TEST_DIR_NAME) } | Stop-Process -Force",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    assert!(before_exit, "親プロセスの終了前に配置先が書き換わった");

    assert_eq!(
        std::fs::read(&target).unwrap(),
        std::fs::read(&staged).unwrap()
    );
    if let Ok(old_bytes) = std::fs::read(target.with_extension("exe.old")) {
        assert_eq!(old_bytes, b"OLD_PLACEHOLDER");
    }
    assert_eq!(std::fs::read(&extra_dst).unwrap(), b"NEW_TOML");
}

#[test]
fn real_process_apply_update_fails_cleanly_when_target_or_extra_is_locked() {
    let root = TestDir::new("locked");
    let install = root.path().join("install");
    let work = root.path().join("work");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    let target = install.join("ぐらびゅ.exe");
    let staged = work.join("update.exe");
    let extra_src = work.join("extra.toml");
    let extra_dst = install.join("extra.toml");

    std::fs::write(&target, b"OLD_EXE").unwrap();
    std::fs::copy(gv_exe(), &staged).unwrap();
    std::fs::write(&extra_src, b"NEW_EXTRA").unwrap();
    std::fs::write(&extra_dst, b"OLD_EXTRA").unwrap();

    {
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&target)
            .unwrap();
        let output = Command::new(&staged)
            .args([
                "--apply-update",
                "--no-ui",
                "--pid",
                &u32::MAX.to_string(),
                "--target",
                &target.to_string_lossy(),
                "--work-dir",
                &work.to_string_lossy(),
                "--extra",
                "extra.toml",
            ])
            .current_dir(&work)
            .output()
            .unwrap();
        assert!(!output.status.success());
    }
    assert_eq!(std::fs::read(&target).unwrap(), b"OLD_EXE");
    assert_eq!(std::fs::read(&extra_dst).unwrap(), b"OLD_EXTRA");
    assert!(!target.with_extension("exe.old").exists());

    {
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&extra_dst)
            .unwrap();
        let output = Command::new(&staged)
            .args([
                "--apply-update",
                "--no-ui",
                "--pid",
                &u32::MAX.to_string(),
                "--target",
                &target.to_string_lossy(),
                "--work-dir",
                &work.to_string_lossy(),
                "--extra",
                "extra.toml",
            ])
            .current_dir(&work)
            .output()
            .unwrap();
        assert!(!output.status.success());
    }
    assert_eq!(std::fs::read(&target).unwrap(), b"OLD_EXE");
    assert_eq!(std::fs::read(&extra_dst).unwrap(), b"OLD_EXTRA");
    assert!(!target.with_extension("exe.old").exists());
}

#[test]
fn real_process_apply_update_after_crash_preserves_backup_and_guides_correctly() {
    let root = TestDir::new("crash_restart");
    let install = root.path().join("install");
    let work = root.path().join("work");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    let target = install.join("ぐらびゅ.exe");
    let old = target.with_extension("exe.old");
    let staged = work.join("update.exe");
    std::fs::copy(gv_exe(), &staged).unwrap();

    std::fs::write(&old, b"ORIGINAL_OLD").unwrap();
    let output = Command::new(&staged)
        .args([
            "--apply-update",
            "--no-ui",
            "--pid",
            &u32::MAX.to_string(),
            "--target",
            &target.to_string_lossy(),
            "--work-dir",
            &work.to_string_lossy(),
        ])
        .current_dir(&work)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ぐらびゅ.exeへ名前を戻してください"),
        "{stderr}"
    );
    assert_eq!(std::fs::read(&old).unwrap(), b"ORIGINAL_OLD");

    std::fs::write(&target, b"CURRENT_OK").unwrap();
    let output = Command::new(&staged)
        .args([
            "--apply-update",
            "--no-ui",
            "--pid",
            &u32::MAX.to_string(),
            "--target",
            &target.to_string_lossy(),
            "--work-dir",
            &work.to_string_lossy(),
        ])
        .current_dir(&work)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("実行中の他のぐらびゅをすべて閉じて"),
        "{stderr}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"CURRENT_OK");
    assert_eq!(std::fs::read(&old).unwrap(), b"ORIGINAL_OLD");
}
