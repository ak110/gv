#[cfg(test)]
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

use super::discard::{self, confirm_discard};
use super::{AppWindow, next_action};
use crate::image::DecodedImage;
use crate::ui::menu;

#[derive(Default)]
pub(super) struct FileOperationDirectory {
    path: Option<PathBuf>,
}

impl FileOperationDirectory {
    pub(super) fn initial(&self, fallback: Option<&Path>) -> Option<PathBuf> {
        self.path
            .clone()
            .or_else(|| fallback.map(Path::to_path_buf))
    }

    pub(super) fn remember_folder(&mut self, folder: &Path) {
        self.path = Some(folder.to_path_buf());
    }

    pub(super) fn remember_file(&mut self, file: &Path) {
        if let Some(parent) = file.parent() {
            self.remember_folder(parent);
        }
    }

    pub(super) fn reset(&mut self) {
        self.path = None;
    }
}

pub(super) struct PastedImageFiles {
    dir: PathBuf,
    files: Vec<PathBuf>,
    #[cfg(test)]
    fail_next_write: bool,
}

impl PastedImageFiles {
    pub(super) fn is_cleanup_target(&self, path: &Path) -> std::io::Result<bool> {
        crate::temp_cleanup::is_cleanup_target(&self.dir, path)
    }

    pub(super) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            files: Vec::new(),
            #[cfg(test)]
            fail_next_write: false,
        }
    }

    pub(super) fn save(&mut self, image: &DecodedImage) -> Result<PathBuf> {
        let png = crate::image::encode_png(image).context("PNGへの変換に失敗しました")?;

        let (path, mut file) = crate::temp_cleanup::create_paste_file(&self.dir)
            .context("一時ファイルを作成できませんでした")?;
        #[cfg(test)]
        let mut png = png;
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_write) {
            let _ = file.write_all(&png[..png.len() / 2]);
            png.clear();
            png.extend_from_slice(b"unused");
            drop(file);
            file = OpenOptions::new().read(true).open(&path)?;
        }
        if let Err(e) = file.write_all(&png).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(anyhow::Error::from(e).context(format!(
                "一時ファイルへの書き込みに失敗しました: {}",
                path.display()
            )));
        }
        self.files.push(path.clone());
        Ok(path)
    }

    pub(super) fn remove_all(&mut self) {
        for path in self.files.drain(..) {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn file_identity(path: &Path) -> std::io::Result<(u32, u32, u32)> {
    use std::os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _};
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle},
    };
    let file = std::fs::OpenOptions::new().access_mode(0).open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: fileは呼び出し中も開いており、infoは結果を書き込める構造体である。 (pyfltr: allow-comment)
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &raw mut info) }?;
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

fn run_marked_operation(
    paths: &[&Path],
    operation: impl FnOnce() -> Result<bool>,
) -> (Vec<PathBuf>, Result<Option<()>>) {
    let existing: Vec<_> = paths
        .iter()
        .copied()
        .filter(|path| path.is_file())
        .map(|path| (path, file_identity(path).ok()))
        .collect();
    let result = operation().map(|done| done.then_some(()));
    let removed = existing
        .into_iter()
        .filter_map(|(path, before)| {
            let changed = match file_identity(path) {
                Ok(after) => before.is_some_and(|id| id != after),
                Err(error) => error.kind() == std::io::ErrorKind::NotFound,
            };
            changed.then(|| path.to_path_buf())
        })
        .collect();
    (removed, result)
}

impl AppWindow {
    fn remove_completed(&mut self, removed: &[PathBuf], destination: Option<&Path>) {
        if removed.is_empty() {
            return;
        }
        let indices: Vec<_> = self
            .document
            .file_list()
            .files()
            .iter()
            .enumerate()
            .filter_map(|(index, file)| {
                let path = file.source.file_path()?;
                removed.iter().any(|item| item == path).then_some(index)
            })
            .collect();
        if !indices.is_empty() {
            self.change_image(|document| {
                if let Some(folder) = destination {
                    let destinations = removed
                        .iter()
                        .filter_map(|path| path.file_name())
                        .map(|name| folder.join(name));
                    document.remove_moved_from_list(&indices, destinations);
                } else {
                    document.remove_indices_from_list(&indices);
                }
            });
        }
    }

