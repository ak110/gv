use crate::file_list::Navigation;
use windows::Win32::Foundation::HWND;

use super::{AppWindow, next_action};
use crate::file_info::FileInfo;
use crate::ui::confirm_dialog::message_line_with_name;

const UNSAVED: &str = "編集を保存していない画像があります。";

#[derive(Clone, Copy)]
pub(super) struct DiscardOperation {
    title: &'static str,
    reason: &'static str,
    question: &'static str,
    label: &'static str,
}

pub(super) const EXIT: DiscardOperation = DiscardOperation {
    title: "終了",
    reason: UNSAVED,
    question: "編集を捨てて終了しますか？",
    label: "捨てて終了",
};
pub(super) const OPEN: DiscardOperation = DiscardOperation {
    title: "別の画像を開く",
    reason: UNSAVED,
    question: "編集を捨てて別の画像を開きますか？",
    label: "捨てて開く",
};
pub(super) const CLOSE_ALL: DiscardOperation = DiscardOperation {
    title: "全て閉じる",
    reason: UNSAVED,
    question: "編集を捨てて全て閉じますか？",
    label: "捨てて閉じる",
};
pub(super) const RELOAD: DiscardOperation = DiscardOperation {
    title: "再読み込み",
    reason: UNSAVED,
    question: "編集を捨てて元の画像に戻しますか？",
    label: "捨てて戻す",
};
pub(super) const REMOVE: DiscardOperation = DiscardOperation {
    title: "リストから削除",
    reason: UNSAVED,
    question: "編集を捨ててリストから除きますか？",
    label: "捨てて除く",
};
pub(super) const DELETE: DiscardOperation = DiscardOperation {
    title: "ファイルの削除",
    reason: UNSAVED,
    question: "編集を捨ててファイルを削除しますか？",
    label: "捨てて削除",
};
pub(super) const MOVE: DiscardOperation = DiscardOperation {
    title: "ファイルの移動",
    reason: UNSAVED,
    question: "編集を捨ててファイルを移動しますか？",
    label: "捨てて移動",
};
pub(super) const UPDATE: DiscardOperation = DiscardOperation {
    title: "アップデート",
    reason: UNSAVED,
    question: "編集を捨てて更新しますか？",
    label: "捨てて更新",
};
const LEAVE: DiscardOperation = DiscardOperation {
    title: "メモリー不足",
    reason: "編集した画像を残すメモリーが足りません。",
    question: "編集を捨てて別の画像へ移りますか？",
    label: "捨てて移る",
};

pub(super) struct DiscardPrompt {
    operation: DiscardOperation,
    message: String,
}

impl DiscardPrompt {
    fn new(hwnd: HWND, names: &[String], operation: DiscardOperation) -> Option<Self> {
        let first = names.first()?;
        let count = if names.len() > 1 {
            format!(" など{}枚", names.len())
        } else {
            String::new()
        };
        let names = message_line_with_name(hwnd, first, &count);
        Some(Self {
            operation,
            message: format!("{}\n{names}\n{}", operation.reason, operation.question),
        })
    }

    fn confirm(&self, hwnd: HWND) -> bool {
        crate::ui::confirm_dialog::show_discard_dialog(
            hwnd,
            self.operation.title,
            &self.message,
            self.operation.label,
        )
        .unwrap_or_else(|e| {
            crate::util::show_error_box(
                hwnd,
                self.operation.title,
                "確認ダイアログの表示に失敗しました",
                next_action::DIALOG_RETRY,
                Some(&format!("{e:#}")),
            );
            false
        })
    }
}

pub(super) fn confirm_discard(hwnd: HWND, prompt: Option<&DiscardPrompt>) -> bool {
    prompt.is_none_or(|prompt| prompt.confirm(hwnd))
}

impl AppWindow {
    pub(super) fn discard_prompt(
        &self,
        operation: DiscardOperation,
        affected: impl Fn(usize, &FileInfo) -> bool,
    ) -> Option<DiscardPrompt> {
        DiscardPrompt::new(
            self.hwnd,
            &self.document.unsaved_edit_names(affected),
            operation,
        )
    }

    pub(super) fn discard_all_prompt(&self, operation: DiscardOperation) -> Option<DiscardPrompt> {
        self.discard_prompt(operation, |_, _| true)
    }

    pub(super) fn discard_current_prompt(
        &self,
        operation: DiscardOperation,
    ) -> Option<DiscardPrompt> {
        let current = self.document.file_list().current_index();
        self.discard_prompt(operation, |index, _| current == Some(index))
    }

