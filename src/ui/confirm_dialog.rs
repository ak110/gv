use std::cell::Cell;
use std::rc::Rc;

use anyhow::Result;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::dialog::{client_size, create_control, show_dialog};

const MARGIN: i32 = 12;
const MESSAGE_HEIGHT: i32 = 60;
const BUTTON_WIDTH: i32 = 104;
const BUTTON_HEIGHT: i32 = 28;
const BUTTON_GAP: i32 = 8;

pub fn show_confirm_dialog(
    parent: HWND,
    title: &str,
    message: &str,
    confirm_label: &str,
    cancel_label: &str,
) -> Result<bool> {
    let height = MARGIN * 3
        + MESSAGE_HEIGHT
        + BUTTON_HEIGHT
        + unsafe { GetSystemMetrics(SM_CYCAPTION) + GetSystemMetrics(SM_CYSIZEFRAME) * 2 };
    let confirmed = Rc::new(Cell::new(false));
    show_dialog(
        parent,
        title,
        (400, height),
        |hwnd| create_content(hwnd, message, confirm_label, cancel_label),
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
    hwnd: HWND,
    message: &str,
    confirm_label: &str,
    cancel_label: &str,
) -> Result<()> {
    let (width, _) = client_size(hwnd)?;
    create_control(
        hwnd,
        "STATIC",
        message,
        WS_CHILD | WS_VISIBLE,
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
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
        WINDOW_EX_STYLE::default(),
        1,
        (x, y, BUTTON_WIDTH, BUTTON_HEIGHT),
    )?;
    create_control(
        hwnd,
        "BUTTON",
        cancel_label,
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        WINDOW_EX_STYLE::default(),
        2,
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

    fn show(driver: impl FnOnce(HWND) + 'static) -> bool {
        with_test_driver(driver, || {
            show_confirm_dialog(
                HWND::default(),
                "シェル統合",
                "ファイル関連付け・コンテキストメニュー・「送る」を登録しますか？",
                "登録する",
                "登録しない",
            )
        })
        .unwrap()
    }

    #[test]
    fn buttons_show_result_names_and_confirm_returns_true() {
        assert!(show(|hwnd| {
            assert_button_text(hwnd, 1, "登録する");
            assert_button_text(hwnd, 2, "登録しない");
            confirm_test_dialog(hwnd);
        }));
    }

    #[test]
    fn cancel_button_and_close_return_false() {
        assert!(!show(cancel_test_dialog));
        assert!(!show(close_test_dialog));
    }
}
