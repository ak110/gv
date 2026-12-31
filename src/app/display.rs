use super::AppWindow;
use crate::render::layout::LayoutChange;
use crate::ui::window;
use windows::Win32::UI::WindowsAndMessaging::*;

impl AppWindow {
    pub(super) fn current_image_size(&self) -> Option<(u32, u32)> {
        self.document
            .current_image()
            .map(|img| (img.width, img.height))
    }

    fn image_area_size(&self) -> (f32, f32) {
        let (w, h) = window::get_client_size(self.hwnd);
        (
            w as f32 - self.file_list_panel.panel_width() as f32,
            h as f32,
        )
    }

    pub(super) fn toggle_always_on_top(&mut self) {
        self.always_on_top = !self.always_on_top;
        if !self.fullscreen.is_fullscreen() {
            let z_order = if self.always_on_top {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            let hwnd = self.hwnd;
            self.defer_ui(move || unsafe {
                let _ = SetWindowPos(hwnd, Some(z_order), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            });
        }
    }

    pub(super) fn toggle_fullscreen(&mut self) {
        let entering = !self.fullscreen.is_fullscreen();

        let change = self.fullscreen.prepare_toggle(
            self.hwnd,
            self.always_on_top,
            self.keep_titlebar_in_fullscreen,
        );
        self.defer_ui(change);

        let hwnd = self.hwnd;
        if entering {
            self.defer_ui(move || unsafe {
                let _ = SetMenu(hwnd, None);
            });
        } else {
            self.cursor_hider.force_show(self.hwnd);
            if self.menu_visible {
                let menu = self.menu;
                self.defer_ui(move || unsafe {
                    let _ = SetMenu(hwnd, Some(menu));
                });
            }
        }
        self.file_list_panel
            .sync_visibility(self.fullscreen.is_fullscreen());
        let panel = self.file_list_panel.clone();
        self.defer_ui(move || panel.apply_visibility());
        self.sync_file_list_panel();
        self.defer_call(
            move || window::get_client_size(hwnd),
            |app, (width, height)| app.on_size(width, height),
        );
    }

    pub(super) fn toggle_maximize(&self) {
        let hwnd = self.hwnd;
        self.defer_ui(move || unsafe {
            let mut placement = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            let _ = GetWindowPlacement(hwnd, std::ptr::from_mut(&mut placement));
            if placement.showCmd == SW_MAXIMIZE.0 as u32 {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
            }
        });
    }

    pub(super) fn action_toggle_menu_bar(&mut self) {
        if !self.fullscreen.is_fullscreen() {
            self.menu_visible = !self.menu_visible;
            let hwnd = self.hwnd;
            let menu = self.menu_visible.then_some(self.menu);
            self.defer_ui(move || unsafe {
                let _ = SetMenu(hwnd, menu);
            });
        }
    }

    pub(super) fn action_toggle_cursor_hide(&mut self) {
        self.cursor_hider.toggle_enabled(self.hwnd);
    }

    pub(super) fn action_toggle_maximize(&mut self) {
        if !self.fullscreen.is_fullscreen() {
            self.toggle_maximize();
        }
    }

    pub(super) fn action_minimize(&mut self) {
        let hwnd = self.hwnd;
        self.defer_ui(move || unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        });
    }

    pub(super) fn action_cycle_alpha_background(&mut self) {
        self.renderer.cycle_alpha_background();
        self.invalidate();
    }

    fn update_layout(&mut self, change: LayoutChange) {
        self.renderer.update_layout(change);
        self.invalidate();
    }

    pub(super) fn action_toggle_margin(&mut self) {
        self.update_layout(LayoutChange::ToggleMargin);
    }

    pub(super) fn action_zoom_reset(&mut self) {
        self.update_layout(LayoutChange::ZoomReset);
    }

    pub(super) fn action_zoom_out(&mut self) {
        if let Some(image) = self.current_image_size() {
            let window = self.image_area_size();
            self.update_layout(LayoutChange::ZoomOut { image, window });
        }
    }

    pub(super) fn action_zoom_in(&mut self) {
        if let Some(image) = self.current_image_size() {
            let window = self.image_area_size();
            self.update_layout(LayoutChange::ZoomIn { image, window });
        }
    }

    pub(super) fn action_display_auto_fit(&mut self) {
        self.update_layout(LayoutChange::AutoFit);
    }

    pub(super) fn action_display_auto_shrink(&mut self) {
        self.update_layout(LayoutChange::AutoShrink);
    }
}