    pub(super) fn after_discard_confirmed(
        &mut self,
        prompt: Option<DiscardPrompt>,
        proceed: impl FnOnce(&mut Self) + 'static,
    ) {
        let Some(prompt) = prompt else {
            proceed(self);
            return;
        };
        let hwnd = self.hwnd;
        self.defer_modal(
            move || prompt.confirm(hwnd),
            |app, confirmed| {
                if confirmed {
                    proceed(app);
                } else {
                    // 一覧パネルで選んだ移動をやめた時に、選択行を表示中の画像へ戻す。 (pyfltr: allow-comment)
                    app.sync_file_list_panel();
                }
            },
        );
    }

    pub(crate) fn navigate_with_guard(&mut self, navigation: Navigation) {
        if !self.document.navigation_requires_discard(navigation) {
            self.apply_navigation(navigation, false);
            return;
        }
        self.stop_slideshow();
        let prompt = self.discard_current_prompt(LEAVE);
        self.after_discard_confirmed(prompt, move |app| {
            app.apply_navigation(navigation, true);
        });
    }

    fn apply_navigation(&mut self, navigation: Navigation, discard: bool) {
        let was_edited = self.document.is_edited();
        let moved = if discard {
            self.document.navigate_discarding_edit(navigation)
        } else {
            self.document.navigate(navigation)
        };
        self.update_selection(super::navigation::ImageChange::WithinList { moved, was_edited });
        self.process_document_events();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::app::test_support::TestApp;
    use crate::shell::file_operations::test_driver::with_selected_path;
    use crate::test_helpers::{TempDir, solid_image, write_png};
    use crate::ui::dialog::{
        assert_button_text, cancel_test_dialog, close_test_dialog, confirm_test_dialog,
        with_test_driver,
    };
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        IsWindow, SendMessageW, WM_CLOSE, WM_QUERYENDSESSION,
    };

    const EDITED: [u8; 4] = [1, 2, 3, 255];

    fn open_images(dir: &TempDir, count: usize) -> TestApp {
        for index in 0..count {
            write_png(
                &dir.join(format!("{index}.png")),
                &solid_image(4, 4, [200, 200, 200, 255]),
            );
        }
        let app = TestApp::new();
        app.with_app(|state| state.document.open_folder(dir).unwrap());
        app.with_app(AppWindow::process_document_events);
        app
    }

    fn edit(app: &TestApp) {
        app.with_app(|state| state.document.apply_edit(solid_image(4, 4, EDITED)));
        app.with_app(AppWindow::process_document_events);
    }

    fn act(app: &TestApp, action: Action) {
        app.with_app(|state| state.execute_action(action));
    }

    fn shows_edit(app: &TestApp) -> bool {
        app.borrow().document.current_image().unwrap().data[..4] == EDITED
    }

    #[test]
    fn edit_survives_navigation_filter_and_list_changes_without_prompt() {
        let dir = TempDir::new("edit_kept");
        let app = open_images(&dir, 4);
        assert!(!app.title().contains("編集済み"));
        edit(&app);
        assert!(app.title().contains("編集済み"), "{}", app.title());

        act(&app, Action::NavigateForward);
        assert!(!shows_edit(&app));
        assert!(!app.title().contains("編集済み"));
        act(&app, Action::NavigateForward);
        act(&app, Action::RemoveFromList);
        act(&app, Action::NavigateFirst);
        assert!(shows_edit(&app));
        assert!(app.title().contains("編集済み"));

        act(&app, Action::PFilterToggle);
        act(&app, Action::PFilterGrayscaleSimple);
        assert!(shows_edit(&app));
        act(&app, Action::PFilterToggle);
        act(&app, Action::ShuffleAll);
        let index = app
            .borrow()
            .document
            .file_list()
            .files()
            .iter()
            .position(|file| file.file_name == "0.png")
            .unwrap();
        app.with_app(|state| state.navigate_with_guard(Navigation::To(index)));
        assert!(shows_edit(&app));

        let out = dir.join("saved.png");
        with_selected_path(out.clone(), || act(&app, Action::ExportPng));
        assert_eq!(crate::test_helpers::decode_file(&out).data[..4], EDITED);
        assert!(!app.title().contains("編集済み"), "{}", app.title());
        app.destroy();
    }

