#[cfg(test)]
pub(crate) mod benchmark;
mod bookmark;
mod discard;
mod dispatch;
mod display;
pub(crate) use dispatch::WindowState;
mod export;
mod file_ops;
mod image_edit;
mod info;
mod mark;
mod mouse;
mod navigation;
mod next_action;
mod open;
mod panel;
mod slideshow;
mod system;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod user_flows;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use crossbeam_channel::Receiver;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, UpdateWindow, ValidateRect};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::{DragAcceptFiles, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::action::Action;
use crate::archive::ArchiveManager;
use crate::config::Config;
use crate::document::{Document, DocumentEvent};
use crate::extension_registry::ExtensionRegistry;
use crate::file_list::Navigation;
use crate::image::{DecoderChain, StandardDecoder};
use crate::render::D2DRenderer;
use crate::render::d2d_renderer::DrawOutcome;
use crate::selection::Selection;
use crate::susie::SusieManager;
use crate::ui::cursor_hider::{CursorHider, TIMER_ID_CURSOR_HIDE};
use crate::ui::file_list_panel::FileListPanel;
use crate::ui::font::MonospaceFont;
use crate::ui::fullscreen::FullscreenState;
use crate::ui::key_config::{InputChord, KeyConfig, Modifiers, MouseButton, WheelDirection};
use crate::ui::menu;
use crate::ui::window;

const WM_DOCUMENT_EVENT: u32 = WM_APP + 1;

use export::ExportFormat;
use slideshow::TIMER_ID_SLIDESHOW;

const MAX_RENDER_RECOVERY_ATTEMPTS: u32 = 3;

#[derive(Default, Debug, PartialEq, Eq)]
enum TitleNotice {
    #[default]
    None,
    UserError(String),
    ImageError(String),
    RenderError(String),
}

#[derive(Default)]
struct TitleState {
    notice: TitleNotice,
    open_errors: Vec<crate::document::ErrorNotice>,
    other_error: Option<String>,
    recovery_attempts: u32,
}

impl TitleState {
    fn message(&self) -> Option<&str> {
        match &self.notice {
            TitleNotice::None => None,
            TitleNotice::UserError(message)
            | TitleNotice::ImageError(message)
            | TitleNotice::RenderError(message) => Some(message),
        }
    }

    fn user_error(&mut self, message: String) {
        self.open_errors.clear();
        self.other_error = None;
        self.notice = TitleNotice::UserError(message);
    }

    fn add_open_error(&mut self, notice: crate::document::ErrorNotice) {
        if let Some(group) = self.open_errors.iter_mut().find(|group| {
            group.summary == notice.summary && group.next_action == notice.next_action
        }) {
            group.targets.extend(notice.targets);
            if let Some(detail) = notice.detail {
                let text = group.detail.get_or_insert_with(String::new);
                text.push_str(" / ");
                text.push_str(&detail);
            }
        } else {
            self.open_errors.push(notice);
        }
    }

    fn render_error(&mut self, message: String) -> bool {
        if matches!(
            self.notice,
            TitleNotice::UserError(_) | TitleNotice::ImageError(_)
        ) {
            return false;
        }
        self.notice = TitleNotice::RenderError(message);
        true
    }

    fn begin_user_operation(&mut self) -> bool {
        self.open_errors.clear();
        self.other_error = None;
        std::mem::take(&mut self.notice) != TitleNotice::None
    }

    fn drawn(&mut self) -> bool {
        self.recovery_attempts = 0;
        if matches!(self.notice, TitleNotice::RenderError(_)) {
            self.notice = TitleNotice::None;
            return true;
        }
        false
    }

