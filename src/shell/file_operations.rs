use anyhow::{Context as _, Result};
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::Foundation::HWND;

/// 内容を完成させてから保存先へ反映する。書き込み・置換に失敗しても既存内容を残す。
///
/// 同一フォルダで作成するため、置換が別ボリュームへのコピーにならない。
/// Windowsではstd::fs::renameが既存ファイルの置換を行い、共有違反・読み取り専用なら失敗する。
pub fn save_atomic(
    path: &Path,
    write_contents: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    let pending = PendingSave::write(path, write_contents)?;
    std::fs::rename(&pending.path, path)
        .with_context(|| format!("保存先を置換できませんでした: {}", path.display()))
}

pub fn save_unique(
    directory: &Path,
    name: &str,
    write_contents: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    let paths = crate::archive::filename_candidates(directory, name).filter(|path| !path.exists());
    save_new(paths, write_contents)
}

pub fn save_new(
    mut paths: impl Iterator<Item = PathBuf>,
    write_contents: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
    use windows::Win32::Storage::FileSystem::MoveFileW;
    use windows::core::{HRESULT, HSTRING};

    let path = paths.next().context("保存先の候補がありません")?;
    let pending = PendingSave::write(&path, write_contents)?;
    let from = HSTRING::from(pending.path.as_path());
    for path in std::iter::once(path).chain(paths) {
        let to = HSTRING::from(path.as_path());
        match unsafe { MoveFileW(&from, &to) } {
            Ok(()) => return Ok(()),
            Err(e)
                if [ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS]
                    .iter()
                    .any(|code| e.code() == HRESULT::from_win32(code.0)) => {}
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("保存先を作成できませんでした: {}", path.display()));
            }
        }
    }
    anyhow::bail!("保存先はすでに存在します")
}

pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    save_atomic(path, |file| file.write_all(data).map_err(Into::into))
}

pub fn copy_atomic(source: &Path, destination: &Path) -> Result<()> {
    save_atomic(destination, |file| copy_contents(source, file))
}

pub fn copy_contents(source: &Path, file: &mut File) -> Result<()> {
    let mut source_file = File::open(source)
        .with_context(|| format!("コピー元を開けませんでした: {}", source.display()))?;
    std::io::copy(&mut source_file, file)?;
    file.set_permissions(source_file.metadata()?.permissions())?;
    Ok(())
}

struct PendingSave {
    path: PathBuf,
    file: Option<File>,
}

impl PendingSave {
    fn write(path: &Path, write_contents: impl FnOnce(&mut File) -> Result<()>) -> Result<Self> {
        let mut pending = Self::create(path)?;
        let mut file = pending.file.take().expect("新規保存ファイルが存在する");
        write_contents(&mut file)?;
        file.sync_all()?;
        drop(file);
        Ok(pending)
    }

    fn create(destination: &Path) -> Result<Self> {
        static NEXT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let directory = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        loop {
            let sequence = NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = directory.join(format!(".gv-save-{}-{sequence}.tmp", std::process::id()));
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "保存用ファイルを作成できませんでした: {}",
                            directory.display()
                        )
                    });
                }
            }
        }
    }
}