    #[test]
    fn reload_asks_before_restoring_original() {
        let dir = TempDir::new("edit_reload");
        let app = open_images(&dir, 1);
        act(&app, Action::Reload);
        edit(&app);
        with_test_driver(
            |hwnd| {
                assert_button_text(hwnd, 1, "捨てて戻す");
                cancel_test_dialog(hwnd);
            },
            || act(&app, Action::Reload),
        );
        assert!(shows_edit(&app));
        with_test_driver(confirm_test_dialog, || act(&app, Action::Reload));
        assert!(!shows_edit(&app));
        assert!(!app.borrow().document.has_any_unsaved_edit());
        assert!(!app.title().contains("編集済み"));
        app.destroy();
    }

    #[test]
    fn cancelling_open_preserves_confirmed_selection() {
        let dir = TempDir::new("cancel_open_selection");
        let app = open_images(&dir, 1);
        edit(&app);
        let selected = select(&app);
        for (action, path) in [
            (Action::OpenFile, dir.join("0.png")),
            (Action::OpenFolder, dir.to_path_buf()),
            (Action::BookmarkLoad, dir.join("images.gvbm")),
        ] {
            with_selected_path(path, || {
                with_test_driver(cancel_test_dialog, || act(&app, action));
            });
            assert_eq!(app.borrow().selection.current_rect(), Some(selected));
            assert!(shows_edit(&app));
        }
        app.destroy();
    }

    fn select(app: &TestApp) -> crate::selection::PixelRect {
        app.with_app(AppWindow::on_paint);
        app.drag_select((0, 0), (3, 3));
        app.borrow().selection.current_rect().unwrap()
    }

    #[test]
    fn selection_follows_the_displayed_image_across_operations() {
        use crate::app::file_ops::PastedImageFiles;

        let dir = TempDir::new("edit_remove_selection");
        let app = open_images(&dir, 2);
        let selection = || app.borrow().selection.current_rect();
        let selected = select(&app);
        with_selected_path(dir.join("missing.png"), || act(&app, Action::OpenFile));
        assert!(app.title().contains("ファイルを開けませんでした"));
        assert_eq!(selection(), Some(selected));
        with_selected_path(dir.join("0.png"), || act(&app, Action::OpenFile));
        assert!(selection().is_none());

        let selected = select(&app);
        act(&app, Action::MarkSet);
        act(&app, Action::NavigateForward);
        assert_eq!(app.borrow().document.file_list().current_index(), Some(1));
        assert_eq!(selection(), Some(selected));
        edit(&app);
        act(&app, Action::NavigateBack);
        assert!(!shows_edit(&app));
        assert!(selection().is_none());
        select(&app);
        act(&app, Action::NavigateForward);
        assert!(shows_edit(&app));
        assert!(selection().is_none());
        let selected = select(&app);
        with_selected_path(dir.join("0.png"), || {
            with_test_driver(cancel_test_dialog, || act(&app, Action::OpenFile));
        });
        assert_eq!(selection(), Some(selected));
        act(&app, Action::NavigateLast);
        assert_eq!(selection(), Some(selected));
        act(&app, Action::MarkedRemoveFromList);
        assert_eq!(app.borrow().document.file_list().len(), 1);
        assert!(shows_edit(&app));
        assert_eq!(selection(), Some(selected));
        act(&app, Action::MarkedRemoveFromList);
        assert_eq!(selection(), Some(selected));
        act(&app, Action::NavigateForward);
        assert_eq!(selection(), Some(selected));
        with_test_driver(confirm_test_dialog, || act(&app, Action::Reload));
        assert!(!shows_edit(&app));
        assert!(selection().is_none());

        let selected = select(&app);
        let paste = |path| {
            app.with_app(|state| {
                state.pasted_images = PastedImageFiles::new(path);
                state.confirm_and_open_pasted_image(solid_image(4, 4, EDITED));
            });
        };
        paste(dir.join("missing"));
        assert!(app.title().contains("一時保存に失敗"));
        assert_eq!(selection(), Some(selected));
        paste(dir.to_path_buf());
        assert!(shows_edit(&app));
        assert!(selection().is_none());

        select(&app);
        act(&app, Action::RemoveFromList);
        assert!(app.borrow().document.current_image().is_none());
        assert!(selection().is_none());
        with_selected_path(dir.join("0.png"), || act(&app, Action::OpenFile));
        select(&app);
        act(&app, Action::CloseAll);
        assert!(app.borrow().document.current_image().is_none());
        assert!(selection().is_none());
        app.destroy();
    }

