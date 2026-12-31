use crate::util::to_wide;
use anyhow::{Context as _, Result};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FILEOPENDIALOGOPTIONS, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT,
    FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileDialog,
    SIGDN_FILESYSPATH,
};
use windows::core::{GUID, PCWSTR};

const ERROR_CANCELLED_HRESULT: u32 = 0x800704C7;

fn extension_filter_spec<'a>(extensions: impl IntoIterator<Item = &'a str>) -> String {
    extensions
        .into_iter()
        .map(|extension| format!("*{extension}"))
        .collect::<Vec<_>>()
        .join(";")
}

fn open_file_filters(
    registry: &crate::extension_registry::ExtensionRegistry,
) -> Vec<(&'static str, String)> {
    let images = registry.image_extensions();
    let mut containers = registry.archive_extensions();
    containers.push(crate::extension_registry::PDF_EXTENSION);
    let bookmarks = crate::bookmark::BOOKMARK_EXTENSIONS;
    let supported = images
        .iter()
        .copied()
        .chain(containers.iter().copied())
        .chain(bookmarks.iter().copied());
    vec![
        ("対応ファイル", extension_filter_spec(supported)),
        ("画像", extension_filter_spec(images)),
        ("アーカイブ・PDF", extension_filter_spec(containers)),
        (
            "ブックマーク",
            extension_filter_spec(bookmarks.iter().copied()),
        ),
        ("すべてのファイル", "*.*".to_string()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_file_types_include_registered_extensions_and_bookmarks() {
        let mut registry = crate::extension_registry::ExtensionRegistry::new();
        registry.register_image_extensions(&[".psd".to_string()]);
        registry.register_archive_extensions(&[".lzh".to_string()]);
        let filters = open_file_filters(&registry);
        assert_eq!(
            filters.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            [
                "対応ファイル",
                "画像",
                "アーカイブ・PDF",
                "ブックマーク",
                "すべてのファイル"
            ]
        );
        let expected = registry
            .image_extensions()
            .into_iter()
            .chain(registry.archive_extensions())
            .chain([crate::extension_registry::PDF_EXTENSION])
            .chain(crate::bookmark::BOOKMARK_EXTENSIONS.iter().copied());
        let supported: Vec<_> = filters[0].1.split(';').collect();
        for extension in expected {
            assert!(
                supported.contains(&format!("*{extension}").as_str()),
                "{extension}"
            );
        }
        assert!(filters[1].1.split(';').any(|spec| spec == "*.psd"));
        assert!(filters[2].1.split(';').any(|spec| spec == "*.lzh"));
    }
}

pub fn open_file_dialog(
    hwnd: HWND,
    initial_dir: Option<&Path>,
    registry: &crate::extension_registry::ExtensionRegistry,
) -> Result<Option<PathBuf>> {
    select_path(
        hwnd,
        &FileOpenDialog,
        FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST,
        |dialog| {
            set_initial_folder(dialog, initial_dir)?;
            set_file_types(dialog, &open_file_filters(registry))
        },
    )
}

pub fn open_folder_dialog(hwnd: HWND, initial_dir: Option<&Path>) -> Result<Option<PathBuf>> {
    select_folder_dialog(hwnd, "フォルダを開く", initial_dir)
}

pub fn select_folder_dialog(
    hwnd: HWND,
    title: &str,
    initial_dir: Option<&Path>,
) -> Result<Option<PathBuf>> {
    select_path(
        hwnd,
        &FileOpenDialog,
        FOS_PATHMUSTEXIST | FOS_PICKFOLDERS,
        |dialog| {
            let title = to_wide(title);
            unsafe { dialog.SetTitle(PCWSTR(title.as_ptr()))? };
            set_initial_folder(dialog, initial_dir)
        },
    )
}

#[derive(Default)]
pub struct SaveFileDialogParams<'a> {
    pub default_name: &'a str,
    pub filter_name: &'a str,
    pub filter_ext: &'a str,
    pub default_ext: &'a str,
    pub initial_dir: Option<&'a Path>,
    pub title: Option<&'a str>,
    pub ok_button_label: Option<&'a str>,
}

pub fn save_file_dialog(hwnd: HWND, params: SaveFileDialogParams<'_>) -> Result<Option<PathBuf>> {
    let SaveFileDialogParams {
        default_name,
        filter_name,
        filter_ext,
        default_ext,
        initial_dir,
        title,
        ok_button_label,
    } = params;
    select_path(hwnd, &FileSaveDialog, FOS_OVERWRITEPROMPT, |dialog| {
        if let Some(title) = title {
            let title = to_wide(title);
            unsafe { dialog.SetTitle(PCWSTR(title.as_ptr()))? };
        }
        if let Some(label) = ok_button_label {
            let label = to_wide(label);
            unsafe { dialog.SetOkButtonLabel(PCWSTR(label.as_ptr()))? };
        }
        set_initial_folder(dialog, initial_dir)?;
        set_file_types(dialog, &[(filter_name, filter_ext.to_string())])?;
        // デフォルト拡張子の補完設定 (ユーザーがファイル名から拡張子を削除した場合に Windows
        // 側で自動補完される)。先頭ドット無しの拡張子文字列を渡す必要がある。
        if !default_ext.is_empty() {
            let extension = to_wide(default_ext);
            unsafe { dialog.SetDefaultExtension(PCWSTR(extension.as_ptr()))? };
        }
        let name = to_wide(default_name);
        unsafe { dialog.SetFileName(PCWSTR(name.as_ptr()))? };
        Ok(())
    })
}

pub fn open_bookmark_dialog(hwnd: HWND) -> Result<Option<PathBuf>> {
    select_path(
        hwnd,
        &FileOpenDialog,
        FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST,
        |dialog| {
            let bookmark_dir = crate::bookmark::bookmark_dir();
            let _ = std::fs::create_dir_all(&bookmark_dir);
            set_initial_folder(dialog, Some(&bookmark_dir))?;
            let bookmarks = crate::bookmark::BOOKMARK_EXTENSIONS.iter().copied();
            set_file_types(
                dialog,
                &[
                    ("ぐらびゅブックマーク", extension_filter_spec(bookmarks)),
                    ("すべてのファイル", "*.*".to_string()),
                ],
            )
        },
    )
}

fn select_path(
    hwnd: HWND,
    dialog_class: &GUID,
    options: FILEOPENDIALOGOPTIONS,
    configure: impl FnOnce(&IFileDialog) -> Result<()>,
) -> Result<Option<PathBuf>> {
    #[cfg(test)]
    if let Some(path) = crate::shell::file_operations::test_driver::selected_path() {
        return Ok(Some(path));
    }
    let dialog: IFileDialog = unsafe { CoCreateInstance(dialog_class, None, CLSCTX_INPROC_SERVER) }
        .context("選択ダイアログの作成失敗")?;
    unsafe { dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | options)? };
    configure(&dialog)?;

    match unsafe { dialog.Show(Some(hwnd)) } {
        Ok(()) => {}
        Err(e) if e.code().0 as u32 == ERROR_CANCELLED_HRESULT => return Ok(None),
        Err(e) => return Err(e.into()),
    }

    // SAFETY: GetDisplayNameが返すNUL終端文字列は呼び出し側が所有し、読み終えた後に1回だけ解放する。
    let path = unsafe {
        let raw = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.0 as *const _));
        path?
    };
    Ok(Some(PathBuf::from(path)))
}

