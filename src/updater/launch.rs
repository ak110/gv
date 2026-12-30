use anyhow::{Context as _, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 公開済みの古い版が新しい実行ファイルを起動する時の公開契約。 (pyfltr: allow-comment)
/// `--pid`・`--target`・`--work-dir`・`--extra`を含め、将来の版でも互換性を保つ。 (pyfltr: allow-comment)
pub const APPLY_UPDATE_ARG: &str = "--apply-update";
/// 終了待機の時間切れの試験を短くするための引数。通常の更新では渡さず、既定の待機時間を使う。 (pyfltr: allow-comment)
pub(super) const WAIT_TIMEOUT_ARG: &str = "--wait-timeout-ms";

pub(super) fn build_apply_update_args(
    pid: u32,
    target_exe: &Path,
    work_dir: &Path,
    extra_files: &[PathBuf],
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--pid"),
        OsString::from(pid.to_string()),
        OsString::from("--target"),
        target_exe.as_os_str().to_owned(),
        OsString::from("--work-dir"),
        work_dir.as_os_str().to_owned(),
    ];
    for extra in extra_files {
        if let Some(name) = extra.file_name() {
            args.push(OsString::from("--extra"));
            args.push(name.to_owned());
        }
    }
    args
}

pub(super) fn launch_updater_exe(
    staged_exe: &Path,
    target_exe: &Path,
    work_dir: &Path,
    extra_files: &[PathBuf],
    pid: u32,
    error_log: Option<std::fs::File>,
    wait_timeout: Option<Duration>,
) -> Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;

    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let args = build_apply_update_args(pid, target_exe, work_dir, extra_files);
    let mut command = std::process::Command::new(staged_exe);
    command
        .arg(APPLY_UPDATE_ARG)
        .args(&args)
        .current_dir(work_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_BREAKAWAY_FROM_JOB);

    if let Some(file) = error_log {
        command.arg("--no-ui").stderr(file);
    }
    if let Some(timeout) = wait_timeout {
        command
            .arg(WAIT_TIMEOUT_ARG)
            .arg(timeout.as_millis().to_string());
    }
    command
        .spawn()
        .or_else(|_| command.creation_flags(0).spawn())
        .context("新しい実行ファイルの起動失敗")
}