    #[test]
    fn cancelled_prompt_and_capture_loss_end_selection_drag() {
        use windows::Win32::UI::WindowsAndMessaging::{WM_CAPTURECHANGED, WM_MOUSEMOVE};
        for capture_lost in [false, true] {
            let dir = TempDir::new("edit_drag");
            let app = open_images(&dir, 1);
            edit(&app);
            app.with_app(AppWindow::on_paint);
            let rect = *app.borrow().renderer.last_draw_rect().unwrap();
            let point = |x: f32| {
                let (x, y) = (rect.x + rect.width * x, rect.y + rect.height * x);
                LPARAM(((y as isize) << 16) | x as isize)
            };
            app.with_app(|state| state.on_lbutton_down(point(0.1)));
            app.with_app(|state| state.on_mouse_move(point(0.6)));
            assert!(app.borrow().selection.is_dragging());
            if capture_lost {
                app.send(WM_CAPTURECHANGED, 0, 0);
            } else {
                with_test_driver(cancel_test_dialog, || act(&app, Action::Reload));
            }
            assert!(!app.borrow().selection.is_dragging());
            let selected = app.borrow().selection.current_rect();
            assert!(selected.is_some());
            app.send(WM_MOUSEMOVE, 0, point(0.9).0);
            assert_eq!(app.borrow().selection.current_rect(), selected);
            app.destroy();
        }
    }

    fn listed_labels(app: &TestApp) -> Vec<String> {
        use windows::Win32::UI::Controls::{LVITEMW, LVM_GETITEMTEXTW};

        let listview = app.borrow().file_list_panel.listview_hwnd();
        let count = app.borrow().document.file_list().len();
        (0..count)
            .map(|row| {
                let mut text = [0u16; 64];
                let mut item = LVITEMW {
                    pszText: windows::core::PWSTR(text.as_mut_ptr()),
                    cchTextMax: 64,
                    ..Default::default()
                };
                // SAFETY: itemとtextは同期SendMessageWが戻るまで生存し、cchTextMaxはtextの要素数と等しい。
                let len = unsafe {
                    SendMessageW(
                        listview,
                        LVM_GETITEMTEXTW,
                        Some(WPARAM(row)),
                        Some(LPARAM(std::ptr::from_mut(&mut item) as isize)),
                    )
                };
                String::from_utf16(&text[..len.0 as usize]).unwrap()
            })
            .collect()
    }

    #[test]
    fn file_list_marks_every_unsaved_edit_until_saved_or_reloaded() {
        let dir = TempDir::new("edit_list_mark");
        let app = open_images(&dir, 4);
        act(&app, Action::ToggleFileList);
        edit(&app);
        act(&app, Action::NavigateForward);
        act(&app, Action::NavigateForward);
        edit(&app);
        act(&app, Action::MarkSet);
        act(&app, Action::NavigateForward);
        assert_eq!(
            listed_labels(&app),
            [
                "\u{3000} ＊0.png",
                "\u{3000} 1.png",
                "★ ＊2.png",
                "\u{3000} 3.png"
            ]
        );

        act(&app, Action::NavigateFirst);
        act(&app, Action::NavigateForward);
        act(&app, Action::RemoveFromList);
        assert_eq!(
            listed_labels(&app),
            ["\u{3000} ＊0.png", "★ ＊2.png", "\u{3000} 3.png"]
        );
        act(&app, Action::ShuffleAll);
        let mut shuffled = listed_labels(&app);
        shuffled.sort();
        assert_eq!(
            shuffled,
            ["★ ＊2.png", "\u{3000} 3.png", "\u{3000} ＊0.png"]
        );

        let show = |name: &str| {
            let index = app
                .borrow()
                .document
                .file_list()
                .files()
                .iter()
                .position(|file| file.file_name == name)
                .unwrap();
            app.with_app(|state| state.navigate_with_guard(Navigation::To(index)));
        };
        show("0.png");
        app.with_app(|state| state.document.mark_current_edit_saved());
        app.with_app(AppWindow::process_document_events);
        assert!(!app.title().contains("編集済み"));
        show("2.png");
        with_test_driver(confirm_test_dialog, || act(&app, Action::Reload));
        assert!(
            listed_labels(&app)
                .iter()
                .all(|label| !label.contains('＊'))
        );
        app.destroy();
    }