impl Drop for PendingSave {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn delete_to_recycle_bin(hwnd: HWND, paths: &[&Path]) -> Result<bool> {
    #[cfg(test)]
    if test_driver::intercept_operation("delete", paths) {
        return Ok(false);
    }
    if paths.is_empty() {
        return Ok(false);
    }
    unsafe {
        let op = create_file_operation(hwnd, FOFLAG_ALLOWUNDO | FOFLAG_WANTNUKEWARNING)?;
        for path in paths {
            let item = create_shell_item_strict(path)?;
            op.DeleteItem(&item, None)
                .context("DeleteItemの設定に失敗しました")?;
        }
        perform_operations(&op, "ファイル削除に失敗しました")
    }
}

pub fn move_files(hwnd: HWND, paths: &[&Path], dest: &Path) -> Result<bool> {
    #[cfg(test)]
    if test_driver::intercept_operation("move", paths) {
        return Ok(false);
    }
    if paths.is_empty() {
        return Ok(false);
    }
    unsafe {
        let op = create_file_operation(hwnd, FOFLAG_ALLOWUNDO)?;
        let dest_folder = create_shell_item_strict(dest)?;
        for path in paths {
            let item = create_shell_item_strict(path)?;
            op.MoveItem(&item, &dest_folder, None, None)
                .context("MoveItemの設定に失敗しました")?;
        }
        perform_operations(
            &op,
            &format!("ファイル移動に失敗しました\n  dest: {}", dest.display()),
        )
    }
}

pub fn move_single_file(hwnd: HWND, src: &Path, dest: &Path) -> Result<bool> {
    #[cfg(test)]
    if test_driver::intercept_operation("move_single", &[src]) {
        return Ok(false);
    }
    unsafe {
        let op = create_file_operation(hwnd, FOFLAG_ALLOWUNDO)?;
        let src_item = create_shell_item_strict(src)?;
        let dest_parent = dest
            .parent()
            .context("移動先の親ディレクトリが存在しない")?;
        let dest_folder = create_shell_item_strict(dest_parent)?;
        let new_name = dest.file_name().context("移動先のファイル名が存在しない")?;
        let new_name_wide: Vec<u16> = new_name.encode_wide().chain(std::iter::once(0)).collect();
        op.MoveItem(
            &src_item,
            &dest_folder,
            windows::core::PCWSTR(new_name_wide.as_ptr()),
            None,
        )
        .context("MoveItemの設定に失敗しました")?;
        perform_operations(
            &op,
            &format!(
                "ファイル移動に失敗しました\n  src: {}\n  dest: {}",
                src.display(),
                dest.display()
            ),
        )
    }
}

use windows::Win32::UI::Shell::FILEOPERATION_FLAGS;

const FOFLAG_ALLOWUNDO: FILEOPERATION_FLAGS = FILEOPERATION_FLAGS(0x0040);
const FOFLAG_WANTNUKEWARNING: FILEOPERATION_FLAGS = FILEOPERATION_FLAGS(0x4000);

unsafe fn create_file_operation(
    hwnd: HWND,
    flags: FILEOPERATION_FLAGS,
) -> Result<windows::Win32::UI::Shell::IFileOperation> {
    #[cfg(test)]
    let flags = if test_driver::confirm_overwrite() {
        const FOFLAG_NOCONFIRMATION: FILEOPERATION_FLAGS = FILEOPERATION_FLAGS(0x0010);
        flags | FOFLAG_NOCONFIRMATION
    } else {
        flags
    };
    unsafe {
        let op: windows::Win32::UI::Shell::IFileOperation =
            windows::Win32::System::Com::CoCreateInstance(
                &windows::Win32::UI::Shell::FileOperation,
                None,
                windows::Win32::System::Com::CLSCTX_INPROC_SERVER,
            )
            .context("IFileOperation作成失敗")?;
        op.SetOwnerWindow(hwnd)?;
        op.SetOperationFlags(flags)?;
        Ok(op)
    }
}

unsafe fn perform_operations(
    op: &windows::Win32::UI::Shell::IFileOperation,
    error_msg: &str,
) -> Result<bool> {
    unsafe {
        op.PerformOperations().context(error_msg.to_string())?;
        let aborted = op.GetAnyOperationsAborted()?;
        Ok(!aborted.as_bool())
    }
}

fn create_shell_item_strict(path: &Path) -> Result<windows::Win32::UI::Shell::IShellItem> {
    let path = crate::util::strip_extended_length_prefix(path);
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        windows::Win32::UI::Shell::SHCreateItemFromParsingName(
            windows::core::PCWSTR(wide.as_ptr()),
            None,
        )
        .with_context(|| format!("ShellItem作成失敗: {}", path.display()))
    }
}

