use std::path::Path;

use anyhow::{Context as _, Result};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
use windows::Win32::UI::Shell::{
    FOLDERID_SendTo, IShellLinkW, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath, ShellLink,
};
use windows::core::Interface;

use crate::util::to_wide;

const LNK_NAME: &str = "ぐらびゅ.lnk";
const OLD_LNK_NAME: &str = "ぐらびゅ3.lnk";

pub fn register() -> Result<()> {
    register_in(&get_sendto_path()?)
}

pub(super) fn register_in(sendto_dir: &Path) -> Result<()> {
    let old_lnk = sendto_dir.join(OLD_LNK_NAME);
    if old_lnk.exists() {
        let _ = std::fs::remove_file(&old_lnk);
    }
    let lnk_path = sendto_dir.join(LNK_NAME);
    let exe = crate::paths::exe_path()?;

    unsafe {
        let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .context("IShellLink作成失敗")?;

        let wide_exe = to_wide(&exe.to_string_lossy());
        shell_link.SetPath(windows::core::PCWSTR(wide_exe.as_ptr()))?;

        let wide_desc = to_wide("ぐらびゅで開く");
        shell_link.SetDescription(windows::core::PCWSTR(wide_desc.as_ptr()))?;

        let persist_file: IPersistFile = shell_link.cast()?;
        let wide_lnk = to_wide(&lnk_path.to_string_lossy());
        persist_file.Save(windows::core::PCWSTR(wide_lnk.as_ptr()), true)?;
    }

    Ok(())
}

pub fn unregister() -> Result<()> {
    unregister_in(&get_sendto_path()?)
}

pub(super) fn unregister_in(sendto_dir: &Path) -> Result<()> {
    let old_lnk = sendto_dir.join(OLD_LNK_NAME);
    if old_lnk.exists() {
        let _ = std::fs::remove_file(&old_lnk);
    }
    let lnk_path = sendto_dir.join(LNK_NAME);
    if lnk_path.exists() {
        std::fs::remove_file(&lnk_path)
            .with_context(|| format!("ショートカット削除失敗: {}", lnk_path.display()))?;
    }
    Ok(())
}

fn get_sendto_path() -> Result<std::path::PathBuf> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(&FOLDERID_SendTo, KNOWN_FOLDER_FLAG::default(), None)
            .context("SendToフォルダ取得失敗")?;
        let path = pwstr.to_string().context("SendToパス変換失敗")?;
        windows::Win32::System::Com::CoTaskMemFree(Some(
            pwstr.0.cast_const().cast::<core::ffi::c_void>(),
        ));
        Ok(std::path::PathBuf::from(path))
    }
}
