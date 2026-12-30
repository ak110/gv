use anyhow::Result;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};

fn exe_path() -> Result<String> {
    let path = crate::paths::exe_path()?;
    Ok(path.to_string_lossy().into_owned())
}

use crate::util::to_wide;

pub(super) fn delete_key_tree(hkey: HKEY, subkey: &str) -> Result<()> {
    let result = unsafe { RegDeleteTreeW(hkey, windows::core::PCWSTR(to_wide(subkey).as_ptr())) };
    if result != ERROR_SUCCESS && result != windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
        anyhow::bail!("レジストリキー削除失敗: {subkey} (error: {result:?})");
    }
    Ok(())
}

pub(super) fn set_key_value(root: HKEY, subkey: &str, value: &str) -> Result<()> {
    write_value(root, subkey, RegistryValue::Default(value))
}

fn add_open_with_progid(extension: &str, progid: &str) -> Result<()> {
    let subkey = format!(r"Software\Classes\{extension}\OpenWithProgids");
    write_value(
        HKEY_CURRENT_USER,
        &subkey,
        RegistryValue::OpenWith { extension, progid },
    )
}

enum RegistryValue<'a> {
    Default(&'a str),
    OpenWith { extension: &'a str, progid: &'a str },
}

fn write_value(root: HKEY, subkey: &str, value: RegistryValue<'_>) -> Result<()> {
    use windows::core::PCWSTR;

    let mut hkey = HKEY::default();
    let result = unsafe { RegCreateKeyW(root, PCWSTR(to_wide(subkey).as_ptr()), &raw mut hkey) };
    if result != ERROR_SUCCESS {
        match value {
            RegistryValue::Default(_) => anyhow::bail!("レジストリキー作成失敗: {subkey}"),
            RegistryValue::OpenWith { extension, .. } => {
                anyhow::bail!("OpenWithProgids キー作成失敗: {extension}")
            }
        }
    }

    let wide;
    let (name, kind, data) = match value {
        RegistryValue::Default(text) => {
            wide = to_wide(text);
            // SAFETY: 初期化済みのu16全体をバイト単位で借り、書き込みが終わるまでwideを保持する。
            let bytes = unsafe {
                std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), size_of_val(wide.as_slice()))
            };
            (PCWSTR::null(), REG_SZ, Some(bytes))
        }
        RegistryValue::OpenWith { progid, .. } => {
            wide = to_wide(progid);
            (PCWSTR(wide.as_ptr()), REG_NONE, None)
        }
    };
    let result = unsafe { RegSetValueExW(hkey, name, None, kind, data) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if result != ERROR_SUCCESS {
        match value {
            RegistryValue::Default(_) => anyhow::bail!("レジストリ値設定失敗: {subkey}"),
            RegistryValue::OpenWith { extension, progid } => {
                anyhow::bail!("OpenWithProgids 値設定失敗: {extension} -> {progid}")
            }
        }
    }
    Ok(())
}

fn remove_open_with_progid(extension: &str, progid: &str) {
    let subkey = format!(r"Software\Classes\{extension}\OpenWithProgids");

    let mut hkey = HKEY::default();
    let result = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            windows::core::PCWSTR(to_wide(&subkey).as_ptr()),
            None,
            KEY_SET_VALUE,
            std::ptr::from_mut(&mut hkey),
        )
    };
    if result != ERROR_SUCCESS {
        return;
    }

    let _ = unsafe { RegDeleteValueW(hkey, windows::core::PCWSTR(to_wide(progid).as_ptr())) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
}

use crate::bookmark::{BOOKMARK_EXTENSIONS, OLD_BOOKMARK_EXTENSION};
use crate::image::StandardDecoder;

const IMAGE_PROGID: &str = "gv.ImageFile";
const ARCHIVE_PROGID: &str = "gv.ArchiveFile";
const BOOKMARK_PROGID: &str = "gv.Bookmark";

pub fn register() -> Result<()> {
    let _ = cleanup_old_progids();

    let exe = exe_path()?;
    let command = format!("\"{exe}\" \"%1\"");
    let register_command = |progid: &str, label: &str| {
        let key = format!(r"Software\Classes\{progid}");
        set_key_value(HKEY_CURRENT_USER, &key, label)?;
        set_key_value(
            HKEY_CURRENT_USER,
            &format!(r"{key}\shell\open\command"),
            &command,
        )
    };
    let register_icon = |progid: &str, icon: u32| {
        set_key_value(
            HKEY_CURRENT_USER,
            &format!(r"Software\Classes\{progid}\DefaultIcon"),
            &format!("\"{exe}\",{icon}"),
        )
    };

    register_command(IMAGE_PROGID, "ぐらびゅ 画像ファイル")?;
    register_command(ARCHIVE_PROGID, "ぐらびゅ アーカイブファイル")?;
    register_icon(IMAGE_PROGID, 1)?;
    register_icon(ARCHIVE_PROGID, 2)?;
    register_command(BOOKMARK_PROGID, "ぐらびゅ ブックマーク")?;
    register_icon(BOOKMARK_PROGID, 2)?;

    for ext in crate::archive::generic_extensions() {
        remove_open_with_progid(ext, ARCHIVE_PROGID);
    }

    for ext in StandardDecoder::extensions() {
        add_open_with_progid(ext, IMAGE_PROGID)?;
    }
    for ext in crate::archive::comic_extensions() {
        add_open_with_progid(ext, ARCHIVE_PROGID)?;
    }
    for ext in BOOKMARK_EXTENSIONS {
        add_open_with_progid(ext, BOOKMARK_PROGID)?;
    }
    Ok(())
}

fn cleanup_old_progids() -> Result<()> {
    remove_progids(
        "gv3.ImageFile",
        "gv3.ArchiveFile",
        "gv3.Bookmark",
        &[OLD_BOOKMARK_EXTENSION],
    )
}

pub fn unregister() -> Result<()> {
    let _ = cleanup_old_progids();
    remove_progids(
        IMAGE_PROGID,
        ARCHIVE_PROGID,
        BOOKMARK_PROGID,
        BOOKMARK_EXTENSIONS,
    )
}

fn remove_progids(
    image: &str,
    archive: &str,
    bookmark: &str,
    bookmark_extensions: &[&str],
) -> Result<()> {
    for progid in [image, archive, bookmark] {
        delete_key_tree(HKEY_CURRENT_USER, &format!(r"Software\Classes\{progid}"))?;
    }

    for ext in StandardDecoder::extensions() {
        remove_open_with_progid(ext, image);
    }
    for ext in crate::archive::comic_extensions() {
        remove_open_with_progid(ext, archive);
    }
    for ext in crate::archive::generic_extensions() {
        remove_open_with_progid(ext, archive);
    }
    for ext in bookmark_extensions {
        remove_open_with_progid(ext, bookmark);
    }
    Ok(())
}

pub fn notify_shell() {
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}