    fn target_lost(&mut self) -> bool {
        self.recovery_attempts = self.recovery_attempts.saturating_add(1);
        self.recovery_attempts <= MAX_RENDER_RECOVERY_ATTEMPTS
    }
}

pub(crate) struct AppWindow {
    pub(crate) hwnd: HWND,
    effects: std::cell::RefCell<std::collections::VecDeque<dispatch::UiEffect>>,
    pub(crate) document: Document,
    pub(crate) event_receiver: Receiver<DocumentEvent>,
    pub(crate) renderer: D2DRenderer,
    pub(crate) fullscreen: FullscreenState,
    pub(crate) cursor_hider: CursorHider,
    pub(crate) always_on_top: bool,
    pub(crate) keep_titlebar_in_fullscreen: bool,
    pub(crate) key_config: KeyConfig,
    wheel_modifiers: Modifiers,
    wheel_remainder: i32,
    wheel_steps: std::collections::VecDeque<Action>,
    pub(crate) susie_plugin_dir: Option<PathBuf>,
    pub(crate) menu: HMENU,
    pub(crate) menu_visible: bool,
    pub(crate) file_list_panel: FileListPanel,
    pub(crate) monospace_font: MonospaceFont,
    pub(crate) selection: Selection,
    file_operation_directory: file_ops::FileOperationDirectory,
    pub(crate) slideshow_active: bool,
    pub(crate) slideshow_interval_ms: u32,
    pub(crate) slideshow_repeat: bool,
    pub(crate) last_bookmark: Option<(PathBuf, String)>,
    title_state: TitleState,
    pasted_images: file_ops::PastedImageFiles,
    #[cfg(test)]
    redraw_request_count: std::cell::Cell<u32>,
}

impl AppWindow {
    pub fn create(config: Config, initial_files: &[PathBuf]) -> Result<Box<WindowState>> {
        Self::create_with_visibility(config, initial_files, true)
    }

    #[cfg(test)]
    pub(crate) fn create_hidden_for_test(
        config: Config,
        initial_files: &[PathBuf],
    ) -> Box<WindowState> {
        Self::create_with_visibility(config, initial_files, false)
            .expect("hidden AppWindow creation failed")
    }

