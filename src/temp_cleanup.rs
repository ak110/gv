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

pub(crate) fn is_cleanup_target(root: &Path, path: &Path) -> io::Result<bool> {
    let Some((parent, name)) = path.parent().zip(path.file_name()) else {
        return Ok(false);
    };
    let root = match root.canonicalize() {
        Ok(root) => root,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let parent = parent.canonicalize()?;
    let Ok(relative) = parent.strip_prefix(root) else {
        return Ok(false);
    };
    if let Some(directory) = relative.iter().next() {
        return Ok(matches!(
            directory.to_str().and_then(parse_temp_name),
            Some((TempPurpose::Archive | TempPurpose::Update, _))
        ));
    }
    let is_paste = |name: &std::ffi::OsStr| {
        matches!(
            parse_temp_name(&name.to_string_lossy().to_ascii_lowercase()),
            Some((TempPurpose::Paste, _))
        )
    };
    if is_paste(name) {
        return Ok(true);
    }
    match path.canonicalize() {
        Ok(existing) => Ok(existing.file_name().is_some_and(is_paste)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub(crate) fn cleanup_in(root: &Path, my_pid: u32, is_alive: impl Fn(u32) -> bool) {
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
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if crate::document::utils::is_reparse_point(&meta) {
            continue;
        }
        if purpose == TempPurpose::Update && meta.is_dir() {
            remove_unused_update_dir(&path);
        } else if purpose == TempPurpose::Archive && meta.is_dir() {
            let _ = std::fs::remove_dir_all(path);
        } else if purpose == TempPurpose::Paste && meta.is_file() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 更新の作業フォルダは、作成したgvの終了後も更新用の新しい実行ファイル（旧版では更新用バッチ）がカレントディレクトリとして使う。 (pyfltr: allow-comment)
/// カレントディレクトリとして使われているフォルダは名前を変えられないため、名前を変えられた時だけ使われていないとみなして削除する。 (pyfltr: allow-comment)
/// 名前を変えた後はほかのgvから同じフォルダとして見えないため、削除の途中で別のプロセスが使い始めることもない。 (pyfltr: allow-comment)
fn remove_unused_update_dir(path: &Path) {
    let Some(root) = path.parent() else {
        return;
    };
    let claimed = next_path(root, TempPurpose::Update, ".removing");
    if std::fs::rename(path, &claimed).is_ok() {
        let _ = std::fs::remove_dir_all(&claimed);
    }
}

fn parse_temp_name(name: &str) -> Option<(TempPurpose, u32)> {
    let (purpose, rest) = if let Some(rest) = name.strip_prefix("gv_paste_") {
        (TempPurpose::Paste, rest.strip_suffix(".png")?)
    } else if let Some(rest) = name.strip_prefix("gv_update_") {
        (
            TempPurpose::Update,
            rest.strip_suffix(".removing").unwrap_or(rest),
        )
    } else {
        (
            TempPurpose::Archive,
            name.strip_prefix("gv_archive_")
                .or_else(|| name.strip_prefix("gv3_archive_"))?,
        )
    };
    let pid = match rest.split_once('_') {
        Some((pid, sequence)) if sequence.parse::<u64>().ok()?.to_string() == sequence => pid,
        None if purpose != TempPurpose::Paste => rest,
        _ => return None,
    };
    let number = pid.parse::<u32>().ok()?;
    (number != 0 && number.to_string() == pid).then_some((purpose, number))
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
            (format!("gv_update_{dead}_3.removing"), true),
            (format!("gv_update_{dead}.removing"), true),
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
        for (name, directory) in [
            ("gv_archive_4294967295_notes", true),
            ("gv3_archive_4294967295_2_more", true),
            ("gv_archive_4294967295_2", false),
            ("gv_paste_4294967295_1.png", true),
            ("gv_paste_4294967295_1.png.bak", false),
            ("gv_update_4294967295_2", false),
            ("gv_update_4294967295_+3", true),
            ("gv_update_4294967295_2.removing", false),
            ("gv_update_4294967295_3.removing.more", true),
            ("gv_archive_4294967295_2.removing", true),
        ] {
            let path = root.join(name);
            let file = if directory {
                std::fs::create_dir(&path).unwrap();
                path.join("notes.txt")
            } else {
                path
            };
            std::fs::write(&file, b"owned").unwrap();
            preserved.push(file);
        }
        for pid in [own, live] {
            for purpose in ["archive", "paste", "update"] {
                let path = root.join(format!("gv_{purpose}_{pid}_0"));
                let file = if purpose == "paste" {
                    path.with_extension("png")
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
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&format!("gv_update_{own}_"))
                    && entry.file_name().to_string_lossy().ends_with(".removing")
            })
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn cleanup_keeps_update_dir_used_as_current_directory_until_released() {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let root = crate::test_helpers::TempDir::new("temp_cleanup_in_use");
        let own = std::process::id();
        for suffix in ["", ".removing"] {
            let work = root.join(format!("gv_update_{}_0{suffix}", u32::MAX));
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
}
