use super::{AppWindow, next_action};
use crate::ui::info_dialog;

impl AppWindow {
    pub(super) fn format_with_commas(n: u64) -> String {
        let s = n.to_string();
        let mut result = String::with_capacity(s.len() + s.len() / 3);
        for (i, c) in s.chars().enumerate() {
            if i > 0 && (s.len() - i).is_multiple_of(3) {
                result.push(',');
            }
            result.push(c);
        }
        result
    }

    pub(super) fn show_image_info(&mut self) {
        let Some(text) = self.build_image_info() else {
            return;
        };
        let font = self.monospace_font.hfont();
        let hwnd = self.hwnd;
        self.defer_modal(
            move || info_dialog::show_info_dialog(hwnd, "画像情報", &text, font),
            |app, result| {
                app.take_success(
                    "画像情報ダイアログの表示",
                    next_action::DIALOG_RETRY,
                    result.map(Some),
                );
            },
        );
    }

    fn build_image_info(&mut self) -> Option<String> {
        let source = self.document.current_source()?;
        let file_info = self.document.file_list().current()?;

        let mut info_lines = Vec::new();
        info_lines.push(format!("パス: {}", source.display_path()));
        info_lines.push(format!(
            "ファイルサイズ: {} KiB",
            Self::format_with_commas(file_info.file_size / 1024)
        ));

        if let Some(img) = self.document.current_image() {
            info_lines.push(format!("画像サイズ: {} x {}", img.width, img.height));
        }

        match self.document.current_metadata() {
            Ok(metadata) => {
                info_lines.push(format!("フォーマット: {}", metadata.format));
                for comment in &metadata.comments {
                    info_lines.push(comment.clone());
                }
                if !metadata.exif.is_empty() {
                    info_lines.push(String::new());
                    info_lines.push("--- EXIF ---".to_string());
                    for (key, value) in &metadata.exif {
                        info_lines.push(format!("{key}: {value}"));
                    }
                }
            }
            Err(e) => {
                let summary = "メタデータの取得に失敗しました";
                let next_action = next_action::METADATA;
                info_lines.push(summary.to_string());
                self.show_error_title(summary, next_action, Some(&format!("{e:#}")));
            }
        }
        Some(info_lines.join("\n"))
    }

    pub(super) fn show_help(&mut self) {
        let text = crate::help::build_help(&self.key_config);

        let font = self.monospace_font.hfont();
        let hwnd = self.hwnd;
        self.defer_modal(
            move || info_dialog::show_info_dialog(hwnd, "ぐらびゅ ヘルプ", &text, font),
            |app, result| {
                app.take_success("ヘルプの表示", next_action::HELP, result.map(Some));
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::TestApp;
    use crate::test_helpers::{
        ExifEntry, ExifIfd, ExifValue, TempDir, create_1x1_png_with_text, encode_with_exif,
        exif_with_entries,
    };

    #[test]
    fn image_info_includes_png_comments_before_and_after_image_data() {
        let dir = TempDir::new("image_info_comments");
        let path = dir.join("comments.png");
        std::fs::write(&path, create_1x1_png_with_text()).unwrap();
        let app = TestApp::new();
        app.open_image_file(&path);
        let text = app.with_app(AppWindow::build_image_info).unwrap();
        app.destroy();
        for comment in [
            "Author: TestAuthor",
            "Title: Landscape",
            "Description: 山",
            "Source: Camera",
            "Comment: Sunrise",
            "Location: 東京",
        ] {
            assert!(text.lines().any(|line| line == comment), "{text}");
        }
    }

    #[test]
    fn image_info_separates_only_exif() {
        let dir = TempDir::new("image_info");
        let path = dir.join("photo.png");
        let png = encode_with_exif(
            &image::RgbaImage::new(2, 3),
            image::ImageFormat::Png,
            Some(exif_with_entries(&[ExifEntry::new(
                ExifIfd::Primary,
                0x0110,
                ExifValue::Ascii("TestCam"),
            )])),
        );
        std::fs::write(&path, png).unwrap();
        let app = TestApp::new();
        app.open_image_file(&path);
        let text = app.with_app(AppWindow::build_image_info).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert!(lines[..4].iter().all(|line| !line.is_empty()));
        assert_eq!(&lines[4..6], &["", "--- EXIF ---"]);
        assert_eq!(&lines[6..], &["カメラ: TestCam"]);
        app.destroy();
    }
}