    #[test]
    fn file_list_distinguishes_long_names_that_differ_only_in_last_number() {
        let dir = TempDir::new("list_long_names");
        for number in 1..=4 {
            write_png(
                &dir.join(format!(
                    "20260812 北海道旅行 富良野のラベンダー畑と十勝岳 IMG_{number:04}.png"
                )),
                &solid_image(4, 4, [200, 200, 200, 255]),
            );
        }
        let app = TestApp::new();
        app.with_app(|state| state.document.open_folder(&dir).unwrap());
        app.with_app(AppWindow::process_document_events);
        act(&app, Action::ToggleFileList);
        act(&app, Action::NavigateForward);
        act(&app, Action::MarkSet);
        act(&app, Action::NavigateForward);
        edit(&app);
        act(&app, Action::NavigateForward);
        act(&app, Action::MarkSet);
        edit(&app);
        for ((label, number), marks) in
            listed_labels(&app)
                .iter()
                .zip(1..)
                .zip(["\u{3000} ", "★ ", "\u{3000} ＊", "★ ＊"])
        {
            assert!(label.starts_with(&format!("{marks}20260812")), "{label}");
            assert!(label.ends_with(&format!("{number:04}.png")), "{label}");
        }
        app.destroy();
    }

    #[test]
    fn operations_that_lose_kept_edits_ask_first() {
        for action in [Action::CloseAll, Action::MarkedRemoveFromList, Action::Exit] {
            let dir = TempDir::new("edit_lost");
            let app = open_images(&dir, 3);
            edit(&app);
            act(&app, Action::MarkSet);
            act(&app, Action::NavigateForward);
            with_test_driver(close_test_dialog, || act(&app, action));
            assert_eq!(app.borrow().document.file_list().len(), 3, "{action:?}");
            act(&app, Action::NavigateBack);
            assert!(shows_edit(&app), "{action:?}");
            act(&app, Action::NavigateForward);
            with_test_driver(confirm_test_dialog, || act(&app, action));
            if action == Action::Exit {
                assert!(!unsafe { IsWindow(Some(app.hwnd())) }.as_bool());
            } else {
                assert!(app.borrow().document.file_list().len() < 3, "{action:?}");
                assert!(!app.borrow().document.has_any_unsaved_edit());
            }
            app.destroy();
        }
    }

    #[test]
    fn paste_asks_before_replacing_edited_image() {
        let dir = TempDir::new("edit_paste");
        let app = open_images(&dir, 1);
        edit(&app);
        let pasted = || solid_image(2, 2, [9, 9, 9, 255]);
        with_test_driver(cancel_test_dialog, || {
            app.with_app(|state| state.confirm_and_open_pasted_image(pasted()));
        });
        assert!(shows_edit(&app));
        with_test_driver(confirm_test_dialog, || {
            app.with_app(|state| state.confirm_and_open_pasted_image(pasted()));
        });
        assert_eq!(app.borrow().document.current_image().unwrap().width, 2);
        app.destroy();
    }

    #[test]
    fn window_close_and_session_end_wait_only_for_unsaved_edits() {
        let dir = TempDir::new("edit_close");
        let app = open_images(&dir, 2);
        let hwnd = app.hwnd();
        let query_end =
            || unsafe { SendMessageW(hwnd, WM_QUERYENDSESSION, Some(WPARAM(0)), Some(LPARAM(0))) };
        assert_ne!(query_end().0, 0);
        edit(&app);
        act(&app, Action::NavigateForward);
        assert_eq!(query_end().0, 0);
        with_test_driver(
            move |dialog| {
                unsafe { SendMessageW(hwnd, WM_CLOSE, None, None) };
                assert!(unsafe { IsWindow(Some(hwnd)) }.as_bool());
                cancel_test_dialog(dialog);
            },
            || unsafe {
                SendMessageW(hwnd, WM_CLOSE, None, None);
            },
        );
        assert!(unsafe { IsWindow(Some(hwnd)) }.as_bool());

        act(&app, Action::NavigateBack);
        app.with_app(|state| state.document.mark_current_edit_saved());
        assert_ne!(query_end().0, 0);
        unsafe { SendMessageW(hwnd, WM_CLOSE, None, None) };
        assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
        app.destroy();
    }

