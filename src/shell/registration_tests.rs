use windows::Win32::System::Registry::*;
use windows::core::{HSTRING, Interface as _, PCWSTR};

use super::{association, context_menu, sendto};
use crate::test_helpers::{TempDir, in_child_process};

/// 登録と解除の間だけ、このプロセスの`HKEY_CURRENT_USER`を空の一時キーに向ける (pyfltr: allow-comment)
struct IsolatedCurrentUser {
    path: HSTRING,
    key: HKEY,
}

impl IsolatedCurrentUser {
    fn new() -> Self {
        let path = HSTRING::from(format!(r"Software\gv_test_shell_{}", std::process::id()));
        let mut key = HKEY::default();
        unsafe {
            RegCreateKeyW(HKEY_CURRENT_USER, &path, &raw mut key)
                .ok()
                .unwrap();
            RegOverridePredefKey(HKEY_CURRENT_USER, Some(key))
                .ok()
                .unwrap();
        }
        Self { path, key }
    }
}

impl Drop for IsolatedCurrentUser {
    fn drop(&mut self) {
        unsafe {
            let _ = RegOverridePredefKey(HKEY_CURRENT_USER, None);
            let _ = RegCloseKey(self.key);
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &self.path);
        }
    }
}

fn class_value(subkey: &str, name: &str) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut size = size_of_val(&buffer) as u32;
    // SAFETY: bufferはsizeバイトの書き込み先であり、同期呼び出しの間生存する。
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(format!(r"Software\Classes\{subkey}")),
            &HSTRING::from(name),
            RRF_RT_ANY,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&raw mut size),
        )
    }
    .ok()
    .ok()?;
    let text = String::from_utf16_lossy(&buffer[..size as usize / 2]);
    Some(text.trim_end_matches('\0').to_string())
}

#[test]
fn explorer_entries_open_the_file_with_this_executable_until_unregistered() {
    let exe = crate::paths::exe_path().unwrap();
    if !in_child_process(
        "shell::registration_tests::explorer_entries_open_the_file_with_this_executable_until_unregistered",
        &exe,
    ) {
        return;
    }
    let _current_user = IsolatedCurrentUser::new();
    let commands = [
        r"gv.ImageFile\shell\open\command",
        r"gv.ArchiveFile\shell\open\command",
        r"gv.Bookmark\shell\open\command",
        r"*\shell\gv\command",
        r"Directory\shell\gv\command",
    ];
    let associations = [
        (r".png\OpenWithProgids", "gv.ImageFile"),
        (r".cbz\OpenWithProgids", "gv.ArchiveFile"),
        (r".gvbm\OpenWithProgids", "gv.Bookmark"),
        (r".gv3bm\OpenWithProgids", "gv.Bookmark"),
        (r".gvb\OpenWithProgids", "gv.Bookmark"),
    ];
    association::set_key_value(
        HKEY_CURRENT_USER,
        r"Software\Classes\.png\OpenWithProgids\other",
        "ほかのアプリ",
    )
    .unwrap();
    let old_entries = [
        "gv3.ImageFile",
        "gv3.ArchiveFile",
        "gv3.Bookmark",
        r"*\shell\gv3",
        r"Directory\shell\gv3",
    ];
    for old in old_entries {
        association::set_key_value(
            HKEY_CURRENT_USER,
            &format!(r"Software\Classes\{old}"),
            "旧名",
        )
        .unwrap();
    }

    association::register().unwrap();
    context_menu::register().unwrap();
    let expected = format!("\"{}\" \"%1\"", exe.display());
    for command in commands {
        assert_eq!(
            class_value(command, "").as_deref(),
            Some(expected.as_str()),
            "{command}"
        );
    }
    for old in old_entries {
        assert_eq!(class_value(old, ""), None, "{old}");
    }
    for (extension, progid) in associations {
        assert!(class_value(extension, progid).is_some(), "{extension}");
    }

    association::unregister().unwrap();
    context_menu::unregister().unwrap();
    for command in commands {
        assert_eq!(class_value(command, ""), None, "{command}");
    }
    for (extension, progid) in associations {
        assert_eq!(class_value(extension, progid), None, "{extension}");
    }
    assert_eq!(
        class_value(r".png\OpenWithProgids\other", "").as_deref(),
        Some("ほかのアプリ")
    );
}

#[test]
fn send_to_shortcut_points_to_this_executable_until_unregistered() {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    let _com = crate::test_helpers::StaComGuard::init().unwrap();
    let dir = TempDir::new("send_to");
    sendto::register_in(&dir).unwrap();
    let shortcut = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap();
    assert_eq!(shortcut.file_name(), "ぐらびゅ.lnk");
    let mut target = [0u16; 1024];
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
        let file: IPersistFile = link.cast().unwrap();
        let path = HSTRING::from(shortcut.path().as_os_str());
        file.Load(PCWSTR(path.as_ptr()), STGM_READ).unwrap();
        link.GetPath(&mut target, std::ptr::null_mut(), 0).unwrap();
    }
    let target = String::from_utf16_lossy(&target);
    assert_eq!(
        target.trim_end_matches('\0'),
        crate::paths::exe_path().unwrap().to_str().unwrap()
    );

    sendto::unregister_in(&dir).unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}
