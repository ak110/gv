use std::cell::Cell;
use std::rc::Rc;

use anyhow::Result;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::dialog::{CANCEL_LABEL, client_size, create_control, show_dialog};
use crate::util::{shorten_middle, text_width};

const DIALOG_WIDTH: i32 = 400;
const MARGIN: i32 = 12;
const MESSAGE_HEIGHT: i32 = 60;
const BUTTON_WIDTH: i32 = 104;
const BUTTON_HEIGHT: i32 = 28;
const BUTTON_GAP: i32 = 8;
const CONFIRM_ID: i32 = 1;
const CANCEL_ID: i32 = 2;
const SS_NOPREFIX: u32 = 0x80;

/// 本文の部品にはフォントを設定していないため、既定のフォントで測る。 (pyfltr: allow-comment)
pub fn message_line_with_name(name: &str, suffix: &str) -> String {
    let name = unsafe {
        let dc = CreateCompatibleDC(None);
        let frame = GetSystemMetrics(SM_CXSIZEFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER);
        let limit = DIALOG_WIDTH - (frame + MARGIN) * 2 - text_width(dc, suffix);
        let name = shorten_middle(dc, name, &[], limit);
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

fn show(
    parent: HWND,
    title: &str,
    message: &str,
    confirm_label: &str,
    default_id: i32,
) -> Result<bool> {
    let height = MARGIN * 3
        + MESSAGE_HEIGHT
        + BUTTON_HEIGHT
        + unsafe { GetSystemMetrics(SM_CYCAPTION) + GetSystemMetrics(SM_CYSIZEFRAME) * 2 };
    let confirmed = Rc::new(Cell::new(false));
    show_dialog(
        parent,
        title,
        (DIALOG_WIDTH, height),
        |hwnd| create_content(hwnd, message, confirm_label, default_id),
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

fn create_content(hwnd: HWND, message: &str, confirm_label: &str, default_id: i32) -> Result<()> {
    let button_style = |id| {
        let kind = if id == default_id {
            BS_DEFPUSHBUTTON
        } else {
            BS_PUSHBUTTON
        };
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(kind as u32)
    };
    let (width, _) = client_size(hwnd)?;
    create_control(
        hwnd,
        "STATIC",
        message,
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_NOPREFIX),
        WINDOW_EX_STYLE::default(),
        0,
        (MARGIN, MARGIN, width - MARGIN * 2, MESSAGE_HEIGHT),
    )?;
    let y = MARGIN * 2 + MESSAGE_HEIGHT;
    let x = (width - BUTTON_WIDTH * 2 - BUTTON_GAP) / 2;
    create_control(
        hwnd,
        "BUTTON",
        confirm_label,
        button_style(CONFIRM_ID),
        WINDOW_EX_STYLE::default(),
        CONFIRM_ID,
        (x, y, BUTTON_WIDTH, BUTTON_HEIGHT),
    )?;
    create_control(
        hwnd,
        "BUTTON",
        CANCEL_LABEL,
        button_style(CANCEL_ID),
        WINDOW_EX_STYLE::default(),
        CANCEL_ID,
        (
            x + BUTTON_WIDTH + BUTTON_GAP,
            y,
            BUTTON_WIDTH,
            BUTTON_HEIGHT,
        ),
    )?;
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
}