    fn restore_file_operation_focus(&self) {
        let hwnd = self.hwnd;
        self.defer_ui(move || unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
        });
    }

    pub(crate) fn action_delete_file(&mut self) {
        if !self
            .document
            .current_source()
            .is_some_and(crate::file_info::FileSource::can_delete)
        {
            return;
        }
        let Some(path) = self.document.current_path().map(Path::to_path_buf) else {
            return;
        };
        let hwnd = self.hwnd;
        let prompt = self.discard_current_prompt(discard::DELETE);
        self.defer_modal(
            move || {
                if !confirm_discard(hwnd, prompt.as_ref()) {
                    return Ok(None);
                }
                crate::shell::file_operations::delete_to_recycle_bin(hwnd, &[&path])
                    .map(|done| done.then_some(()))
            },
            |app, result| {
                app.restore_file_operation_focus();
                if app
                    .take_success(
                        "ファイルの削除",
                        &next_action::file_delete(menu::FILE_DELETE_LABEL),
                        result,
                    )
                    .is_some()
                {
                    app.change_image(crate::document::Document::remove_current_from_list);
                }
            },
        );
    }

    pub(crate) fn action_move_file(&mut self) {
        let Some(source) = self.document.current_source().cloned() else {
            return;
        };
        if !source.can_move() {
            return;
        }
        let Some(path) = source.file_path().map(Path::to_path_buf) else {
            return;
        };
        let initial_dir = self.file_operation_directory.initial(source.parent_dir());
        let default_name = source.default_save_name();
        let hwnd = self.hwnd;
        let prompt = self.discard_current_prompt(discard::MOVE);
        self.defer_modal(
            move || {
                crate::ui::file_dialog::save_file_dialog(
                    hwnd,
                    crate::ui::file_dialog::SaveFileDialogParams {
                        default_name: &default_name,
                        filter_name: "すべてのファイル",
                        filter_ext: "*.*",
                        initial_dir: initial_dir.as_deref(),
                        title: Some("ファイルを移動"),
                        ok_button_label: Some("移動"),
                        ..Default::default()
                    },
                )
                .map(|dest| {
                    dest.filter(|_| confirm_discard(hwnd, prompt.as_ref()))
                        .map(|dest| {
                            let result =
                                crate::shell::file_operations::move_single_file(hwnd, &path, &dest)
                                    .map(|done| done.then_some(()));
                            (dest, result)
                        })
                })
            },
            |app, result| {
                if let Some((dest, result)) =
                    app.take_success("保存ダイアログの表示", next_action::DIALOG_RETRY, result)
                {
                    app.restore_file_operation_focus();
                    if app
                        .take_success("ファイルの移動", next_action::FILE_MOVE, result)
                        .is_some()
                    {
                        app.file_operation_directory.remember_file(&dest);
                        app.change_image(|document| {
                            if let Some(index) = document.file_list().current_index() {
                                document.remove_moved_from_list(&[index], [dest]);
                            }
                        });
                    }
                }
            },
        );
    }

    pub(crate) fn action_copy_file(&mut self) {
        let Some(source) = self.document.current_source().cloned() else {
            return;
        };
        if !source.can_copy() {
            return;
        }
        let initial_dir = self.file_operation_directory.initial(source.parent_dir());
        let default_name = source.default_save_name();
        let hwnd = self.hwnd;
        self.defer_modal(
            move || {
                crate::ui::file_dialog::save_file_dialog(
                    hwnd,
                    crate::ui::file_dialog::SaveFileDialogParams {
                        default_name: &default_name,
                        filter_name: "すべてのファイル",
                        filter_ext: "*.*",
                        initial_dir: initial_dir.as_deref(),
                        title: Some("ファイルを複製"),
                        ok_button_label: Some("複製"),
                        ..Default::default()
                    },
                )
            },
            move |app, result| {
                if let Some(dest) =
                    app.take_success("保存ダイアログの表示", next_action::DIALOG_RETRY, result)
                {
                    let result = app.document.copy_source_to(&source, &dest).map(Some);
                    if app
                        .take_success("ファイルの複製", next_action::FILE_COPY, result)
                        .is_some()
                    {
                        app.document.file_saved(&dest);
                        app.file_operation_directory.remember_file(&dest);
                    }
                }
            },
        );
    }

    fn marked_targets(&self, copy: bool) -> (Vec<usize>, usize) {
        let marked = self.document.file_list().marked_indices();
        let targets: Vec<_> = marked
            .iter()
            .copied()
            .filter(|&index| {
                let source = &self.document.file_list().files()[index].source;
                if copy {
                    source.can_copy()
                } else {
                    source.can_move()
                }
            })
            .collect();
        let skipped = marked.len() - targets.len();
        (targets, skipped)
    }

    fn notify_skipped(&mut self, skipped: usize, copy: bool) {
        if skipped > 0 {
            let (reason, next_action) = if copy {
                ("未展開コンテナ", next_action::SKIPPED_COPY)
            } else {
                (
                    "アーカイブ内画像・PDFページ・未展開コンテナ",
                    "移動・削除する通常ファイルだけをマークしてください",
                )
            };
            let notice = format!("対象外 {skipped} 件を処理しませんでした: {reason}");
            let notice = self
                .title_state
                .message()
                .map_or_else(|| notice.clone(), |error| format!("{error} / {notice}"));
            self.show_error_title(&notice, next_action, None);
        }
    }

    pub(crate) fn action_marked_delete(&mut self) {
        let (targets, skipped) = self.marked_targets(false);
        if targets.is_empty() {
            self.notify_skipped(skipped, false);
        } else {
            let paths: Vec<_> = targets
                .iter()
                .map(|&index| {
                    self.document.file_list().files()[index]
                        .source
                        .file_path()
                        .expect("操作対象の通常ファイル")
                        .to_path_buf()
                })
                .collect();
            let hwnd = self.hwnd;
            let prompt = self.discard_prompt(discard::DELETE, |index, _| targets.contains(&index));
            self.defer_modal(
                move || {
                    if !confirm_discard(hwnd, prompt.as_ref()) {
                        return (Vec::new(), Ok(None));
                    }
                    let refs: Vec<_> = paths.iter().map(PathBuf::as_path).collect();
                    run_marked_operation(&refs, || {
                        crate::shell::file_operations::delete_to_recycle_bin(hwnd, &refs)
                    })
                },
                move |app, (removed, result)| {
                    app.restore_file_operation_focus();
                    app.remove_completed(&removed, None);
                    app.take_success(
                        "マークしたファイルの削除",
                        &next_action::file_delete(menu::MARKED_DELETE_LABEL),
                        result,
                    );
                    app.notify_skipped(skipped, false);
                },
            );
        }
    }

    pub(crate) fn action_marked_move(&mut self) {
        self.marked_transfer(false);
    }
    pub(crate) fn action_marked_copy(&mut self) {
        self.marked_transfer(true);
    }

    fn marked_transfer(&mut self, copy: bool) {
        let (targets, skipped) = self.marked_targets(copy);
        if targets.is_empty() {
            self.notify_skipped(skipped, copy);
            return;
        }
        let sources: Vec<_> = targets
            .iter()
            .map(|&index| self.document.file_list().files()[index].source.clone())
            .collect();
        let initial_dir = self
            .file_operation_directory
            .initial(sources[0].parent_dir());
        let hwnd = self.hwnd;
        let prompt = if copy {
            None
        } else {
            self.discard_prompt(discard::MOVE, |index, _| targets.contains(&index))
        };
        self.defer_modal(
            move || {
                let result = crate::ui::file_dialog::select_folder_dialog(
                    hwnd,
                    if copy {
                        "複製先フォルダ"
                    } else {
                        "移動先フォルダ"
                    },
                    initial_dir.as_deref(),
                )
                .map(|dest| {
                    dest.filter(|_| confirm_discard(hwnd, prompt.as_ref()))
                        .map(|dest| {
                            let move_result = if copy {
                                None
                            } else {
                                let paths: Vec<_> = sources
                                    .iter()
                                    .map(|source| {
                                        source.file_path().expect("操作対象の通常ファイル")
                                    })
                                    .collect();
                                Some(run_marked_operation(&paths, || {
                                    crate::shell::file_operations::move_files(hwnd, &paths, &dest)
                                }))
                            };
                            (dest, move_result)
                        })
                });
                (sources, result)
            },
            move |app, (sources, result)| {
                if let Some((dest, move_result)) = app.take_success(
                    "フォルダ選択ダイアログの表示",
                    next_action::DIALOG_RETRY,
                    result,
                ) {
                    if copy {
                        let mut copied = false;
                        for source in &sources {
                            let result = app.document.copy_marked_source(source, &dest).map(Some);
                            copied |= app
                                .take_success(
                                    "マークファイルの複製",
                                    next_action::MARKED_COPY,
                                    result,
                                )
                                .is_some();
                        }
                        if copied {
                            app.file_operation_directory.remember_folder(&dest);
                        }
                    } else {
                        let (removed, result) =
                            move_result.expect("移動の要求はShell操作の結果を持つ");
                        app.restore_file_operation_focus();
                        app.remove_completed(&removed, Some(&dest));
                        if app
                            .take_success("マークファイルの移動", next_action::MARKED_MOVE, result)
                            .is_some()
                        {
                            app.file_operation_directory.remember_folder(&dest);
                        }
                    }
                }
                app.notify_skipped(skipped, copy);
            },
        );
    }

    pub(crate) fn action_marked_copy_names(&mut self) {
        let names: Vec<String> = self
            .document
            .file_list()
            .marked_indices()
            .iter()
            .map(|&i| self.document.file_list().files()[i].source.display_path())
            .collect();
        if !names.is_empty() {
            let text = names.join("\r\n");
            let hwnd = self.hwnd;
            self.defer_call(
                move || crate::clipboard::copy_text_to_clipboard(hwnd, &text),
                |app, result| {
                    if let Err(e) = result {
                        app.show_error_title(
                            "マークファイル名のコピーに失敗しました",
                            next_action::MARKED_COPY_NAMES,
                            Some(&format!("{e:#}")),
                        );
                    }
                },
            );
        }
    }

    pub(crate) fn action_paste_image(&mut self) {
        let hwnd = self.hwnd;
        self.defer_call(
            move || crate::clipboard::paste_image_from_clipboard(hwnd),
            |app, result| match result {
                Ok(Some(image)) => app.confirm_and_open_pasted_image(image),
                Ok(None) => {}
                Err(e) => app.show_error_title(
                    "貼り付けに失敗しました",
                    next_action::PASTE_READ,
                    Some(&format!("{e:#}")),
                ),
            },
        );
    }

    pub(super) fn confirm_and_open_pasted_image(&mut self, image: DecodedImage) {
        let prompt = self.discard_all_prompt(discard::OPEN);
        self.after_discard_confirmed(prompt, move |app| {
            app.open_pasted_image(&image);
        });
    }

    pub(super) fn open_pasted_image(&mut self, image: &DecodedImage) {
        let path = match self.pasted_images.save(image) {
            Ok(path) => path,
            Err(e) => {
                self.show_error_title(
                    "貼り付けた画像の一時保存に失敗しました",
                    next_action::PASTE_SAVE,
                    Some(&format!("{e:#}")),
                );
                return;
            }
        };
        let result = self.document.open_single(&path);
        self.update_selection(super::navigation::ImageChange::Open(&result));
        if let Err(e) = result {
            self.show_error_title(
                "貼り付けた画像を開けませんでした",
                next_action::PASTE_OPEN,
                Some(&format!("{e:#}")),
            );
        }
        self.process_document_events();
    }
}