#[cfg(test)]
pub(crate) mod test_driver {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    type CapturedOperations = Vec<(&'static str, Vec<PathBuf>)>;

    #[derive(Default)]
    struct Driver {
        selected: Option<PathBuf>,
        operations: CapturedOperations,
        allow_real_operations: bool,
        confirm_overwrite: bool,
    }

    thread_local! {
        static DRIVER: RefCell<Option<Driver>> = const { RefCell::new(None) };
    }

    pub(crate) fn with_selected_path(
        selected: PathBuf,
        action: impl FnOnce(),
    ) -> CapturedOperations {
        with_driver(selected, false, false, action)
    }

    pub(crate) fn with_selected_path_and_real_operations(
        selected: PathBuf,
        action: impl FnOnce(),
    ) -> CapturedOperations {
        with_driver(selected, true, false, action)
    }

    pub(crate) fn with_confirmed_overwrite(selected: PathBuf, action: impl FnOnce()) {
        with_driver(selected, true, true, action);
    }

    pub(super) fn confirm_overwrite() -> bool {
        DRIVER.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|driver| driver.confirm_overwrite)
        })
    }

    fn with_driver(
        selected: PathBuf,
        allow_real_operations: bool,
        confirm_overwrite: bool,
        action: impl FnOnce(),
    ) -> CapturedOperations {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                DRIVER.with(|slot| slot.borrow_mut().take());
            }
        }
        DRIVER.with(|slot| {
            assert!(
                slot.borrow_mut()
                    .replace(Driver {
                        selected: Some(selected),
                        operations: Vec::new(),
                        allow_real_operations,
                        confirm_overwrite,
                    })
                    .is_none()
            );
        });
        let _reset = Reset;
        // Shellが確認画面を出すと閉じる人がいないため、試験を待たせ続けずに失敗させる。 (pyfltr: allow-comment)
        let (finished, wait) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let limit = std::time::Duration::from_mins(1);
            if wait.recv_timeout(limit) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                eprintln!("ファイル操作の確認画面が出たか、操作が60秒で終わらない");
                std::process::exit(1);
            }
        });
        action();
        drop(finished);
        DRIVER.with(|slot| std::mem::take(&mut slot.borrow_mut().as_mut().unwrap().operations))
    }

    pub(crate) fn selected_path() -> Option<PathBuf> {
        DRIVER.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|driver| driver.selected.clone())
        })
    }

    pub(super) fn intercept_operation(kind: &'static str, paths: &[&Path]) -> bool {
        DRIVER.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(driver) = slot.as_mut() else {
                return false;
            };
            driver
                .operations
                .push((kind, paths.iter().map(|path| path.to_path_buf()).collect()));
            !driver.allow_real_operations
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt as _;

    #[test]
    fn marked_copy_retries_if_another_window_finishes_first() {
        let dir = crate::test_helpers::TempDir::new("copy_race");
        save_unique(&dir, "img.png", |file| {
            file.write_all(b"second")?;
            std::fs::write(dir.join("img.png"), b"first")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read(dir.join("img.png")).unwrap(), b"first");
        assert_eq!(std::fs::read(dir.join("img_2.png")).unwrap(), b"second");
    }

    #[test]
    fn atomic_save_preserves_existing_content_on_failure_and_recovers() {
        let dir = crate::test_helpers::TempDir::new("atomic_save");
        let destination = dir.join("保存先.dat");
        std::fs::write(&destination, b"original").unwrap();

        let err = save_atomic(&destination, |file| {
            file.write_all(b"partial")?;
            Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into())
        })
        .unwrap_err();
        assert_eq!(
            err.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::Interrupted
        );
        assert_eq!(std::fs::read(&destination).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

        let locked = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&destination)
            .unwrap();
        let err = write_atomic(&destination, b"replacement").unwrap_err();
        drop(locked);
        assert!(err.to_string().starts_with("保存先を置換できませんでした:"));
        assert_eq!(std::fs::read(&destination).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        write_atomic(&destination, b"replacement").unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"replacement");

        let copy = dir.join("複製.dat");
        copy_atomic(&destination, &copy).unwrap();
        copy_atomic(&copy, &copy).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"replacement");
        let err = copy_atomic(&dir.join("missing"), &copy).unwrap_err();
        assert_eq!(
            err.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(std::fs::read(&copy).unwrap(), b"replacement");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let original_permissions = std::fs::metadata(&destination).unwrap().permissions();
        let mut readonly_permissions = original_permissions.clone();
        readonly_permissions.set_readonly(true);
        std::fs::set_permissions(&destination, readonly_permissions).unwrap();
        let locked_copy = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&copy)
            .unwrap();
        assert!(copy_atomic(&destination, &copy).is_err());
        drop(locked_copy);
        std::fs::set_permissions(&destination, original_permissions).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"replacement");
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        let mut expected = vec![destination.file_name().unwrap(), copy.file_name().unwrap()];
        expected.sort();
        assert_eq!(names, expected);
    }
}
