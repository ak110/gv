use super::form_dialog::show_form_dialog;
use crate::form_field::{FieldDef, NumberRule};
use anyhow::{Context as _, Result};
use windows::Win32::Foundation::HWND;
pub fn show_rotate_dialog(parent: HWND) -> Result<Option<f64>> {
    let fields = [FieldDef {
        label: "回転角度 (度)".into(),
        default: "0".into(),
        rule: NumberRule::Decimal {
            min: None,
            max: None,
        },
    }];
    show_form_dialog(parent, "角度指定回転", &fields, "回転")?
        .map(|values| {
            values[0]
                .parse::<f64>()
                .context("回転角度を取得できませんでした")
        })
        .transpose()
}
