use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER};
use windows::Win32::System::Threading::OpenProcess;
use windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TempPurpose {
    Archive,
    Paste,
    Update,
}

impl TempPurpose {
    fn name(self) -> &'static str {
        match self {
            Self::Archive => "archive",
            Self::Paste => "paste",
            Self::Update => "update",
        }
    }
}

static NEXT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn next_path(root: &Path, purpose: TempPurpose, extension: &str) -> PathBuf {
    let sequence = NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    root.join(format!(
        "gv_{}_{}_{sequence}{extension}",
        purpose.name(),
        std::process::id()
    ))
}

pub fn create_temp_dir(purpose: TempPurpose) -> io::Result<PathBuf> {
    create_temp_dir_in(&std::env::temp_dir(), purpose)
}

pub fn create_temp_dir_in(root: &Path, purpose: TempPurpose) -> io::Result<PathBuf> {
    loop {
        let path = next_path(root, purpose, "");
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

pub fn create_paste_file(root: &Path) -> io::Result<(PathBuf, File)> {
    loop {
        let path = next_path(root, TempPurpose::Paste, ".png");
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

pub fn cleanup_orphaned_temp_dirs() {
    cleanup_in(&std::env::temp_dir(), std::process::id(), is_process_alive);
}

fn cleanup_in(root: &Path, my_pid: u32, is_alive: impl Fn(u32) -> bool) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some((purpose, pid)) = parse_temp_name(name_str) else {
            continue;
        };

        if pid == my_pid || is_alive(pid) {
            continue;
        }

        let path = entry.path();
        if purpose == TempPurpose::Update {
            remove_unused_update_dir(&path);
        } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = std::fs::remove_dir_all(path);
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 更新の作業フォルダは、作成したgvの終了後も更新用の新しい実行ファイル（旧版では更新用バッチ）がカレントディレクトリとして使う。 (pyfltr: allow-comment)
/// カレントディレクトリとして使われているフォルダは名前を変えられないため、名前を変えられた時だけ使われていないとみなして削除する。 (pyfltr: allow-comment)
/// 名前を変えた後はほかのgvから同じフォルダとして見えないため、削除の途中で別のプロセスが使い始めることもない。 (pyfltr: allow-comment)
fn remove_unused_update_dir(path: &Path) {
    let mut claimed = path.as_os_str().to_owned();
    claimed.push(".removing");
    let claimed = PathBuf::from(claimed);
    if std::fs::rename(path, &claimed).is_ok() {
        let _ = std::fs::remove_dir_all(&claimed);
    }
}

fn parse_temp_name(name: &str) -> Option<(TempPurpose, u32)> {
    for purpose in [
        TempPurpose::Archive,
        TempPurpose::Paste,
        TempPurpose::Update,
    ] {
        let prefix = format!("gv_{}_", purpose.name());
        if let Some(rest) = name.strip_prefix(&prefix) {
            return Some((purpose, rest.split('_').next()?.parse().ok()?));
        }
    }
    let rest = name.strip_prefix("gv3_archive_")?;
    Some((TempPurpose::Archive, rest.split('_').next()?.parse().ok()?))
}

fn is_process_alive(pid: u32) -> bool {
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(handle) => {
                let _ = CloseHandle(handle);
                true
            }
            Err(error) => {
                error.code() != windows::core::HRESULT::from_win32(ERROR_INVALID_PARAMETER.0)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pid_valid() {
        assert_eq!(
            parse_temp_name("gv_archive_12345_1700000000000"),
            Some((TempPurpose::Archive, 12345))
        );
    }

    #[test]
    fn parse_pid_legacy_prefix() {
        assert_eq!(
            parse_temp_name("gv3_archive_12345_1700000000000"),
            Some((TempPurpose::Archive, 12345))
        );
    }

    #[test]
    fn parse_pid_no_timestamp() {
        assert_eq!(
            parse_temp_name("gv_archive_99"),
            Some((TempPurpose::Archive, 99))
        );
    }

    #[test]
    fn parse_pid_invalid_prefix() {
        assert_eq!(parse_temp_name("gv3_other_12345_100"), None);
    }

    #[test]
    fn parse_pid_non_numeric() {
        assert_eq!(parse_temp_name("gv_archive_abc_100"), None);
    }

    #[test]
    fn current_process_is_alive() {
        assert!(is_process_alive(std::process::id()));
    }

    #[test]
    fn dead_process_is_not_alive() {
        assert!(!is_process_alive(u32::MAX));
    }

    #[test]
    fn created_resources_are_unique_and_keep_existing_contents() {
        use std::io::Write as _;
        let root = crate::test_helpers::TempDir::new("temp_unique");
        for purpose in [TempPurpose::Archive, TempPurpose::Update] {
            let first = create_temp_dir_in(&root, purpose).unwrap();
            let second = create_temp_dir_in(&root, purpose).unwrap();
            assert_ne!(first, second);
            assert!(first.is_dir() && second.is_dir());
        }
        let (first, mut file) = create_paste_file(&root).unwrap();
        file.write_all(b"first").unwrap();
        drop(file);
        let (second, file) = create_paste_file(&root).unwrap();
        drop(file);
        assert_ne!(first, second);
        assert_eq!(std::fs::read(first).unwrap(), b"first");
    }

    #[test]
    fn cleanup_removes_dead_resources_and_keeps_live_and_own_resources() {
        let root = crate::test_helpers::TempDir::new("temp_cleanup");
        let own = std::process::id();
        let dead = u32::MAX;
        let live = own.wrapping_add(1);
        let mut removed = Vec::new();
        for (name, directory) in [
            (format!("gv_archive_{dead}_1"), true),
            (format!("gv_paste_{dead}_2.png"), false),
            (format!("gv_update_{dead}_3"), true),
            (format!("gv3_archive_{dead}_4"), true),
            (format!("gv_update_{dead}"), true),
        ] {
            let path = root.join(name);
            if directory {
                std::fs::create_dir(&path).unwrap();
                std::fs::write(path.join("update.bat"), b"orphan").unwrap();
            } else {
                std::fs::write(&path, b"orphan").unwrap();
            }
            removed.push(path);
        }
        let mut preserved = Vec::new();
        for pid in [own, live] {
            for purpose in ["archive", "paste", "update"] {
                let path = root.join(format!("gv_{purpose}_{pid}_0"));
                let file = if purpose == "paste" {
                    path
                } else {
                    std::fs::create_dir(&path).unwrap();
                    path.join("owned.txt")
                };
                std::fs::write(&file, b"owned").unwrap();
                preserved.push(file);
            }
        }
        let unrelated = root.join("other_4294967295_0");
        std::fs::write(&unrelated, b"unrelated").unwrap();
        cleanup_in(&root, own, |pid| pid == live);
        assert!(removed.iter().all(|path| !path.exists()));
        for file in preserved {
            assert_eq!(std::fs::read(file).unwrap(), b"owned");
        }
        assert_eq!(std::fs::read(unrelated).unwrap(), b"unrelated");
        let leftovers: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".removing"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn cleanup_keeps_update_dir_used_as_current_directory_until_released() {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let root = crate::test_helpers::TempDir::new("temp_cleanup_in_use");
        let own = std::process::id();
        let work = root.join(format!("gv_update_{}_0", u32::MAX));
        std::fs::create_dir(&work).unwrap();
        std::fs::write(work.join("update.bat"), b"in use").unwrap();
        // 更新用の新しい実行ファイルが作業フォルダをカレントディレクトリとして使う状況と同じく、終了したgvが作った作業フォルダを別プロセスが保持する。 (pyfltr: allow-comment)
        // 子プロセスを作らない内部コマンドだけで待たせるため、標準入力を開いたままの対話モードで止める。 (pyfltr: allow-comment)
        let mut batch = std::process::Command::new("cmd.exe")
            .arg("/q")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .current_dir(&work)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        // 子の初期化でカレントディレクトリが開かれてから試すため、応答を1行受け取る。 (pyfltr: allow-comment)
        {
            use std::io::{BufRead as _, Write as _};
            writeln!(batch.stdin.as_mut().unwrap(), "echo ready").unwrap();
            let mut reader = std::io::BufReader::new(batch.stdout.as_mut().unwrap());
            let mut line = String::new();
            while !line.contains("ready") {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            }
        }
        cleanup_in(&root, own, |_| false);
        let kept = std::fs::read(work.join("update.bat"));
        batch.kill().unwrap();
        batch.wait().unwrap();
        assert_eq!(kept.unwrap(), b"in use");

        cleanup_in(&root, own, |_| false);
        assert!(!work.exists());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    }
}
