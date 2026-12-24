use super::*;
use std::path::Path;

pub(crate) struct TestApp(Box<WindowState>);

impl TestApp {
    pub(crate) fn new() -> Self {
        Self::launch(Config::default(), &[])
    }

    pub(crate) fn launch(config: Config, files: &[PathBuf]) -> Self {
        Self(AppWindow::create_hidden_for_test(config, files))
    }

    pub(crate) fn send(&self, msg: u32, wparam: usize, lparam: isize) {
        unsafe { SendMessageW(self.hwnd(), msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))) };
    }

    pub(crate) fn shown_color(&self) -> [u8; 3] {
        self.with_app(AppWindow::on_paint);
        let app = self.borrow();
        let rect = app.renderer.last_draw_rect().expect("画像を描画した");
        app.renderer.drawn_pixel(
            (rect.x + rect.width / 2.0) as u32,
            (rect.y + rect.height / 2.0) as u32,
        )
    }

    pub(crate) fn hwnd(&self) -> HWND {
        self.0.hwnd()
    }

    pub(crate) fn with_app<R>(&self, f: impl FnOnce(&mut AppWindow) -> R) -> R {
        self.0.with_app(f)
    }

    pub(crate) fn borrow(&self) -> std::cell::Ref<'_, AppWindow> {
        self.0.borrow()
    }

    pub(crate) fn destroy(self) {
        drop(self);
    }

    /// ウィンドウを閉じ、本体と同じくAppWindowを解放せずに残す
    ///
    /// 本体はメッセージループの後に`process::exit`で終わり、AppWindowを解放しない。
    /// PDFを描画した後に、ウィンドウ破棄済みのD2DRendererを解放すると、
    /// テストプロセスの終了時に終了コードが2170になる。測定では本体と同じ終了経路にそろえる。
    pub(crate) fn close_without_release(self) {
        let this = std::mem::ManuallyDrop::new(self);
        unsafe {
            let _ = DestroyWindow(this.hwnd());
        }
    }

    pub(crate) fn title(&self) -> String {
        let mut buf = [0u16; 1024];
        let len = unsafe { GetWindowTextW(self.hwnd(), &mut buf) };
        String::from_utf16_lossy(&buf[..len as usize])
    }

    pub(crate) fn paint_and_check_redraw(&self) -> bool {
        let before = self.borrow().redraw_request_count.get();
        self.with_app(AppWindow::on_paint);
        self.borrow().redraw_request_count.get() != before
    }

    pub(crate) fn open_image_file(&self, path: &Path) {
        self.with_app(|app| app.document.open_single(path).unwrap());
        self.with_app(AppWindow::process_document_events);
        assert!(self.borrow().document.current_image().is_some());
    }

    pub(crate) fn drag_select(&self, from: (i32, i32), to: (i32, i32)) {
        let (rect, w, h) = {
            let app = self.borrow();
            let rect = *app.renderer.last_draw_rect().expect("drawn");
            let img = app.document.current_image().expect("image");
            (rect, img.width, img.height)
        };
        let lparam = |p: (i32, i32)| {
            let sx = rect.x + (p.0 as f32 + 0.5) / w as f32 * rect.width;
            let sy = rect.y + (p.1 as f32 + 0.5) / h as f32 * rect.height;
            LPARAM(((sy as isize) << 16) | (sx as isize & 0xFFFF))
        };
        self.with_app(|app| app.on_lbutton_down(lparam(from)));
        self.with_app(|app| app.on_mouse_move(lparam(to)));
        self.with_app(AppWindow::on_lbutton_up);
    }
}

impl Drop for TestApp {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd());
        }
    }
}
