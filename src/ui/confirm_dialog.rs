use std::cell::Cell;
use std::rc::Rc;

use anyhow::Result;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC, HGDIOBJ, SelectObject};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::dialog::{CANCEL_ID, CONFIRM_ID, DialogContext, DialogFont, DialogMetrics, show_dialog};
use super::font::OwnedFont;
use crate::util::{shorten_middle, text_width};

const DIALOG_CLIENT_WIDTH_DIP: i32 = 384;
const MESSAGE_HEIGHT_DIP: i32 = 60;
const SS_NOPREFIX: u32 = 0x80;

pub fn message_line_with_name(parent: HWND, name: &str, suffix: &str) -> String {
    let metrics = DialogMetrics::for_window(parent);
    message_line_with_name_for_dpi(metrics.dpi, name, suffix)
}

pub fn message_line_with_name_for_dpi(dpi: u32, name: &str, suffix: &str) -> String {
    let metrics = DialogMetrics::for_dpi(dpi);
    let font = OwnedFont::standard(metrics.dpi);
    let name = unsafe {
        let dc = CreateCompatibleDC(None);
        let prev = SelectObject(dc, HGDIOBJ(font.hfont().0));
        let limit =
            metrics.scale(DIALOG_CLIENT_WIDTH_DIP) - metrics.margin() * 2 - text_width(dc, suffix);
        let name = shorten_middle(dc, name, &[], limit);
        SelectObject(dc, prev);
        let _ = DeleteDC(dc);
        name
    };
    format!("{name}{suffix}")
}

pub fn show_confirm_dialog(
    parent: HWND,
    title: &str,
    message: &str,
    confirm_label: &str,
) -> Result<bool> {
    show(parent, title, message, confirm_label, CONFIRM_ID)
}

/// 取り消せない操作の確認。Enterの押し間違いで失わないよう、「キャンセル」を既定のボタンにする。 (pyfltr: allow-comment)
pub fn show_discard_dialog(
    parent: HWND,
    title: &str,
    message: &str,
    confirm_label: &str,
) -> Result<bool> {
    show(parent, title, message, confirm_label, CANCEL_ID)
}

fn confirm_client_size(metrics: DialogMetrics) -> (i32, i32) {
    let width = metrics.scale(DIALOG_CLIENT_WIDTH_DIP);
    let height = metrics.margin() * 3 + metrics.scale(MESSAGE_HEIGHT_DIP) + metrics.button_height();
    (width, height)
}

fn show(
    parent: HWND,
    title: &str,
    message: &str,
    confirm_label: &str,
    default_id: i32,
) -> Result<bool> {
    let metrics = DialogMetrics::for_window(parent);
    let confirmed = Rc::new(Cell::new(false));
    show_dialog(
        parent,
        title,
        metrics,
        confirm_client_size(metrics),
        DialogFont::Standard,
        |ctx| create_content(ctx, message, confirm_label, default_id),
        {
            let confirmed = Rc::clone(&confirmed);
            move |_| {
                confirmed.set(true);
                true
            }
        },
    )?;
    Ok(confirmed.get())
}

fn create_content(
    ctx: &DialogContext,
    message: &str,
    confirm_label: &str,
    default_id: i32,
) -> Result<()> {
    let metrics = ctx.metrics();
    let margin = metrics.margin();
    let message_height = metrics.scale(MESSAGE_HEIGHT_DIP);
    let (width, _) = ctx.client_size()?;
    ctx.create_control(
        "STATIC",
        message,
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_NOPREFIX),
        WINDOW_EX_STYLE::default(),
        0,
        (margin, margin, width - margin * 2, message_height),
    )?;
    let y = margin * 2 + message_height;
    ctx.create_action_buttons(width, y, confirm_label, default_id)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::dialog::{
        assert_button_text, cancel_test_dialog, close_test_dialog, confirm_test_dialog,
        with_test_driver,
    };

    fn ask(driver: impl FnOnce(HWND) + 'static) -> bool {
        with_test_driver(driver, || {
            show_confirm_dialog(
                HWND::default(),
                "シェル統合",
                "ファイル関連付け・コンテキストメニュー・「送る」を登録しますか？",
                "登録する",
            )
        })
        .unwrap()
    }

    #[test]
    fn buttons_show_result_names_and_confirm_returns_true() {
        assert!(ask(|hwnd| {
            assert_button_text(hwnd, 1, "登録する");
            assert_button_text(hwnd, 2, "キャンセル");
            confirm_test_dialog(hwnd);
        }));
    }

    #[test]
    fn enter_cancels_discard_and_confirms_ordinary_question() {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        let press_enter = |_| unsafe {
            PostMessageW(Some(GetFocus()), WM_KEYDOWN, WPARAM(0x0D), LPARAM(0)).unwrap();
        };
        assert!(ask(press_enter));
        let discarded = with_test_driver(press_enter, || {
            show_discard_dialog(HWND::default(), "終了", "捨てますか？", "捨てて終了")
        });
        assert!(!discarded.unwrap());
    }

    #[test]
    fn returning_from_other_window_keeps_default_button() {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetActiveWindow};
        let other = crate::test_helpers::HiddenWindow::new();
        let other_hwnd = other.0;
        let discarded = with_test_driver(
            move |hwnd| unsafe {
                let cancel = GetDlgItem(Some(hwnd), CANCEL_ID).unwrap();
                assert_eq!(GetFocus(), cancel);
                SetActiveWindow(other_hwnd).unwrap();
                assert_ne!(GetFocus(), cancel);
                SetActiveWindow(hwnd).unwrap();
                assert_eq!(GetFocus(), cancel);
                PostMessageW(Some(cancel), WM_KEYDOWN, WPARAM(0x0D), LPARAM(0)).unwrap();
            },
            || show_discard_dialog(HWND::default(), "終了", "捨てますか？", "捨てて終了"),
        );
        assert!(!discarded.unwrap());
    }

    #[test]
    fn cancel_button_and_close_return_false() {
        assert!(!ask(cancel_test_dialog));
        assert!(!ask(close_test_dialog));
    }

    #[test]
    fn confirm_layout_and_long_name_fit_across_dpi_scales() {
        let long = format!("{}.png", "あ".repeat(40));
        for dpi in [96u32, 144, 192] {
            let m = DialogMetrics::for_dpi(dpi);
            let (w, h) = confirm_client_size(m);
            let msg_bottom = m.margin() + m.scale(MESSAGE_HEIGHT_DIP);
            let btn_y = m.margin() * 2 + m.scale(MESSAGE_HEIGHT_DIP);
            let (confirm, cancel) = m.button_rects(w, btn_y);
            assert!(msg_bottom < btn_y);
            assert!(confirm.1 + confirm.3 <= h - m.margin());
            assert!(cancel.0 + cancel.2 <= w - m.margin());

            let shortened = message_line_with_name_for_dpi(dpi, &long, " など2枚");
            assert!(shortened.contains('…') && shortened.ends_with(".png など2枚"));
            assert_eq!(
                message_line_with_name_for_dpi(dpi, &shortened, ""),
                shortened
            );
        }
    }
}
