use anyhow::Result;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::dialog::{ID_EDIT_BASE, client_size, create_control, show_dialog};

struct RestoreDpiContext(DPI_AWARENESS_CONTEXT);

impl Drop for RestoreDpiContext {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}

pub fn show_info_dialog(parent: HWND, title: &str, text: &str, font: HFONT) -> Result<()> {
    let _restore = RestoreDpiContext(unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED)
    });
    show_dialog(
        parent,
        title,
        (640, 480),
        |hwnd| {
            let (width, height) = client_size(hwnd)?;
            let edit = create_control(
                hwnd,
                "EDIT",
                &text.replace('\n', "\r\n"),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | WS_VSCROLL
                    | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
                WS_EX_CLIENTEDGE,
                ID_EDIT_BASE,
                (0, 0, width, height),
            )?;
            if !font.is_invalid() {
                unsafe {
                    SendMessageW(
                        edit,
                        WM_SETFONT,
                        Some(WPARAM(font.0 as usize)),
                        Some(LPARAM(1)),
                    );
                }
            }
            Ok(())
        },
        |_| true,
    )
}
