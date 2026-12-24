use std::path::{Path, PathBuf};

use unicode_segmentation::UnicodeSegmentation;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{GetTextExtentExPointW, HDC};
use windows::core::PCWSTR;

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 文字列の先頭から、UTF-16の各単位の境界までの幅 (pyfltr: allow-comment)
fn text_offsets(dc: HDC, text: &str) -> Vec<i32> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut offsets = vec![0; wide.len() + 1];
    let mut size = SIZE::default();
    // SAFETY: wideとoffsets[1..]の要素数は渡す文字数と等しく、無効なdcではAPIが失敗を返すだけである。
    unsafe {
        let _ = GetTextExtentExPointW(
            dc,
            PCWSTR(wide.as_ptr()),
            wide.len() as i32,
            0,
            None,
            Some(offsets[1..].as_mut_ptr()),
            &raw mut size,
        );
    }
    offsets
}

pub fn text_width(dc: HDC, text: &str) -> i32 {
    let offsets = text_offsets(dc, text);
    offsets[offsets.len() - 1]
}

/// `limit`の幅に収まらない名前の中間を「…」にし、先頭と末尾を残す。 (pyfltr: allow-comment)
pub fn shorten_middle(dc: HDC, name: &str, limit: i32) -> String {
    shorten_by_offsets(name, limit, &text_offsets(dc, name), text_width(dc, "…"))
}

/// 末尾に幅の半分を割り当てるのは、全角の先頭に幅を取られて末尾の番号が欠けるのを防ぐため。 (pyfltr: allow-comment)
fn shorten_by_offsets(name: &str, limit: i32, offsets: &[i32], ellipsis: i32) -> String {
    let full = offsets[offsets.len() - 1];
    if full <= limit {
        return name.to_string();
    }
    // 濁点などの結合文字を、前の文字から切り離さない (pyfltr: allow-comment)
    let mut units = 0;
    let bounds: Vec<(usize, i32)> = name
        .grapheme_indices(true)
        .map(|(at, grapheme)| {
            let offset = offsets[units];
            units += grapheme.encode_utf16().count();
            (at, offset)
        })
        .collect();
    let tail = bounds.partition_point(|&(_, offset)| ellipsis + full - offset > limit / 2);
    let (tail_at, tail_offset) = bounds.get(tail).copied().unwrap_or((name.len(), full));
    let head_at = bounds[..tail]
        .iter()
        .rev()
        .find(|&&(_, offset)| offset + ellipsis + full - tail_offset <= limit)
        .map_or(0, |&(at, _)| at);
    format!("{}…{}", &name[..head_at], &name[tail_at..])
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
    fn shorten_middle_keeps_head_and_tail_without_splitting_characters() {
        let offsets = |text: &str| {
            let mut offsets = vec![0];
            for grapheme in text.graphemes(true) {
                let width = if grapheme.is_ascii() { 1 } else { 2 };
                let end = offsets[offsets.len() - 1] + width;
                offsets.extend(grapheme.encode_utf16().map(|_| end));
            }
            offsets
        };
        let long = "20260812 北海道旅行 富良野 IMG_0013.png";
        for (name, limit, expected) in [
            ("短い.png", 8, "短い.png"),
            (long, 40, long),
            (long, 22, "20260812 北…G_0013.png"),
            (
                "スクリーンショット 2026-08-12 123456.png",
                22,
                "スクリーン…123456.png",
            ),
            (
                "か\u{3099}か\u{3099}か\u{3099}か\u{3099}",
                7,
                "か\u{3099}か\u{3099}…か\u{3099}",
            ),
            ("👨‍👩‍👧👨‍👩‍👧👨‍👩‍👧👨‍👩‍👧", 6, "👨‍👩‍👧…👨‍👩‍👧"),
        ] {
            assert_eq!(shorten_by_offsets(name, limit, &offsets(name), 1), expected);
        }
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