impl AppWindow {
    pub(super) fn action_copy_file_name(&mut self) {
        if let Some(source) = self.document.current_source() {
            let text = source.display_path();
            let hwnd = self.hwnd;
            self.defer_call(
                move || crate::clipboard::copy_text_to_clipboard(hwnd, &text),
                |app, result| {
                    if let Err(e) = result {
                        app.show_error_title(
                            "ファイル名のコピーに失敗しました",
                            next_action::COPY_FILE_NAME,
                            Some(&format!("{e:#}")),
                        );
                    }
                },
            );
        }
    }

    pub(super) fn action_copy_image(&mut self) {
        if let Some(image) = self.document.current_image() {
            let target =
                crate::filter::transform::output_image(image, self.selection.current_rect())
                    .into_owned();
            let hwnd = self.hwnd;
            self.defer_call(
                move || crate::clipboard::copy_image_to_clipboard(hwnd, &target),
                |app, result| {
                    if let Err(e) = result {
                        app.show_error_title(
                            "画像のコピーに失敗しました",
                            next_action::COPY_IMAGE,
                            Some(&format!("{e:#}")),
                        );
                    }
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_list::Navigation;
    use crate::test_helpers::{assert_same_image, decode_file};

    #[test]
    fn file_operation_directory_shares_successful_destinations_until_reset() {
        let source_dir = Path::new(r"C:\images\source");
        let selected_folder = Path::new(r"D:\organized");
        let saved_file = Path::new(r"E:\exports\image.png");
        let mut directory = FileOperationDirectory::default();

        assert_eq!(
            directory.initial(Some(source_dir)).as_deref(),
            Some(source_dir)
        );

        directory.remember_folder(selected_folder);
        assert_eq!(
            directory.initial(Some(source_dir)).as_deref(),
            Some(selected_folder)
        );

        directory.remember_file(saved_file);
        assert_eq!(
            directory.initial(Some(source_dir)).as_deref(),
            Some(Path::new(r"E:\exports"))
        );

        directory.reset();
        assert_eq!(
            directory.initial(Some(source_dir)).as_deref(),
            Some(source_dir)
        );
    }

    use crate::app::test_support::TestApp;
    use crate::test_helpers::{TempDir, solid_image};

    fn app_pasting_into(dir: &Path) -> TestApp {
        let app = TestApp::new();
        app.with_app(|state| state.pasted_images = PastedImageFiles::new(dir.to_path_buf()));
        app
    }

    #[test]
    fn pasted_images_are_independent_between_windows() {
        let dir = TempDir::new("paste_windows");
        let image_a = solid_image(4, 3, [255, 0, 0, 255]);
        let image_b = solid_image(5, 2, [0, 0, 255, 255]);
        let app_a = app_pasting_into(&dir);
        let app_b = app_pasting_into(&dir);
        app_a.with_app(|state| state.open_pasted_image(&image_a));
        app_b.with_app(|state| state.open_pasted_image(&image_b));

        app_a.with_app(|state| state.document.reload());
        app_a.with_app(super::super::AppWindow::process_document_events);
        assert_same_image(app_a.borrow().document.current_image().unwrap(), &image_a);
        let data = app_a.borrow().document.read_file_data_current().unwrap();
        let rgba = image::load_from_memory(&data).unwrap().into_rgba8();
        assert_eq!(rgba.as_raw(), &image_a.data);
        let out = dir.join("export.png");
        app_a
            .with_app(|state| state.write_current_image(super::super::ExportFormat::Png, &out))
            .unwrap();

        app_a.destroy();
        app_b.destroy();
        assert_same_image(&decode_file(&out), &image_a);
    }

    #[test]
    fn missing_temp_directory_keeps_regular_image_export_available() {
        use crate::app::ExportFormat;
        use crate::shell::file_operations::test_driver::with_selected_path;

        let dir = TempDir::new("export_without_temp");
        let original = solid_image(4, 3, [10, 20, 30, 255]);
        let source = dir.join("photo.png");
        crate::test_helpers::write_png(&source, &original);
        let app = app_pasting_into(&dir.join("missing"));
        app.open_image_file(&source);
        let (name, initial) = app.borrow().export_defaults(ExportFormat::Png);
        assert_eq!(name, "photo.png");
        assert_eq!(
            initial.unwrap().canonicalize().unwrap(),
            dir.canonicalize().unwrap()
        );
        let out = dir.join("copy.png");
        with_selected_path(out.clone(), || {
            app.with_app(|state| state.export_image(ExportFormat::Png));
        });
        app.destroy();
        assert_same_image(&decode_file(&out), &original);
    }

    #[test]
    fn pasted_image_exports_survive_window_close_and_startup_cleanup() {
        use crate::app::ExportFormat;
        use crate::shell::file_operations::test_driver::with_selected_path;

        for crop in [false, true] {
            let dir = TempDir::new("paste_export");
            let app = app_pasting_into(&dir);
            let original = solid_image(4, 5, [10, 20, 30, 255]);
            let color = [80, 90, 100, 255];
            app.with_app(|state| state.open_pasted_image(&original));
            let source = app.borrow().pasted_images.files[0].clone();
            app.with_app(|state| {
                state.document.apply_edit(solid_image(4, 5, color));
                state.process_document_events();
                state.on_paint();
            });
            let expected = if crop {
                app.drag_select((0, 1), (2, 3));
                let rect = app.borrow().selection.current_rect().unwrap();
                assert!(rect.width < 4 || rect.height < 5);
                solid_image(rect.width as u32, rect.height as u32, color)
            } else {
                solid_image(4, 5, color)
            };
            let export = || app.with_app(|state| state.export_image(ExportFormat::Png));
            let archive = dir.join("gv_archive_123_1");
            std::fs::create_dir(&archive).unwrap();
            for target in [
                source.clone(),
                dir.join("gv_paste_123_0.png"),
                archive.join("image.png"),
            ] {
                with_selected_path(target, export);
                assert!(app.borrow().document.has_unsaved_edit());
                assert_same_image(&decode_file(&source), &original);
                assert!(!dir.join("gv_paste_123_0.png").exists());
                assert!(!archive.join("image.png").exists());
            }
            let (name, initial) = app.borrow().export_defaults(ExportFormat::Png);
            assert!(initial.is_none());
            let out = dir.join(name);
            with_selected_path(out.clone(), export);
            assert_eq!(app.borrow().document.has_unsaved_edit(), crop);
            app.destroy();
            assert!(!source.exists());
            let (orphan, file) = crate::temp_cleanup::create_paste_file(&dir).unwrap();
            drop(file);
            crate::temp_cleanup::cleanup_in(&dir, 0, |_| false);
            assert!(!orphan.exists());
            assert_same_image(&decode_file(&out), &expected);
        }
    }

    #[test]
    fn repeated_paste_creates_new_files() {
        let dir = TempDir::new("paste_repeat");
        let first = solid_image(2, 2, [10, 20, 30, 255]);
        let second = solid_image(3, 3, [200, 100, 0, 255]);
        let app = app_pasting_into(&dir);
        app.with_app(|state| state.open_pasted_image(&first));
        app.with_app(|state| state.open_pasted_image(&second));

        let files = app.borrow().pasted_images.files.clone();
        assert_eq!(files.len(), 2);
        assert_ne!(files[0], files[1]);
        assert_same_image(&decode_file(&files[0]), &first);
        assert_same_image(&decode_file(&files[1]), &second);
        assert_same_image(app.borrow().document.current_image().unwrap(), &second);

        app.destroy();
    }

    #[test]
    fn paste_save_failure_is_reported_and_keeps_previous() {
        let dir = TempDir::new("paste_fail");
        let first = solid_image(20, 20, [1, 2, 3, 255]);
        let app = app_pasting_into(&dir);
        app.with_app(|state| state.open_pasted_image(&first));
        app.with_app(AppWindow::on_paint);
        app.drag_select((2, 2), (10, 10));
        let selected = app.borrow().selection.current_rect().unwrap();
        let previous = app.borrow().pasted_images.files[0].clone();
        let previous_bytes = std::fs::read(&previous).unwrap();

        app.with_app(|state| state.pasted_images.dir = dir.join("missing"));
        app.with_app(super::super::AppWindow::begin_user_operation);
        app.with_app(|state| {
            state.confirm_and_open_pasted_image(solid_image(2, 2, [9, 9, 9, 255]));
        });
        assert_eq!(app.borrow().selection.current_rect(), Some(selected));
        let title = app.title();
        assert!(
            title.contains("貼り付けた画像の一時保存に失敗しました。一時フォルダ"),
            "{title}"
        );
        assert_eq!(app.borrow().pasted_images.files, vec![previous.clone()]);
        assert_eq!(std::fs::read(&previous).unwrap(), previous_bytes);
        assert_same_image(app.borrow().document.current_image().unwrap(), &first);

        app.destroy();
    }

    #[test]
    fn write_failure_removes_partial_file() {
        let dir = TempDir::new("paste_partial");
        let first = solid_image(2, 2, [5, 6, 7, 255]);
        let app = app_pasting_into(&dir);
        app.with_app(|state| state.open_pasted_image(&first));
        let previous = app.borrow().pasted_images.files[0].clone();

        app.with_app(|state| state.pasted_images.fail_next_write = true);
        app.with_app(super::super::AppWindow::begin_user_operation);
        app.with_app(|state| state.open_pasted_image(&solid_image(2, 2, [9, 9, 9, 255])));
        assert!(
            app.title()
                .contains("貼り付けた画像の一時保存に失敗しました"),
            "{}",
            app.title()
        );
        let remaining: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(remaining, vec![previous.clone()]);
        assert_eq!(app.borrow().pasted_images.files, vec![previous]);

        app.destroy();
    }

    #[test]
    fn destroying_window_removes_only_own_pasted_files() {
        let dir = TempDir::new("paste_destroy");
        let image_b = solid_image(3, 2, [0, 255, 0, 255]);
        let app_a = app_pasting_into(&dir);
        let app_b = app_pasting_into(&dir);
        app_a.with_app(|state| state.open_pasted_image(&solid_image(2, 2, [255, 255, 0, 255])));
        app_b.with_app(|state| state.open_pasted_image(&image_b));
        let path_a = app_a.borrow().pasted_images.files[0].clone();
        let path_b = app_b.borrow().pasted_images.files[0].clone();

        app_a.destroy();
        assert!(!path_a.exists());
        assert!(path_b.exists());

        app_b.with_app(|state| state.document.reload());
        app_b.with_app(super::super::AppWindow::process_document_events);
        assert_same_image(app_b.borrow().document.current_image().unwrap(), &image_b);
        assert!(!app_b.title().contains("エラー"), "{}", app_b.title());

        app_b.destroy();
        assert!(!path_b.exists());
    }
    fn mixed_source_app(
        dir: &Path,
        pdf_bytes: &[u8],
    ) -> (TestApp, PathBuf, Vec<crate::file_info::FileSource>) {
        let dir = crate::util::strip_extended_length_prefix(&std::fs::canonicalize(dir).unwrap());
        let png = crate::test_helpers::create_1x1_white_png();
        let image = dir.join("image.png");
        std::fs::write(&image, &png).unwrap();
        let archive = dir.join("archive.zip");
        std::fs::write(
            &archive,
            crate::test_helpers::single_entry_zip("inside.png", &png),
        )
        .unwrap();
        let pdf = dir.join("document.pdf");
        std::fs::write(&pdf, pdf_bytes).unwrap();
        let extracted = dir.join("original.7z");
        crate::test_helpers::create_test_7z(&extracted, &[("folder/extracted.png", &png)]);
        let app = TestApp::new();
        app.with_app(|state| {
            state
                .document
                .open_multiple(&[image.clone(), archive, pdf, extracted])
        })
        .unwrap();
        app.with_app(|state| state.document.wait_background_expansion_for_test());
        assert_eq!(app.borrow().document.file_list().len(), 4);
        for index in 0..4 {
            app.with_app(|state| state.document.navigate(Navigation::To(index)));
            app.with_app(|state| state.document.mark_current());
        }
        app.with_app(super::super::AppWindow::process_document_events);
        let sources = app
            .borrow()
            .document
            .file_list()
            .files()
            .iter()
            .map(|file| file.source.clone())
            .collect();
        (app, image, sources)
    }

    #[test]
    fn skipped_container_can_be_marked_again_after_expansion() {
        let dir = TempDir::new("marked_pending");
        let paths = ["a.zip", "b.zip"].map(|name| dir.join(name));
        let png = crate::test_helpers::create_1x1_white_png();
        for (path, name) in paths.iter().zip(["first.png", "second.png"]) {
            crate::test_helpers::create_test_zip(path, &[(name, &png)]);
        }
        let app = TestApp::new();
        app.with_app(|state| {
            state.document.open_containers(&paths).unwrap();
            state.document.mark_current();
            state.document.invert_all_marks();
            state.action_marked_copy();
        });
        assert!(app.title().contains("マークし直して"), "{}", app.title());
        app.with_app(|state| {
            state.document.navigate(Navigation::To(1));
            state.document.wait_background_expansion_for_test();
            assert_eq!(state.document.file_list().marked_count(), 0);
            state.document.mark_current();
        });
        crate::shell::file_operations::test_driver::with_selected_path(
            dir.path().to_path_buf(),
            || app.with_app(AppWindow::action_marked_copy),
        );
        assert_eq!(std::fs::read(dir.join("b_second.png")).unwrap(), png);
        assert!(!dir.join("a_first.png").exists());
        app.destroy();
    }

    #[test]
    fn marked_targets_depend_on_each_source_and_keep_excluded_marks() {
        use crate::file_info::FileSource;
        let dir = TempDir::new("marked_mixed");
        let (app, image, sources) = mixed_source_app(&dir, &crate::test_helpers::minimal_pdf());
        let current_indices: Vec<_> = sources
            .iter()
            .enumerate()
            .filter_map(|(index, source)| {
                matches!(
                    source,
                    FileSource::File(_)
                        | FileSource::PdfPage { .. }
                        | FileSource::ArchiveEntry {
                            on_demand: true,
                            ..
                        }
                )
                .then_some(index)
            })
            .collect();
        assert_eq!(current_indices.len(), 3);
        for index in current_indices {
            app.with_app(|state| state.document.navigate(Navigation::To(index)));
            app.with_app(super::super::AppWindow::process_document_events);
            let (targets, skipped) = app.with_app(|state| state.marked_targets(false));
            assert_eq!((targets.len(), skipped), (1, 3));
            assert_eq!(sources[targets[0]].file_path(), Some(image.as_path()));
            assert_eq!(
                app.with_app(|state| state.marked_targets(true)),
                ((0..4).collect(), 0)
            );
            for moving in [false, true] {
                app.with_app(super::super::AppWindow::begin_user_operation);
                let captured = crate::shell::file_operations::test_driver::with_selected_path(
                    dir.path().to_path_buf(),
                    || {
                        if moving {
                            app.with_app(super::super::AppWindow::action_marked_move);
                        } else {
                            app.with_app(super::super::AppWindow::action_marked_delete);
                        }
                    },
                );
                assert_eq!(
                    captured,
                    vec![(if moving { "move" } else { "delete" }, vec![image.clone()])]
                );
                let title = app.title();
                assert!(title.contains("対象外 3 件"), "{title}");
                assert!(
                    title.contains("アーカイブ内画像・PDFページ・未展開コンテナ"),
                    "{title}"
                );
                assert_eq!(app.borrow().document.file_list().len(), 4);
                assert_eq!(app.borrow().document.file_list().marked_count(), 4);
            }
        }
        let (targets, _) = app.with_app(|state| state.marked_targets(false));
        app.with_app(|state| state.document.remove_indices_from_list(&targets));
        app.with_app(super::super::AppWindow::process_document_events);
        assert_eq!(app.borrow().document.file_list().len(), 3);
        assert_eq!(app.borrow().document.file_list().marked_count(), 3);
        app.close_without_release();
    }

    #[test]
    fn single_copy_failure_keeps_existing_content_for_each_source_and_can_retry() {
        use std::os::windows::fs::OpenOptionsExt as _;

        let dir = TempDir::new("mixed_copy_retry");
        let (app, _, sources) = mixed_source_app(&dir, &crate::test_helpers::minimal_pdf());
        let output_dir = dir.join("copies");
        std::fs::create_dir(&output_dir).unwrap();
        let output = output_dir.join("destination.dat");
        for index in 0..sources.len() {
            app.with_app(|state| state.document.navigate(Navigation::To(index)));
            app.with_app(super::super::AppWindow::process_document_events);
            let expected = app.borrow().document.read_file_data_current().unwrap();
            std::fs::write(&output, b"original").unwrap();
            let locked = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&output)
                .unwrap();
            app.with_app(super::super::AppWindow::begin_user_operation);
            crate::shell::file_operations::test_driver::with_selected_path(output.clone(), || {
                app.with_app(super::super::AppWindow::action_copy_file);
            });
            assert!(
                app.title().contains("ファイルの複製に失敗しました"),
                "{}",
                app.title()
            );
            drop(locked);
            assert_eq!(std::fs::read(&output).unwrap(), b"original");
            assert_eq!(
                app.borrow().document.read_file_data_current().unwrap(),
                expected
            );
            assert_eq!(std::fs::read_dir(&output_dir).unwrap().count(), 1);

            app.with_app(super::super::AppWindow::begin_user_operation);
            crate::shell::file_operations::test_driver::with_selected_path(output.clone(), || {
                app.with_app(super::super::AppWindow::action_copy_file);
            });
            assert_eq!(std::fs::read(&output).unwrap(), expected);
            assert!(!app.title().contains("失敗"), "{}", app.title());
            assert_eq!(std::fs::read_dir(&output_dir).unwrap().count(), 1);
        }
        app.close_without_release();
    }

    fn pdf_with_colored_rectangles() -> Vec<u8> {
        use std::fmt::Write as _;
        let stream = "1 0 0 rg 0 0 1.5 1.5 re f\n0 0 1 rg 1.5 0 1.5 1.5 re f\n";
        let content = format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len());
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 3 1.5] /Resources << >> /Contents 4 0 R >>",
            &content,
        ];
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = [0; 4];
        for (index, object) in objects.into_iter().enumerate() {
            offsets[index] = pdf.len();
            writeln!(pdf, "{} 0 obj\n{object}\nendobj", index + 1).unwrap();
        }
        let xref = pdf.len();
        pdf.push_str("xref\n0 5\n0000000000 65535 f \n");
        for offset in offsets {
            writeln!(pdf, "{offset:010} 00000 n ").unwrap();
        }
        write!(
            pdf,
            "trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .unwrap();
        pdf.into_bytes()
    }

    fn assert_colored_pdf_png(bytes: &[u8]) {
        let png = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
            .unwrap()
            .to_rgb8();
        assert_eq!(png.dimensions(), (6, 3));
        assert_eq!(png.get_pixel(1, 1).0, [255, 0, 0]);
        assert_eq!(png.get_pixel(4, 1).0, [0, 0, 255]);
    }

    #[test]
    fn marked_copy_saves_each_source_content_and_pdf_single_copy_is_png() {
        use crate::file_info::FileSource;
        let dir = TempDir::new("mixed_copy");
        let (app, image, sources) = mixed_source_app(&dir, &pdf_with_colored_rectangles());
        let normal_index = sources
            .iter()
            .position(|source| matches!(source, FileSource::File(_)))
            .unwrap();
        app.with_app(|state| state.document.navigate(Navigation::To(normal_index)));
        app.with_app(super::super::AppWindow::process_document_events);
        let destination = dir.join("copies");
        std::fs::create_dir(&destination).unwrap();
        app.with_app(super::super::AppWindow::begin_user_operation);
        let captured = crate::shell::file_operations::test_driver::with_selected_path(
            destination.clone(),
            || app.with_app(super::super::AppWindow::action_marked_copy),
        );
        assert!(captured.is_empty(), "コンテナ本体をShellへ渡さない");
        assert_eq!(std::fs::read_dir(&destination).unwrap().count(), 4);
        for source in &sources {
            let bytes = std::fs::read(destination.join(source.default_save_name())).unwrap();
            if matches!(source, FileSource::PdfPage { .. }) {
                assert_colored_pdf_png(&bytes);
            } else {
                assert_eq!(bytes, std::fs::read(&image).unwrap());
            }
        }
        assert!(!destination.join("archive.zip").exists());
        assert!(!destination.join("document.pdf").exists());
        assert!(!app.title().contains("失敗"), "{}", app.title());
        let pdf_index = sources
            .iter()
            .position(|source| matches!(source, FileSource::PdfPage { .. }))
            .unwrap();
        app.with_app(|state| state.document.navigate(Navigation::To(pdf_index)));
        app.with_app(super::super::AppWindow::process_document_events);
        let single_dir = dir.join("single");
        std::fs::create_dir(&single_dir).unwrap();
        let output = single_dir.join(sources[pdf_index].default_save_name());
        app.with_app(super::super::AppWindow::begin_user_operation);
        let captured =
            crate::shell::file_operations::test_driver::with_selected_path(output.clone(), || {
                app.with_app(super::super::AppWindow::action_copy_file);
            });
        assert!(captured.is_empty());
        let bytes = std::fs::read(&output).unwrap();
        assert_colored_pdf_png(&bytes);
        assert_eq!(std::fs::read_dir(&single_dir).unwrap().count(), 1);
        assert!(!single_dir.join("document.pdf").exists());
        assert!(!app.title().contains("失敗"), "{}", app.title());
        app.close_without_release();
    }
}

#[cfg(test)]
mod shell_action_acceptance {
    use super::AppWindow;
    use crate::action::Action;
    use crate::app::test_support::TestApp;
    use crate::file_info::{FileInfo, FileSource};
    use crate::file_list::Navigation;
    use crate::shell::file_operations::test_driver::with_selected_path_and_real_operations;
    use crate::test_helpers::{TempDir, solid_image, write_png};
    use std::path::{Path, PathBuf};

