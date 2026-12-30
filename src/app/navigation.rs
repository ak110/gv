use super::{AppWindow, discard, next_action};
use crate::document::Document;
use crate::file_list::Navigation;

pub(super) enum ImageChange<'a> {
    Open(&'a anyhow::Result<()>),
    WithinList { moved: bool, was_edited: bool },
}

impl AppWindow {
    pub(super) fn change_image(&mut self, f: impl FnOnce(&mut Document)) {
        let was_edited = self.document.is_edited();
        let source = self.document.current_source().cloned();
        f(&mut self.document);
        self.update_selection(ImageChange::WithinList {
            moved: source.as_ref() != self.document.current_source(),
            was_edited,
        });
        self.process_document_events();
    }

    pub(super) fn update_selection(&mut self, change: ImageChange<'_>) {
        let clear = match change {
            ImageChange::Open(result) => result.is_ok(),
            ImageChange::WithinList { moved, was_edited } => {
                was_edited != self.document.is_edited()
                    || (moved && (was_edited || !self.selection.is_selected()))
            }
        };
        if clear || self.document.current_image().is_none() {
            self.selection.deselect();
        }
    }

    pub(crate) fn navigate_to_page_dialog(&mut self) {
        let total = self.document.file_list().len();
        if total == 0 {
            return;
        }
        let current = self.document.file_list().current_index().unwrap_or(0) + 1;
        let hwnd = self.hwnd;
        self.defer_modal(
            move || crate::ui::page_dialog::show_page_dialog(hwnd, current, total),
            move |app, result| {
                if let Some(page) =
                    app.take_success("ダイアログの表示", next_action::DIALOG_RETRY, result)
                {
                    let index = (page.saturating_sub(1)).min(total - 1);
                    app.stop_slideshow();
                    app.navigate_with_guard(Navigation::To(index));
                }
            },
        );
    }
}

impl AppWindow {
    pub(super) fn action_reload(&mut self) {
        let prompt = self.discard_current_prompt(discard::RELOAD);
        self.after_discard_confirmed(prompt, |app| app.change_image(Document::reload));
    }

    pub(super) fn action_shuffle_groups(&mut self) {
        self.change_image(Document::shuffle_groups);
    }

    pub(super) fn action_shuffle_all(&mut self) {
        self.change_image(Document::shuffle_all);
    }

    pub(super) fn action_navigate_to_page(&mut self) {
        self.navigate_to_page_dialog();
    }
}

#[cfg(test)]
mod tests {
    use crate::action::Action;
    use crate::app::test_support::TestApp;
    use crate::test_helpers::{TempDir, solid_image, write_png};
    use crate::ui::dialog::{
        assert_dialog_unconfirmed, cancel_test_dialog, submit_test_value, with_test_driver,
    };

    #[test]
    fn rejected_page_input_and_cancel_preserve_page_and_edited_pixels() {
        let dir = TempDir::new("invalid_page");
        write_png(&dir.join("a.png"), &solid_image(4, 3, [10, 20, 30, 255]));
        write_png(&dir.join("b.png"), &solid_image(4, 3, [40, 50, 60, 255]));
        let app = TestApp::new();
        app.with_app(|state| state.document.open(&dir.join("a.png")).unwrap());
        app.with_app(super::super::AppWindow::process_document_events);
        app.with_app(|state| state.execute_action(Action::InvertColors));
        let index = app.borrow().document.file_list().current_index();
        let pixels = app.borrow().document.current_image().unwrap().data.clone();
        assert!(app.borrow().document.has_unsaved_edit());
        with_test_driver(
            |hwnd| {
                for input in ["0", "3", "abc"] {
                    submit_test_value(hwnd, 0, input);
                    assert_dialog_unconfirmed(hwnd);
                }
                cancel_test_dialog(hwnd);
            },
            || app.with_app(|state| state.execute_action(Action::NavigateToPage)),
        );
        assert_eq!(app.borrow().document.file_list().current_index(), index);
        assert_eq!(app.borrow().document.current_image().unwrap().data, pixels);
        assert!(app.borrow().document.has_unsaved_edit());
        app.destroy();
    }

    #[test]
    fn slideshow_keeps_edit_and_only_unedited_selection() {
        let dir = TempDir::new("navigation_selection");
        for index in 0..2 {
            write_png(
                &dir.join(format!("image{index}.png")),
                &solid_image(20, 20, [10, 20, 30, 255]),
            );
        }
        let app = TestApp::new();
        app.with_app(|state| state.document.open_folder(&dir).unwrap());
        app.with_app(super::super::AppWindow::process_document_events);
        app.with_app(super::super::AppWindow::on_paint);
        app.drag_select((2, 2), (10, 10));
        let selected = app.borrow().selection.current_rect();
        assert!(selected.is_some());
        app.with_app(|state| state.slideshow_active = true);
        app.with_app(|state| state.slideshow_repeat = true);
        app.with_app(super::super::AppWindow::on_slideshow_timer);
        assert_eq!(app.borrow().selection.current_rect(), selected);
        assert_eq!(app.borrow().document.file_list().current_index(), Some(1));
        app.with_app(|state| {
            state
                .document
                .apply_edit(solid_image(20, 20, [80, 90, 100, 255]));
        });
        app.with_app(super::super::AppWindow::on_slideshow_timer);
        assert!(!app.borrow().document.has_unsaved_edit());
        assert!(app.borrow().document.has_any_unsaved_edit());
        assert!(app.borrow().selection.current_rect().is_none());
        assert_eq!(app.borrow().document.file_list().current_index(), Some(0));
        app.destroy();
    }

    #[test]
    fn page_dialog_keeps_edit_and_only_unedited_selection() {
        let dir = TempDir::new("page_navigation_selection");
        for index in 0..2 {
            write_png(
                &dir.join(format!("image{index}.png")),
                &solid_image(20, 20, [10, 20, 30, 255]),
            );
        }
        let app = TestApp::new();
        app.with_app(|state| state.document.open_folder(&dir).unwrap());
        app.with_app(super::super::AppWindow::process_document_events);
        app.with_app(super::super::AppWindow::on_paint);
        app.drag_select((2, 2), (10, 10));
        let selected = app.borrow().selection.current_rect();
        assert!(selected.is_some());
        crate::ui::dialog::with_test_driver(
            |hwnd| crate::ui::dialog::submit_test_value(hwnd, 0, "2"),
            || app.with_app(super::super::AppWindow::navigate_to_page_dialog),
        );
        assert_eq!(app.borrow().document.file_list().current_index(), Some(1));
        assert_eq!(app.borrow().selection.current_rect(), selected);
        app.with_app(|state| {
            state
                .document
                .apply_edit(solid_image(20, 20, [80, 90, 100, 255]));
        });
        crate::ui::dialog::with_test_driver(
            |hwnd| crate::ui::dialog::submit_test_value(hwnd, 0, "1"),
            || app.with_app(super::super::AppWindow::navigate_to_page_dialog),
        );
        assert_eq!(app.borrow().document.file_list().current_index(), Some(0));
        assert!(!app.borrow().document.has_unsaved_edit());
        assert!(app.borrow().document.has_any_unsaved_edit());
        assert!(app.borrow().selection.current_rect().is_none());
        app.destroy();
    }
}