fn set_initial_folder(dialog: &IFileDialog, dir: Option<&Path>) -> Result<()> {
    if let Some(item) = dir.and_then(create_shell_item) {
        unsafe { dialog.SetFolder(&item)? };
    }
    Ok(())
}

fn set_file_types(dialog: &IFileDialog, types: &[(&str, String)]) -> Result<()> {
    let types: Vec<_> = types
        .iter()
        .map(|(name, spec)| (to_wide(name), to_wide(spec)))
        .collect();
    let filters: Vec<_> = types
        .iter()
        .map(|(name, spec)| COMDLG_FILTERSPEC {
            pszName: PCWSTR(name.as_ptr()),
            pszSpec: PCWSTR(spec.as_ptr()),
        })
        .collect();
    // SAFETY: 各PCWSTRが指す末尾NUL付きの文字列は、呼び出しが終わるまでtypesが保持する。
    unsafe { dialog.SetFileTypes(&filters)? };
    Ok(())
}

fn create_shell_item(dir: &Path) -> Option<windows::Win32::UI::Shell::IShellItem> {
    unsafe {
        let dir_wide: Vec<u16> = dir
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        windows::Win32::UI::Shell::SHCreateItemFromParsingName(
            windows::core::PCWSTR(dir_wide.as_ptr()),
            None,
        )
        .ok()
    }
}