    #[test]
    fn skipping_failed_images_back_to_current_keeps_edit_and_selection() {
        let dir = TempDir::new("navigation_failed");
        std::fs::write(dir.join("1.png"), b"invalid png").unwrap();
        let app = open_images(&dir, 1);
        select(&app);
        act(&app, Action::NavigateForward);
        assert!(app.borrow().document.file_list().files()[1].load_failed);
        assert!(app.borrow().document.current_image().is_none());
        assert!(app.borrow().selection.current_rect().is_none());
        act(&app, Action::NavigateFirst);
        edit(&app);
        let selected = select(&app);
        app.with_app(|state| state.document.set_edit_memory_limit(0));
        for action in [
            Action::NavigateForward,
            Action::NavigateBack,
            Action::Navigate50Forward,
            Action::NavigateNextMark,
            Action::NavigatePrevFolder,
            Action::ShuffleAll,
            Action::ShuffleGroups,
        ] {
            with_test_driver(
                move |_| panic!("unexpected prompt for {action:?}"),
                || act(&app, action),
            );
            assert!(shows_edit(&app), "{action:?}");
            assert_eq!(
                app.borrow().selection.current_rect(),
                Some(selected),
                "{action:?}"
            );
        }
        app.destroy();
    }

    #[test]
    fn repeated_source_keeps_the_displayed_edit_without_extra_memory() {
        let dir = TempDir::new("edit_repeated");
        let app = open_images(&dir, 1);
        app.with_app(|state| {
            let duplicate = FileInfo::from_path(state.document.current_path().unwrap()).unwrap();
            state.document.append_test_file(duplicate);
            state.document.set_edit_memory_limit(0);
        });
        edit(&app);
        let selected = select(&app);
        with_test_driver(
            |_| panic!("unexpected prompt for repeated source"),
            || act(&app, Action::NavigateForward),
        );
        assert_eq!(app.borrow().document.file_list().current_index(), Some(1));
        assert!(shows_edit(&app));
        assert_eq!(app.borrow().selection.current_rect(), Some(selected));
        app.destroy();
    }

    #[test]
    fn navigation_asks_only_when_edit_does_not_fit_in_memory() {
        let dir = TempDir::new("edit_limit");
        let app = open_images(&dir, 3);
        app.with_app(|state| state.document.set_edit_memory_limit(4 * 4 * 4));
        edit(&app);
        act(&app, Action::NavigateForward);
        edit(&app);
        for (action, index) in [(Action::NavigateBack, 0), (Action::NavigateForward, 1)] {
            with_test_driver(
                |_| panic!("the destination edit returns to the display"),
                || act(&app, action),
            );
            assert_eq!(
                app.borrow().document.file_list().current_index(),
                Some(index)
            );
            assert!(shows_edit(&app));
            assert!(app.borrow().document.has_unsaved_edit());
        }
        let selected = select(&app);
        app.with_app(|state| state.slideshow_active = true);
        with_test_driver(cancel_test_dialog, || {
            app.with_app(AppWindow::on_slideshow_timer);
        });
        assert!(!app.borrow().slideshow_active);
        assert_eq!(app.borrow().document.file_list().current_index(), Some(1));
        assert!(shows_edit(&app));

        assert_eq!(app.borrow().selection.current_rect(), Some(selected));
        with_test_driver(confirm_test_dialog, || act(&app, Action::NavigateForward));
        assert!(app.borrow().selection.current_rect().is_none());
        assert_eq!(app.borrow().document.file_list().current_index(), Some(2));
        act(&app, Action::NavigateBack);
        assert!(!shows_edit(&app));
        act(&app, Action::NavigateBack);
        assert!(shows_edit(&app));

        app.with_app(|state| state.document.mark_current_edit_saved());
        act(&app, Action::NavigateForward);
        edit(&app);
        act(&app, Action::NavigateForward);
        act(&app, Action::NavigateBack);
        assert!(shows_edit(&app));
        act(&app, Action::NavigateBack);
        assert!(!shows_edit(&app));
        app.destroy();
    }

    #[test]
    fn prompt_names_first_image_and_count_within_line_width() {
        assert!(DiscardPrompt::new(HWND::default(), &[], EXIT).is_none());
        let one = DiscardPrompt::new(HWND::default(), &["a.png".into()], EXIT).unwrap();
        assert_eq!(
            one.message,
            "編集を保存していない画像があります。\na.png\n編集を捨てて終了しますか？"
        );
        for long in [
            format!("{}.png", "あ".repeat(40)),
            format!("{}.png", "W".repeat(32)),
            "SUMMER VACATION HOKKAIDO MOMENT 2026_0812 ORIGINAL.png".into(),
        ] {
            let many = DiscardPrompt::new(HWND::default(), &[long, "b.png".into()], OPEN).unwrap();
            let line = many.message.lines().nth(1).unwrap();
            assert!(
                line.contains('…') && line.ends_with(".png など2枚"),
                "{line}"
            );
            assert!(
                many.message
                    .lines()
                    .all(|line| message_line_with_name(HWND::default(), line, "") == line),
                "{line}"
            );
        }
    }
}
