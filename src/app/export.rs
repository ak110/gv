use super::{AppWindow, next_action};
use anyhow::{Context as _, Result};
use std::path::Path;

impl AppWindow {
    pub(super) fn export_image(&mut self, format: ExportFormat) {
        if self.document.current_image().is_none() {
            return;
        }
        let (default_stem, source_dir) = self.document.current_source().map_or_else(
            || ("image".to_string(), None),
            |s| (s.default_save_stem(), s.parent_dir().map(Path::to_path_buf)),
        );
        let initial_dir = self.file_operation_directory.initial(source_dir.as_deref());
        let default_name = format!("{default_stem}.{}", format.extension());

        let hwnd = self.hwnd;
        self.defer_modal(
            move || {
                crate::ui::file_dialog::save_file_dialog(
                    hwnd,
                    crate::ui::file_dialog::SaveFileDialogParams {
                        default_name: &default_name,
                        filter_name: format.filter_name(),
                        filter_ext: format.filter_spec(),
                        default_ext: format.extension(),
                        initial_dir: initial_dir.as_deref(),
                        ..Default::default()
                    },
                )
            },
            move |app, result| {
                let Some(save_path) =
                    app.take_success("保存ダイアログの表示", next_action::DIALOG_RETRY, result)
                else {
                    return;
                };
                let result = app.write_current_image(format, &save_path);
                if let Some(whole) =
                    app.take_success("画像の出力", next_action::IMAGE_EXPORT, result.map(Some))
                {
                    app.document.file_saved(&save_path);
                    app.file_operation_directory.remember_file(&save_path);
                    if whole {
                        app.document.mark_current_edit_saved();
                        app.process_document_events();
                    }
                }
            },
        );
    }

    /// 選択範囲があればその部分だけを出力し、画像の全体を出力したかを返す。 (pyfltr: allow-comment)
    pub(super) fn write_current_image(&self, format: ExportFormat, path: &Path) -> Result<bool> {
        let img = self
            .document
            .current_image()
            .context("出力する画像がありません")?;
        let target = crate::filter::transform::output_image(img, self.selection.current_rect());
        write_image_to_path(&target, format, path)?;
        Ok((target.width, target.height) == (img.width, img.height))
    }
}
#[derive(Copy, Clone)]
pub(super) enum ExportFormat {
    Png,
    Jpg,
    Bmp,
}

impl ExportFormat {
    pub(super) fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpg => "jpg",
            Self::Bmp => "bmp",
        }
    }

    fn filter_name(self) -> &'static str {
        match self {
            Self::Png => "PNG画像",
            Self::Jpg => "JPEG画像",
            Self::Bmp => "BMP画像",
        }
    }

    fn filter_spec(self) -> &'static str {
        match self {
            Self::Png => "*.png",
            Self::Jpg => "*.jpg",
            Self::Bmp => "*.bmp",
        }
    }

    fn image_format(self) -> image::ImageFormat {
        match self {
            Self::Png => image::ImageFormat::Png,
            Self::Jpg => image::ImageFormat::Jpeg,
            Self::Bmp => image::ImageFormat::Bmp,
        }
    }
}

pub(super) fn write_image_to_path(
    image: &crate::image::DecodedImage,
    format: ExportFormat,
    path: &Path,
) -> Result<()> {
    crate::shell::file_operations::save_atomic(path, |file| {
        match format {
            ExportFormat::Jpg => {
                let rgba = crate::filter::color::apply_alpha(image, None).data;
                let buffer = image::RgbaImage::from_raw(image.width, image.height, rgba)
                    .context("画像バッファの作成に失敗しました")?;
                image::DynamicImage::ImageRgba8(buffer).write_to(file, format.image_format())
            }
            ExportFormat::Png | ExportFormat::Bmp => {
                image.rgba_buffer()?.write_to(file, format.image_format())
            }
        }
        .context("画像の保存に失敗しました")
    })
}