    fn app_with_move_images(dir: &Path) -> (TestApp, [PathBuf; 3]) {
        let dir = crate::util::strip_extended_length_prefix(&std::fs::canonicalize(dir).unwrap());
        let source = dir.join("source");
        std::fs::create_dir(&source).unwrap();
        let paths = ["a.png", "b.png", "c.png"].map(|name| source.join(name));
        for (path, red) in paths.iter().zip([10, 11, 12]) {
            write_png(path, &solid_image(2, 2, [red, 20, 30, 255]));
        }
        let app = TestApp::new();
        app.with_app(|state| state.document.open_folder(&source))
            .unwrap();
        app.with_app(AppWindow::process_document_events);
        assert_eq!(app.borrow().document.file_list().len(), 3);
        for (index, path) in paths.iter().enumerate() {
            assert_eq!(
                app.borrow().document.file_list().files()[index]
                    .source
                    .file_path(),
                Some(path.as_path())
            );
        }
        (app, paths)
    }

    #[test]
    fn replacing_a_prefetched_neighbor_shows_the_saved_pixels() {
        use crate::test_helpers::{assert_same_image, decode_file};
        use std::time::{Duration, Instant};
        for copy in [false, true] {
            let dir = TempDir::new("replace_cached");
            let (app, paths) = app_with_move_images(&dir);
            let deadline = Instant::now() + Duration::from_secs(10);
            while !app.borrow().document.is_cached(1) {
                assert!(Instant::now() < deadline);
                app.with_app(AppWindow::process_document_events);
                std::thread::yield_now();
            }
            crate::shell::file_operations::test_driver::with_selected_path(
                paths[1].clone(),
                || {
                    if copy {
                        app.with_app(AppWindow::action_copy_file);
                    } else {
                        app.with_app(|state| state.export_image(crate::app::ExportFormat::Png));
                    }
                },
            );
            app.with_app(|state| state.document.navigate(Navigation::To(1)));
            let saved = decode_file(&paths[1]);
            assert_same_image(&saved, &decode_file(&paths[0]));
            assert_same_image(app.borrow().document.current_image().unwrap(), &saved);
            app.destroy();
        }
    }

