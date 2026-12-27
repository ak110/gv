use std::cell::Cell;
use std::rc::Rc;

use anyhow::Result;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

use super::dialog::{
    CONFIRM_ID, DialogContext, DialogFont, DialogMetrics, ID_EDIT_BASE, select_edit, show_dialog,
};
use crate::form_field::FieldDef;
use crate::util::to_wide;

const ID_ERROR: i32 = 0x700;
const DIALOG_CLIENT_WIDTH_DIP: i32 = 344;
const ERROR_HEIGHT_DIP: i32 = 40;
const ERROR_GAP_DIP: i32 = 4;

fn form_client_size(metrics: DialogMetrics, field_count: usize) -> (i32, i32) {
    let width = metrics.scale(DIALOG_CLIENT_WIDTH_DIP);
    let height = metrics.margin() * 2
        + field_count as i32 * metrics.field_height()
        + metrics.scale(ERROR_HEIGHT_DIP)
        + metrics.scale(ERROR_GAP_DIP)
        + metrics.button_height();
    (width, height)
}

pub fn show_form_dialog(
    parent: HWND,
    title: &str,
    fields: &[FieldDef],
    confirm_label: &str,
) -> Result<Option<Vec<String>>> {
    if fields.is_empty() {
        return Ok(None);
    }
    let metrics = DialogMetrics::for_window(parent);
    let values = Rc::new(Cell::new(None));
    show_dialog(
        parent,
        title,
        metrics,
        form_client_size(metrics, fields.len()),
        DialogFont::Standard,
        |ctx| create_form(ctx, fields, confirm_label),
        {
            let values = Rc::clone(&values);
            let fields = fields.to_vec();
            move |hwnd| {
                let Some(input) = confirm_form(hwnd, &fields) else {
                    return false;
                };
                values.set(Some(input));
                true
            }
        },
    )?;
    Ok(values.take())
}

fn create_form(ctx: &DialogContext, fields: &[FieldDef], confirm_label: &str) -> Result<()> {
    let metrics = ctx.metrics();
    let margin = metrics.margin();
    let label_height = metrics.label_height();
    let edit_height = metrics.edit_height();
    let field_height = metrics.field_height();
    let error_height = metrics.scale(ERROR_HEIGHT_DIP);
    let error_gap = metrics.scale(ERROR_GAP_DIP);
    let (width, _) = ctx.client_size()?;
    let content_width = width - margin * 2;
    for (i, field) in fields.iter().enumerate() {
        let y = margin + i as i32 * field_height;
        let id = ID_EDIT_BASE + i as i32;
        ctx.create_control(
            "STATIC",
            &field.display_label(),
            WS_CHILD | WS_VISIBLE,
            WINDOW_EX_STYLE::default(),
            0,
            (margin, y, content_width, label_height),
        )?;
        ctx.create_control(
            "EDIT",
            &field.default,
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            if (ID_EDIT_BASE..ID_ERROR).contains(&id) {
                WS_EX_CLIENTEDGE
            } else {
                WINDOW_EX_STYLE::default()
            },
            id,
            (margin, y + label_height, content_width, edit_height),
        )?;
    }
    let y = margin + fields.len() as i32 * field_height;
    ctx.create_control(
        "STATIC",
        "",
        WS_CHILD | WS_VISIBLE,
        WINDOW_EX_STYLE::default(),
        ID_ERROR,
        (margin, y, content_width, error_height),
    )?;
    ctx.create_action_buttons(
        width,
        y + error_height + error_gap,
        confirm_label,
        CONFIRM_ID,
    )?;
    Ok(())
}

fn confirm_form(hwnd: HWND, fields: &[FieldDef]) -> Option<Vec<String>> {
    let values: Vec<String> = (0..fields.len())
        .map(|i| {
            let edit =
                unsafe { GetDlgItem(Some(hwnd), ID_EDIT_BASE + i as i32) }.unwrap_or_default();
            read_edit_text(edit)
        })
        .collect();
    if let Some(index) = fields
        .iter()
        .enumerate()
        .position(|(i, field)| !field.rule.accepts(&values[i]))
    {
        let message = to_wide("括弧内の範囲で入力し直してください。");
        unsafe {
            if let Ok(error) = GetDlgItem(Some(hwnd), ID_ERROR) {
                let _ = SetWindowTextW(error, PCWSTR(message.as_ptr()));
            }
            if let Ok(edit) = GetDlgItem(Some(hwnd), ID_EDIT_BASE + index as i32) {
                select_edit(edit);
            }
        }
        return None;
    }
    Some(values)
}

fn read_edit_text(edit: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(edit).max(0) as usize;
        let mut text = vec![0u16; len + 1];
        let copied = GetWindowTextW(edit, &mut text).max(0) as usize;
        String::from_utf16_lossy(&text[..copied]).trim().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_layout_fits_fields_error_and_buttons_across_dpi_scales() {
        for dpi in [96u32, 144, 192] {
            let m = DialogMetrics::for_dpi(dpi);
            for field_count in [1usize, 2, 3] {
                let (w, h) = form_client_size(m, field_count);
                let margin = m.margin();
                let fields_bottom = margin + field_count as i32 * m.field_height();
                let error_bottom = fields_bottom + m.scale(ERROR_HEIGHT_DIP);
                let btn_y = error_bottom + m.scale(ERROR_GAP_DIP);
                let (confirm, cancel) = m.button_rects(w, btn_y);
                assert!(confirm.0 >= margin);
                assert!(confirm.0 + confirm.2 < cancel.0);
                assert!(cancel.0 + cancel.2 <= w - margin);
                assert!(confirm.1 + confirm.3 <= h - margin);
            }
        }
    }
}
