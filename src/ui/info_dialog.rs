use anyhow::Result;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::dialog::{DialogFont, DialogMetrics, ID_EDIT_BASE, show_dialog};

const INFO_CLIENT_WIDTH_DIP: i32 = 640;
const INFO_CLIENT_HEIGHT_DIP: i32 = 480;

pub fn show_info_dialog(parent: HWND, title: &str, text: &str) -> Result<()> {
    let metrics = DialogMetrics::for_window(parent);
    let client_size = (
        metrics.scale(INFO_CLIENT_WIDTH_DIP),
        metrics.scale(INFO_CLIENT_HEIGHT_DIP),
    );
    show_dialog(
        parent,
        title,
        metrics,
        client_size,
        DialogFont::Monospace,
        |ctx| {
            let (width, height) = ctx.client_size()?;
            ctx.create_control(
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
            Ok(())
        },
        |_| true,
    )
}