    #[test]
    fn replacing_an_edited_neighbor_keeps_unsaved_and_unrelated_edits() {
        use crate::shell::file_operations::test_driver::with_selected_path;
        use crate::test_helpers::{assert_same_image, decode_file};
        for (copy, unsaved) in [(false, false), (true, false), (false, true), (true, true)] {
            let dir = TempDir::new("replace_edited");
            let (app, paths) = app_with_move_images(&dir);
            let edit = solid_image(2, 2, [55, 66, 77, 255]);
            let other = solid_image(2, 2, [11, 44, 77, 255]);
            app.with_app(|state| {
                state.document.navigate(Navigation::To(2));
                state.document.apply_edit(other.clone());
                state.document.mark_current_edit_saved();
                state.document.navigate(Navigation::To(1));
                state.document.apply_edit(edit.clone());
            });
            if !unsaved {
                with_selected_path(paths[1].clone(), || {
                    app.with_app(|state| state.execute_action(Action::ExportPng));
                });
                assert!(!app.borrow().document.has_unsaved_edit());
            }
            app.with_app(|state| state.document.navigate(Navigation::To(0)));
            with_selected_path(paths[1].clone(), || {
                app.with_app(|state| {
                    state.execute_action(if copy {
                        Action::CopyFile
                    } else {
                        Action::ExportPng
                    });
                });
            });
            let saved = decode_file(&paths[1]);
            assert_same_image(&saved, &decode_file(&paths[0]));
            app.with_app(|state| state.document.navigate(Navigation::To(1)));
            assert_same_image(
                app.borrow().document.current_image().unwrap(),
                if unsaved { &edit } else { &saved },
            );
            assert_eq!(app.borrow().document.has_unsaved_edit(), unsaved);
            app.with_app(|state| state.document.navigate(Navigation::To(2)));
            assert_same_image(app.borrow().document.current_image().unwrap(), &other);
            app.destroy();
        }
    }

