use std::path::{Path, PathBuf};

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn strip_extended_length_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

pub fn format_error_text(summary: &str, next_action: &str, detail: Option<&str>) -> String {
    match detail {
        Some(detail) => format!("{summary}。{next_action}。詳細: {detail}"),
        None => format!("{summary}。{next_action}。"),
    }
}

pub fn show_error_box(
    hwnd: windows::Win32::Foundation::HWND,
    title: &str,
    summary: &str,
    next_action: &str,
    detail: Option<&str>,
) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK};

    let message = format_error_box_text(summary, next_action, detail);
    // SAFETY: 呼出側は自身が所有する有効なウィンドウハンドルか`HWND::default()`を渡す（本関数の契約）。
    unsafe {
        show_message_box(hwnd, title, &message, MB_OK | MB_ICONERROR);
    }
}

pub fn format_error_box_text(summary: &str, next_action: &str, detail: Option<&str>) -> String {
    match detail {
        Some(detail) => format!("{summary}。\n{next_action}。\n\n詳細:\n{detail}"),
        None => format!("{summary}。\n{next_action}。"),
    }
}

/// # Safety
/// hwnd は有効なウィンドウハンドル、または `HWND::default()`（NULLに相当）であること。
pub unsafe fn show_message_box(
    hwnd: windows::Win32::Foundation::HWND,
    title: &str,
    message: &str,
    flags: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE,
) -> windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_RESULT {
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
            Some(hwnd),
            &windows::core::HSTRING::from(message),
            &windows::core::HSTRING::from(title),
            flags,
        )
    }
}

pub(crate) struct MtaGuard(std::marker::PhantomData<std::rc::Rc<()>>);

impl MtaGuard {
    pub(crate) fn init() -> windows::core::Result<Self> {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self(std::marker::PhantomData))
    }
}

impl Drop for MtaGuard {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_text_puts_next_action_before_detail() {
        assert_eq!(
            format_error_text(
                "ファイルの移動に失敗しました",
                "移動先を確認してください",
                Some("拒否")
            ),
            "ファイルの移動に失敗しました。移動先を確認してください。詳細: 拒否"
        );
        assert_eq!(
            format_error_text("描画を復旧できませんでした", "再描画してください", None),
            "描画を復旧できませんでした。再描画してください。"
        );
    }

    #[test]
    fn empty_string() {
        let result = to_wide("");
        assert_eq!(result, vec![0]);
    }

    #[test]
    fn ascii_string() {
        assert_eq!(
            to_wide("hello"),
            [0x0068, 0x0065, 0x006C, 0x006C, 0x006F, 0]
        );
    }

    #[test]
    fn japanese_string() {
        assert_eq!(to_wide("画😀"), [0x753B, 0xD83D, 0xDE00, 0]);
    }

    #[test]
    fn strip_prefix_local_path() {
        let path = Path::new(r"\\?\C:\Users\test\image.png");
        assert_eq!(
            strip_extended_length_prefix(path),
            PathBuf::from(r"C:\Users\test\image.png")
        );
    }

    #[test]
    fn strip_prefix_unc_path() {
        let path = Path::new(r"\\?\UNC\server\share\image.png");
        assert_eq!(
            strip_extended_length_prefix(path),
            PathBuf::from(r"\\server\share\image.png")
        );
    }

    #[test]
    fn strip_prefix_no_prefix() {
        let path = Path::new(r"C:\Users\test\image.png");
        assert_eq!(
            strip_extended_length_prefix(path),
            PathBuf::from(r"C:\Users\test\image.png")
        );
    }

    #[test]
    fn strip_prefix_plain_unc() {
        let path = Path::new(r"\\server\share\image.png");
        assert_eq!(
            strip_extended_length_prefix(path),
            PathBuf::from(r"\\server\share\image.png")
        );
    }
}