    fn create_with_visibility(
        config: Config,
        initial_files: &[PathBuf],
        visible: bool,
    ) -> Result<Box<WindowState>> {
        let class_name = windows::core::w!("gv_main");

        let icon = unsafe {
            let hmodule = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).ok();
            let hinstance = hmodule.map(|m| windows::Win32::Foundation::HINSTANCE(m.0));
            #[allow(
                clippy::manual_dangling_ptr,
                reason = "MAKEINTRESOURCEに相当するアイコンIDを渡す"
            )]
            LoadIconW(hinstance, windows::core::PCWSTR(1 as *const u16)).ok()
        };
        window::register_window_class_with_icon(class_name, Some(Self::wnd_proc), icon)?;

        let hwnd = window::create_window(class_name, windows::core::w!("ぐらびゅ"), 1024, 768)?;

        if let Some(ref icon) = icon {
            unsafe {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(0)),
                    Some(LPARAM(icon.0 as isize)),
                );
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(1)),
                    Some(LPARAM(icon.0 as isize)),
                );
            }
        }

        unsafe {
            DragAcceptFiles(hwnd, true);
        }

        let (sender, receiver) = crossbeam_channel::unbounded();
        let renderer = D2DRenderer::new(hwnd, &config.display)?;

        let mut registry = ExtensionRegistry::new();
        let spi_dir = crate::paths::susie_plugin_dir(&config.susie.plugin_dir).ok();
        let susie_manager = spi_dir
            .as_deref()
            .map(SusieManager::discover)
            .unwrap_or_default();
        susie_manager.register_extensions(&mut registry);

        let registry = Arc::new(registry);

        let mut decoders: Vec<Box<dyn crate::image::ImageDecoder>> =
            vec![Box::new(StandardDecoder::new())];
        for decoder in susie_manager.create_image_decoders() {
            decoders.push(decoder);
        }
        let decoder = Arc::new(DecoderChain::new(decoders));

        let mut archive_manager = ArchiveManager::new(Arc::clone(&registry));
        for handler in susie_manager.create_archive_handlers(Arc::clone(&registry)) {
            archive_manager.add_handler(handler);
        }

        let document = Document::new(
            sender,
            decoder,
            Arc::clone(&registry),
            archive_manager,
            config.list.default_sort,
        );

        let always_on_top = config.window.always_on_top;
        let keep_titlebar_in_fullscreen = config.window.keep_titlebar_in_fullscreen;
        let base_image_size = config.prefetch.base_image_size();

        let key_config_path = crate::paths::key_config_path().ok();
        let key_config = KeyConfig::load(key_config_path.as_deref());

        let menu_handle = menu::build_menu_bar(&key_config);

        let file_list_panel = FileListPanel::create(hwnd);

        let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
        let monospace_font = MonospaceFont::for_dpi(dpi);
        unsafe {
            let _ = SendMessageW(
                file_list_panel.listview_hwnd(),
                WM_SETFONT,
                Some(WPARAM(monospace_font.hfont().0 as usize)),
                Some(LPARAM(1)),
            );
        }

        let app = Self {
            hwnd,
            effects: std::cell::RefCell::default(),
            document,
            event_receiver: receiver,
            renderer,
            fullscreen: FullscreenState::new(),
            cursor_hider: CursorHider::new(),
            always_on_top,
            keep_titlebar_in_fullscreen,
            key_config,
            wheel_modifiers: Modifiers::default(),
            wheel_remainder: 0,
            wheel_steps: std::collections::VecDeque::new(),
            susie_plugin_dir: spi_dir,
            menu: menu_handle,
            menu_visible: true,
            file_list_panel,
            monospace_font,
            selection: Selection::new(),
            file_operation_directory: file_ops::FileOperationDirectory::default(),
            slideshow_active: false,
            slideshow_interval_ms: config.slideshow.interval_ms,
            slideshow_repeat: config.slideshow.repeat,
            last_bookmark: None,
            title_state: TitleState::default(),
            pasted_images: file_ops::PastedImageFiles::new(std::env::temp_dir()),
            #[cfg(test)]
            redraw_request_count: std::cell::Cell::new(0),
        };
        let state = Box::new(WindowState::new(app));

        window::set_window_data(hwnd, std::ptr::from_ref(&*state).cast_mut());
        state.with_app(|app| {
            let hwnd_raw = hwnd.0 as isize;
            let notify: std::sync::Arc<dyn Fn() + Send + Sync> =
                std::sync::Arc::new(move || unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut _)),
                        WM_DOCUMENT_EVENT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                });
            let cache_budget = Self::get_cache_budget();
            app.document.set_edit_memory_limit(cache_budget / 2);
            if let Err(e) = app
                .document
                .start_prefetch(notify, cache_budget, base_image_size)
            {
                app.show_error_title(
                    "先読みエンジンの起動に失敗しました",
                    next_action::PREFETCH_START,
                    Some(&format!("{e:#}")),
                );
            }

            if always_on_top {
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE,
                    );
                }
            }

            if initial_files.is_empty() {
                app.update_title();
            } else {
                let result = if initial_files.len() > 1 {
                    app.document.open_multiple(initial_files)
                } else if initial_files[0].is_dir() {
                    app.document.open_folder(&initial_files[0])
                } else {
                    app.document.open(&initial_files[0])
                };
                if let Err(e) = result {
                    app.show_open_error(&e, "ファイルを開けませんでした", next_action::OPEN_RETRY);
                }
                app.process_document_events();
            }
        });
        let menu_handle = state.borrow().menu;
        unsafe {
            let _ = SetMenu(hwnd, Some(menu_handle));
        }

        if visible {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = UpdateWindow(hwnd);
            }
        }

        Ok(state)
    }

    fn get_cache_budget() -> usize {
        let mut mem_info = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        let available = unsafe {
            if GlobalMemoryStatusEx(std::ptr::from_mut(&mut mem_info)).is_ok() {
                mem_info.ullAvailPhys as usize
            } else {
                512 * 1024 * 1024
            }
        };
        available / 2
    }

    fn update_title(&self) {
        let title = if let Some(msg) = self.title_state.message() {
            format!("ぐらびゅ - エラー: {msg}")
        } else if let Some(source) = self.document.current_source() {
            let loading_prefix = if source.is_pending_container() {
                "読み込み中: "
            } else {
                ""
            };
            let display = source.display_path();
            let fl = self.document.file_list();
            let page_info = if let Some(idx) = fl.current_index() {
                format!(" [{}/{}]", idx + 1, fl.len())
            } else {
                String::new()
            };
            // ファイルリスト非表示時もマーク状態を確認できるよう、タイトルへ表示する。
            // 記号は ui::file_list_panel のマーク済み表示と揃える。
            let mark_info = if fl.current().is_some_and(|f| f.marked) {
                " ★"
            } else {
                ""
            };
            let edit_info = if self.document.has_unsaved_edit() {
                " 編集済み"
            } else {
                ""
            };
            let sel_info = if let Some(rect) = self.selection.current_rect() {
                format!(
                    " 選択: ({}, {}) {}×{}",
                    rect.x, rect.y, rect.width, rect.height
                )
            } else {
                String::new()
            };
            let expand_info = if let Some((done, total)) = self.document.expand_progress() {
                format!(" 読込: {done}/{total}")
            } else {
                String::new()
            };
            format!(
                "{loading_prefix}{display}{page_info}{mark_info}{edit_info}{sel_info}{expand_info} - ぐらびゅ"
            )
        } else {
            "ぐらびゅ".to_string()
        };

        let wide = crate::util::to_wide(title.trim_end_matches('\0'));
        let hwnd = self.hwnd;
        self.defer_ui(move || unsafe {
            let _ = SetWindowTextW(hwnd, windows::core::PCWSTR(wide.as_ptr()));
        });
    }

    fn show_error_title(&mut self, summary: &str, next_action: &str, detail: Option<&str>) {
        self.title_state
            .user_error(crate::util::format_error_text(summary, next_action, detail));
        self.update_title();
    }

    fn show_open_error(&mut self, error: &anyhow::Error, summary: &str, next_action: &str) {
        let Some(crate::document::NothingOpened(notices)) = error.downcast_ref() else {
            self.show_error_title(summary, next_action, Some(&format!("{error:#}")));
            return;
        };
        self.title_state.begin_user_operation();
        for notice in notices {
            self.title_state.add_open_error(notice.clone());
        }
        self.record_open_errors();
        self.update_title();
    }

    fn record_open_errors(&mut self) {
        let state = &mut self.title_state;
        let mut summaries = Vec::new();
        let mut actions = Vec::new();
        let mut details = Vec::new();
        for error in &state.open_errors {
            let targets = error.targets.join("、");
            summaries.push(if error.partial {
                format!("{}（{targets}）", error.summary)
            } else {
                format!("{}{}件（{targets}）", error.summary, error.targets.len())
            });
            if !actions.contains(&error.next_action) {
                actions.push(error.next_action);
            }
            if let Some(detail) = &error.detail {
                details.push(detail.as_str());
            }
        }
        let summary = if let [only] = state.open_errors.as_slice()
            && only.targets.len() == 1
        {
            let count = if only.partial { "" } else { "1件の" };
            format!(
                "{}: {count}{}を開けませんでした",
                only.targets[0], only.summary
            )
        } else {
            format!("{}を開けませんでした", summaries.join("、"))
        };
        let mut message = crate::util::format_error_text(
            &summary,
            &actions.join("。"),
            Some(&details.join(" / ")),
        );
        if let Some(other) = &state.other_error {
            message.push_str(" / ");
            message.push_str(other);
        }
        state.notice = TitleNotice::UserError(message);
    }

    fn show_render_error(&mut self, summary: &str, detail: Option<&str>) {
        let message = crate::util::format_error_text(summary, next_action::RENDER_RETRY, detail);
        if self.title_state.render_error(message) {
            self.update_title();
        }
    }

    fn begin_user_operation(&mut self) {
        if self.title_state.begin_user_operation() {
            self.update_title();
        }
    }

    fn take_success<T>(
        &mut self,
        operation: &str,
        next_action: &str,
        result: Result<Option<T>>,
    ) -> Option<T> {
        match result {
            Ok(value) => value,
            Err(e) => {
                self.show_error_title(
                    &format!("{operation}に失敗しました"),
                    next_action,
                    Some(&format!("{e:#}")),
                );
                None
            }
        }
    }

    fn prepare_modal_dialog(&mut self) {
        // ダイアログの表示中はボタンを離した通知が届かないため、選択のドラッグを先に確定する。 (pyfltr: allow-comment)
        self.on_lbutton_up();
        self.cursor_hider.force_show(self.hwnd);
    }

    fn finish_modal_dialog(&mut self) {
        if self.fullscreen.is_fullscreen() && self.cursor_hider.is_enabled() {
            self.cursor_hider.on_mouse_move(self.hwnd);
        }
    }

    fn invalidate(&self) {
        #[cfg(test)]
        self.redraw_request_count
            .set(self.redraw_request_count.get() + 1);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: create_with_visibilityが登録したBox<WindowState>は、メッセージループと
        // 同期コールバックの終了まで生存する。WM_DESTROYで登録を解除する。
        // 共有参照だけを生成し、AppWindowの排他的アクセスはRefCellが管理する。
        let state = unsafe {
            crate::ui::dialog::get_window_data::<WindowState>(hwnd).map(|ptr| ptr.as_ref())
        };
        if let Some(state) = state
            && let Some(result) = state.dispatch(msg, wparam, lparam)
        {
            return result;
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn handle_message(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        let app = self;
        match msg {
            WM_PAINT => {
                app.on_paint();
                return Some(LRESULT(0));
            }
            WM_SIZE => {
                let width = (lparam.0 & 0xFFFF) as u32;
                let height = ((lparam.0 >> 16) & 0xFFFF) as u32;
                app.on_size(width, height);
                return Some(LRESULT(0));
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if wparam.0 as u16 == 0x1B && app.selection.is_dragging() {
                    app.selection.deselect();
                    unsafe {
                        windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture()
                            .unwrap_or_default();
                    }
                    app.invalidate();
                    app.update_title();
                    return Some(LRESULT(0));
                }

                let chord = InputChord::Key {
                    vk: wparam.0 as u16,
                    modifiers: Self::current_modifiers(),
                };
                if let Some(action) = app.key_config.lookup(chord) {
                    app.execute_action(action);
                    return Some(LRESULT(0));
                }
                if msg == WM_SYSKEYDOWN {
                } else {
                    return Some(LRESULT(0));
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                let modifiers = Self::current_modifiers();
                if app.wheel_modifiers != modifiers {
                    app.wheel_remainder = 0;
                    app.wheel_modifiers = modifiers;
                }
                app.wheel_remainder += i32::from(delta);
                let steps = app.wheel_remainder / WHEEL_DELTA as i32;
                app.wheel_remainder %= WHEEL_DELTA as i32;
                if steps == 0 {
                    return Some(LRESULT(0));
                }
                let direction = if steps > 0 {
                    WheelDirection::Up
                } else {
                    WheelDirection::Down
                };
                let chord = InputChord::Wheel {
                    direction,
                    modifiers,
                };
                if let Some(action) = app.key_config.lookup(chord) {
                    app.wheel_steps
                        .extend(std::iter::repeat_n(action, steps.unsigned_abs() as usize));
                }
                return Some(LRESULT(0));
            }
            WM_LBUTTONDOWN => {
                app.on_lbutton_down(lparam);
                return Some(LRESULT(0));
            }
            WM_LBUTTONUP => {
                app.on_lbutton_up();
                return Some(LRESULT(0));
            }
            WM_CAPTURECHANGED => {
                app.finish_selection_drag();
                return Some(LRESULT(0));
            }
            WM_LBUTTONDBLCLK => {
                let chord = InputChord::Mouse {
                    button: MouseButton::LeftDoubleClick,
                };
                if let Some(action) = app.key_config.lookup(chord) {
                    app.execute_action(action);
                }
                return Some(LRESULT(0));
            }
            WM_MBUTTONUP => {
                let chord = InputChord::Mouse {
                    button: MouseButton::MiddleClick,
                };
                if let Some(action) = app.key_config.lookup(chord) {
                    app.execute_action(action);
                }
                return Some(LRESULT(0));
            }
            WM_MOUSEMOVE => {
                if app.fullscreen.is_fullscreen() {
                    app.cursor_hider.on_mouse_move(hwnd);
                }
                app.on_mouse_move(lparam);
                return Some(LRESULT(0));
            }
            WM_SETCURSOR => {
                if app.on_set_cursor() {
                    return Some(LRESULT(1));
                }
            }
            WM_TIMER => {
                if wparam.0 == TIMER_ID_CURSOR_HIDE {
                    app.cursor_hider.on_timer(hwnd);
                    return Some(LRESULT(0));
                }
                if wparam.0 == TIMER_ID_SLIDESHOW {
                    app.on_slideshow_timer();
                    return Some(LRESULT(0));
                }
            }
            WM_INITMENUPOPUP => {
                let popup = HMENU(wparam.0 as *mut _);
                app.update_menu_checks(popup);
            }
            WM_COMMAND => {
                let notify_code = ((wparam.0 as u32) >> 16) & 0xFFFF;
                let control_id = (wparam.0 as u32) & 0xFFFF;
                let control_hwnd = HWND(lparam.0 as *mut _);

                if notify_code == 0 && control_hwnd.0.is_null() {
                    if let Some(action) = menu::menu_id_to_action(control_id as u16) {
                        app.execute_action(action);
                    }
                    return Some(LRESULT(0));
                }

                return Some(LRESULT(0));
            }
            WM_NOTIFY => {
                // SAFETY: WM_NOTIFY の lparam は OS が有効な NMHDR へのポインタを保証する
                let (source, code) = unsafe {
                    let header = &*(lparam.0 as *const NMHDR);
                    (header.hwndFrom, header.code)
                };
                if source == app.file_list_panel.listview_hwnd() {
                    return Some(app.handle_file_list_notify(code, lparam));
                }
                return Some(LRESULT(0));
            }
            WM_DROPFILES => {
                app.on_drop_files(HDROP(wparam.0 as *mut _));
                return Some(LRESULT(0));
            }
            WM_CLOSE => {
                app.action_exit();
                return Some(LRESULT(0));
            }
            WM_ERASEBKGND => {
                return Some(LRESULT(1));
            }
            msg if msg == WM_DOCUMENT_EVENT => {
                app.process_document_events();
                return Some(LRESULT(0));
            }
            _ => {}
        }

        None
    }

    fn on_paint(&mut self) {
        let outcome = self.paint();
        unsafe {
            let _ = ValidateRect(Some(self.hwnd), None);
        }
        self.handle_paint_outcome(outcome);
    }

    fn paint(&mut self) -> Result<DrawOutcome> {
        let sel_rect = self.selection.current_rect();
        self.renderer
            .draw(self.document.current_image(), sel_rect.as_ref())
    }

    fn handle_paint_outcome(&mut self, outcome: Result<DrawOutcome>) {
        match outcome {
            Ok(DrawOutcome::Drawn) => {
                if self.title_state.drawn() {
                    self.update_title();
                }
            }
            Ok(DrawOutcome::TargetLost) => {
                if self.title_state.target_lost() {
                    self.invalidate();
                } else {
                    self.show_render_error("描画を復旧できませんでした", None);
                }
            }
            Err(e) => self.show_render_error("描画に失敗しました", Some(&format!("{e:#}"))),
        }
    }

    pub(super) fn on_dpi_changed(&mut self, new_dpi: u32) {
        self.monospace_font = MonospaceFont::for_dpi(new_dpi);
        let hfont = self.monospace_font.hfont();
        let listview = self.file_list_panel.listview_hwnd();
        self.defer_ui(move || unsafe {
            let _ = SendMessageW(
                listview,
                WM_SETFONT,
                Some(WPARAM(hfont.0 as usize)),
                Some(LPARAM(1)),
            );
        });
        let (width, height) = crate::ui::window::get_client_size(self.hwnd);
        self.on_size(width, height);
    }

    pub(super) fn on_size(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.file_list_panel.fit_to_parent(width);
            let panel = self.file_list_panel.clone();
            self.defer_ui(move || panel.resize(height as i32));

            if let Err(e) = self.renderer.resize(width, height) {
                self.show_render_error("描画領域のリサイズに失敗しました", Some(&format!("{e:#}")));
            }

            self.renderer
                .set_draw_offset(self.file_list_panel.panel_width() as f32);

            self.invalidate();
        }
    }

    fn execute_wheel_step(&mut self, action: Action) {
        self.execute_action(action);
        let hwnd = self.hwnd;
        self.defer_ui(move || unsafe {
            let _ = UpdateWindow(hwnd);
        });
    }

    fn execute_action(&mut self, action: Action) {
        self.begin_user_operation();

        if self.slideshow_active
            && !matches!(
                action,
                Action::SlideshowToggle | Action::SlideshowFaster | Action::SlideshowSlower
            )
        {
            self.stop_slideshow();
        }

        match action {
            Action::NavigateBack => self.navigate_with_guard(Navigation::Relative(-1)),
            Action::NavigateForward => self.navigate_with_guard(Navigation::Relative(1)),
            Action::Navigate5Back => self.navigate_with_guard(Navigation::Relative(-5)),
            Action::Navigate5Forward => self.navigate_with_guard(Navigation::Relative(5)),
            Action::Navigate50Back => self.navigate_with_guard(Navigation::Relative(-50)),
            Action::Navigate50Forward => self.navigate_with_guard(Navigation::Relative(50)),
            Action::NavigateFirst => self.navigate_with_guard(Navigation::To(0)),
            Action::NavigateLast => self.navigate_with_guard(Navigation::Last),

            Action::DisplayAutoShrink => self.action_display_auto_shrink(),
            Action::DisplayAutoFit => self.action_display_auto_fit(),
            Action::ZoomIn => self.action_zoom_in(),
            Action::ZoomOut => self.action_zoom_out(),
            Action::ZoomReset => self.action_zoom_reset(),
            Action::ToggleMargin => self.action_toggle_margin(),
            Action::CycleAlphaBackground => self.action_cycle_alpha_background(),

            Action::ToggleFullscreen => self.toggle_fullscreen(),
            Action::Minimize => self.action_minimize(),
            Action::ToggleMaximize => self.action_toggle_maximize(),
            Action::ToggleAlwaysOnTop => self.toggle_always_on_top(),
            Action::ToggleCursorHide => self.action_toggle_cursor_hide(),

            Action::MarkSet => self.action_mark_set(),
            Action::MarkUnset => self.action_mark_unset(),
            Action::MarkInvertAll => self.action_mark_invert_all(),
            Action::MarkInvertToHere => self.action_mark_invert_to_here(),
            Action::NavigatePrevMark => self.navigate_with_guard(Navigation::PrevMark),
            Action::NavigateNextMark => self.navigate_with_guard(Navigation::NextMark),
            Action::RemoveFromList => self.action_remove_from_list(),
            Action::MarkedRemoveFromList => self.action_marked_remove_from_list(),

            Action::NavigatePrevFolder => self.navigate_with_guard(Navigation::PrevFolder),
            Action::NavigateNextFolder => self.navigate_with_guard(Navigation::NextFolder),

            Action::OpenFile => self.action_open_file(),
            Action::OpenFolder => self.action_open_folder(),
            Action::DeleteFile => self.action_delete_file(),
            Action::MoveFile => self.action_move_file(),
            Action::CopyFile => self.action_copy_file(),
            Action::MarkedDelete => self.action_marked_delete(),
            Action::MarkedMove => self.action_marked_move(),
            Action::MarkedCopy => self.action_marked_copy(),
            Action::Reload => self.action_reload(),

            Action::CopyImage => self.action_copy_image(),
            Action::CopyFileName => self.action_copy_file_name(),
            Action::MarkedCopyNames => self.action_marked_copy_names(),
            Action::PasteImage => self.action_paste_image(),

            Action::ExportJpg => self.export_image(ExportFormat::Jpg),
            Action::ExportBmp => self.export_image(ExportFormat::Bmp),
            Action::ExportPng => self.export_image(ExportFormat::Png),

            Action::NewWindow => self.action_new_window(),
            Action::CloseAll => self.action_close_all(),
            Action::OpenContainingFolder => self.action_open_containing_folder(),
            Action::OpenExeFolder => self.action_open_exe_folder(),
            Action::OpenBookmarkFolder => self.action_open_bookmark_folder(),
            Action::OpenSpiFolder => self.action_open_spi_folder(),
            Action::OpenTempFolder => self.action_open_temp_folder(),
            Action::ShowImageInfo => self.show_image_info(),

            Action::DeselectSelection => self.action_deselect_selection(),
            Action::Crop => self.action_crop(),
            Action::RotateArbitrary => self.action_rotate_arbitrary(),
            Action::Resize => self.action_resize(),

            Action::PFilterToggle => self.action_p_filter_toggle(),

            Action::BookmarkSave => self.action_bookmark_save(),
            Action::BookmarkLoad => self.action_bookmark_load(),
            Action::NavigateToPage => self.action_navigate_to_page(),

            Action::SortNavigateBack => self.navigate_with_guard(Navigation::SortedBack),
            Action::SortNavigateForward => self.navigate_with_guard(Navigation::SortedForward),

            Action::ShuffleAll => self.action_shuffle_all(),
            Action::ShuffleGroups => self.action_shuffle_groups(),

            Action::ToggleMenuBar => self.action_toggle_menu_bar(),

            Action::ToggleFileList => self.action_toggle_file_list(),

            Action::ShowHelp => self.show_help(),

            Action::CheckUpdate => self.check_for_update(),

            Action::OpenHomepage => self.action_open_homepage(),

            Action::RegisterShell => self.action_register_shell(),
            Action::UnregisterShell => self.action_unregister_shell(),

            Action::SlideshowToggle => self.toggle_slideshow(),
            Action::SlideshowFaster => self.adjust_slideshow_interval(-500),
            Action::SlideshowSlower => self.adjust_slideshow_interval(500),

            Action::Exit => self.action_exit(),
            _ => self.action_filter_for_action(action),
        }
    }
}

#[cfg(test)]
mod title_state_tests {
    use super::{MAX_RENDER_RECOVERY_ATTEMPTS, TitleNotice, TitleState};
    use std::mem::discriminant;

    #[test]
    fn title_notice_operation_sequences_follow_legal_edges() {
        for sequence in 0..5_u32.pow(6) {
            let mut state = TitleState::default();
            let mut operations = sequence;
            let mut consecutive_losses = 0;
            for _ in 0..6 {
                let before = discriminant(&state.notice);
                let old_user_error = match &state.notice {
                    TitleNotice::UserError(message) => Some(message.clone()),
                    _ => None,
                };
                let operation = operations % 5;
                operations /= 5;
                match operation {
                    0 => {
                        state.begin_user_operation();
                    }
                    1 => state.user_error("操作に失敗".into()),
                    2 => {
                        state.render_error("描画に失敗".into());
                    }
                    3 => {
                        state.drawn();
                        consecutive_losses = 0;
                    }
                    _ => {
                        consecutive_losses += 1;
                        let recovered = state.target_lost();
                        assert_eq!(
                            recovered,
                            consecutive_losses <= MAX_RENDER_RECOVERY_ATTEMPTS,
                            "sequence={sequence}"
                        );
                        if !recovered {
                            state.render_error("描画回復の上限".into());
                        }
                    }
                }

                let after = discriminant(&state.notice);
                let none = discriminant(&TitleNotice::None);
                let user = discriminant(&TitleNotice::UserError(String::new()));
                let render = discriminant(&TitleNotice::RenderError(String::new()));
                let legal_edges = [
                    (none, user),
                    (none, render),
                    (user, none),
                    (render, none),
                    (render, user),
                ];
                assert!(before == after || legal_edges.contains(&(before, after)));

                if let Some(message) = old_user_error
                    && !matches!(operation, 0 | 1)
                {
                    assert_eq!(state.notice, TitleNotice::UserError(message));
                }
                if operation == 3 {
                    assert_ne!(after, render);
                    assert_eq!(state.recovery_attempts, 0);
                }
                if operation == 0 {
                    assert_eq!(after, none);
                }
                if operation == 4 && consecutive_losses > MAX_RENDER_RECOVERY_ATTEMPTS {
                    assert!(after == render || after == user);
                }
            }
        }
    }
}