    #[test]
    fn moving_over_an_edited_image_keeps_only_unsaved_edits_at_destination() {
        use crate::shell::file_operations::test_driver::{
            with_confirmed_overwrite, with_selected_path,
        };
        use crate::test_helpers::{assert_same_image, decode_file};
        let _com = crate::test_helpers::StaComGuard::init().unwrap();
        for (marked, unsaved, stay) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, false, true),
            (true, true, true),
        ] {
            let dir = TempDir::new("move_over_edit");
            let (app, paths) = app_with_move_images(&dir);
            let folder = dir.join("destination");
            std::fs::create_dir(&folder).unwrap();
            let dest = folder.join("a.png");
            let moved = decode_file(&paths[0]);
            let edit = solid_image(2, 2, [55, 66, 77, 255]);
            write_png(&dest, &solid_image(2, 2, [40, 30, 20, 255]));
            app.with_app(|state| {
                state
                    .document
                    .append_test_file(FileInfo::from_path(&dest).unwrap());
                state.document.mark_current();
                state.document.navigate(Navigation::Last);
                state.document.apply_edit(edit.clone());
            });
            if !unsaved {
                with_selected_path(dest.clone(), || {
                    app.with_app(|state| state.execute_action(Action::ExportPng));
                });
                assert!(!app.borrow().document.has_unsaved_edit());
            }
            if !stay {
                app.with_app(|state| state.document.navigate(Navigation::To(0)));
            }
            with_confirmed_overwrite(if marked { folder } else { dest.clone() }, || {
                app.with_app(if marked {
                    AppWindow::action_marked_move
                } else {
                    AppWindow::action_move_file
                });
            });
            assert!(!paths[0].exists());
            assert_same_image(&decode_file(&dest), &moved);
            if !stay {
                app.with_app(|state| state.document.navigate(Navigation::Last));
            }
            assert_same_image(
                app.borrow().document.current_image().unwrap(),
                if unsaved { &edit } else { &moved },
            );
            assert_eq!(app.borrow().document.has_unsaved_edit(), unsaved);
            app.destroy();
        }
    }

    #[test]
    fn interrupted_operations_keep_only_unfinished_marks() {
        for failed in [false, true] {
            let dir = TempDir::new("partial_operation");
            let (app, paths) = app_with_move_images(&dir);
            app.with_app(|state| state.document.invert_all_marks());
            let refs = paths.each_ref().map(PathBuf::as_path);
            let (removed, result) = super::run_marked_operation(&refs, || {
                std::fs::rename(&paths[0], dir.join("moved.png"))?;
                if !failed {
                    std::fs::write(&paths[0], b"replacement")?;
                }
                if failed {
                    anyhow::bail!("後続の操作に失敗");
                }
                Ok(false)
            });
            assert_eq!(result.is_err(), failed);
            app.with_app(|state| state.remove_completed(&removed, None));
            let state = app.borrow();
            let list = state.document.file_list();
            assert_eq!(list.marked_indices(), vec![0, 1]);
            assert_eq!(
                list.files()
                    .iter()
                    .map(|f| f.source.file_path().unwrap())
                    .collect::<Vec<_>>(),
                &refs[1..]
            );
            drop(state);
            app.destroy();
        }
    }

    #[test]
    fn single_move_action_removes_moved_row_and_keeps_other_marks() {
        let _com = crate::test_helpers::StaComGuard::init().unwrap();
        let dir = TempDir::new("single_move_action");
        let (app, paths) = app_with_move_images(&dir);
        let expected: Vec<_> = paths
            .iter()
            .map(|path| std::fs::read(path).unwrap())
            .collect();
        let destination_dir = dir.join("destination");
        std::fs::create_dir(&destination_dir).unwrap();
        let destination = destination_dir.join("renamed.png");
        app.with_app(|state| {
            state.document.mark_current();
            state.document.navigate(Navigation::To(1));
            state.document.mark_current();
            state.document.navigate(Navigation::To(0));
        });
        app.with_app(AppWindow::begin_user_operation);
        let captured = with_selected_path_and_real_operations(destination.clone(), || {
            app.with_app(AppWindow::action_move_file);
        });
        assert_eq!(captured, vec![("move_single", vec![paths[0].clone()])]);
        assert!(!paths[0].exists());
        assert_eq!(std::fs::read(&destination).unwrap(), expected[0]);
        assert_eq!(std::fs::read(&paths[1]).unwrap(), expected[1]);
        assert_eq!(std::fs::read(&paths[2]).unwrap(), expected[2]);
        assert_eq!(std::fs::read_dir(&destination_dir).unwrap().count(), 1);
        {
            let state = app.borrow();
            let files = state.document.file_list().files();
            assert_eq!(files.len(), 2);
            assert_eq!(state.document.file_list().marked_count(), 1);
            assert_eq!(files[0].source.file_path(), Some(paths[1].as_path()));
            assert!(files[0].marked);
            assert_eq!(files[1].source.file_path(), Some(paths[2].as_path()));
            assert!(!files[1].marked);
            assert!(
                files
                    .iter()
                    .all(|file| file.source.file_path() != Some(paths[0].as_path()))
            );
        }
        assert!(!app.title().contains("失敗"), "{}", app.title());
        app.destroy();
    }

    #[test]
    fn delete_actions_send_files_to_recycle_bin_and_remove_only_their_rows() {
        let _com = crate::test_helpers::StaComGuard::init().unwrap();
        let dir = TempDir::new("delete_action");
        let (app, paths) = app_with_move_images(&dir);
        for (action, deleted, remaining) in [
            (Action::DeleteFile, &paths[0], &paths[1..]),
            (Action::MarkedDelete, &paths[2], &paths[1..2]),
        ] {
            let bytes = std::fs::read(deleted).unwrap();
            if action == Action::MarkedDelete {
                app.with_app(|state| state.execute_action(Action::NavigateLast));
                app.with_app(|state| state.execute_action(Action::MarkSet));
                app.with_app(|state| state.execute_action(Action::NavigateFirst));
            }
            with_selected_path_and_real_operations(PathBuf::new(), || {
                app.with_app(|state| state.execute_action(action));
            });
            assert!(!deleted.exists(), "{action:?}");
            assert_eq!(
                crate::test_helpers::take_from_recycle_bin(deleted),
                Some(bytes),
                "{action:?}はごみ箱から戻せる"
            );
            let state = app.borrow();
            let listed: Vec<_> = state
                .document
                .file_list()
                .files()
                .iter()
                .map(|file| file.source.file_path().unwrap().to_path_buf())
                .collect();
            assert_eq!(listed, remaining, "{action:?}");
        }
        app.destroy();
    }

    #[test]
    fn marked_move_action_moves_supported_marks_and_keeps_excluded_mark() {
        let _com = crate::test_helpers::StaComGuard::init().unwrap();
        let dir = TempDir::new("marked_move_action");
        let (app, paths) = app_with_move_images(&dir);
        let expected: Vec<_> = paths
            .iter()
            .map(|path| std::fs::read(path).unwrap())
            .collect();
        let destination = dir.join("destination");
        std::fs::create_dir(&destination).unwrap();
        let excluded = dir.join("excluded.png");
        write_png(&excluded, &solid_image(3, 2, [80, 90, 100, 255]));
        let excluded_bytes = std::fs::read(&excluded).unwrap();
        let mut info = FileInfo::from_path(&excluded).unwrap();
        info.source = FileSource::ArchiveEntry {
            archive: dir.join("original.7z"),
            entry: "excluded.png".into(),
            on_demand: false,
            temp_path: Some(excluded.clone()),
            entry_index: None,
        };
        info.marked = true;
        app.with_app(|state| {
            state.document.append_test_file(info);
            state.document.mark_current();
            state.document.navigate(Navigation::To(1));
            state.document.mark_current();
            state.document.navigate(Navigation::To(0));
        });
        assert_eq!(app.borrow().document.file_list().marked_count(), 3);
        app.with_app(AppWindow::begin_user_operation);
        let captured = with_selected_path_and_real_operations(destination.clone(), || {
            app.with_app(AppWindow::action_marked_move);
        });
        assert_eq!(
            captured,
            vec![("move", vec![paths[0].clone(), paths[1].clone()])]
        );
        for (path, bytes) in paths[..2].iter().zip(&expected[..2]) {
            assert!(!path.exists());
            assert_eq!(
                std::fs::read(destination.join(path.file_name().unwrap())).unwrap(),
                *bytes
            );
        }
        assert_eq!(std::fs::read_dir(&destination).unwrap().count(), 2);
        assert_eq!(std::fs::read(&paths[2]).unwrap(), expected[2]);
        assert_eq!(std::fs::read(&excluded).unwrap(), excluded_bytes);
        {
            let state = app.borrow();
            let files = state.document.file_list().files();
            assert_eq!(files.len(), 2);
            assert_eq!(state.document.file_list().marked_count(), 1);
            assert_eq!(files[0].source.file_path(), Some(paths[2].as_path()));
            assert!(!files[0].marked);
            assert!(matches!(
                &files[1].source,
                FileSource::ArchiveEntry { temp_path: Some(path), .. } if path == &excluded
            ));
            assert!(files[1].marked);
            for moved in &paths[..2] {
                assert!(
                    files
                        .iter()
                        .all(|file| file.source.file_path() != Some(moved.as_path()))
                );
            }
        }
        assert!(app.title().contains("対象外 1 件"), "{}", app.title());
        assert!(!app.title().contains("失敗"), "{}", app.title());
        app.destroy();
    }
}
