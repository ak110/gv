use std::rc::Rc;
use std::sync::OnceLock;

use anyhow::{Context as _, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_BTNFACE, HBRUSH, HFONT, UpdateWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

use super::font::{MonospaceFont, UiFont};
use crate::util::to_wide;

const CLASS_NAME: &str = "gv_form_dialog";
pub(crate) const ID_EDIT_BASE: i32 = 0x600;
pub(crate) const CANCEL_LABEL: &str = "キャンセル";
pub(crate) const CONFIRM_ID: i32 = 1;
pub(crate) const CANCEL_ID: i32 = 2;
const EM_SETSEL: u32 = 0x00B1;
const MARGIN_DIP: i32 = 12;
const BUTTON_WIDTH_DIP: i32 = 104;
const BUTTON_HEIGHT_DIP: i32 = 28;
const BUTTON_GAP_DIP: i32 = 8;
const LABEL_HEIGHT_DIP: i32 = 20;
const EDIT_HEIGHT_DIP: i32 = 24;
const FIELD_GAP_DIP: i32 = 4;
const DIALOG_STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0);
static REGISTERED: OnceLock<std::result::Result<(), String>> = OnceLock::new();

pub(super) type ControlRect = (i32, i32, i32, i32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DialogFont {
    Standard,
    Monospace,
}

enum OwnedDialogFont {
    Standard(UiFont),
    Monospace(MonospaceFont),
}

impl OwnedDialogFont {
    fn create(kind: DialogFont, dpi: u32) -> Self {
        match kind {
            DialogFont::Standard => Self::Standard(UiFont::for_dpi(dpi)),
            DialogFont::Monospace => Self::Monospace(MonospaceFont::for_dpi(dpi)),
        }
    }

    fn hfont(&self) -> HFONT {
        match self {
            Self::Standard(font) => font.hfont(),
            Self::Monospace(font) => font.hfont(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DialogMetrics {
    pub(super) dpi: u32,
}

impl DialogMetrics {
    pub(super) fn for_dpi(dpi: u32) -> Self {
        Self {
            dpi: if dpi == 0 { 96 } else { dpi },
        }
    }

    pub(super) fn for_window(hwnd: HWND) -> Self {
        let dpi = if hwnd.is_invalid() {
            96
        } else {
            unsafe { GetDpiForWindow(hwnd) }
        };
        Self::for_dpi(dpi)
    }

    pub(super) fn scale(self, dip: i32) -> i32 {
        (dip as f32 * self.dpi as f32 / 96.0).round() as i32
    }

    pub(super) fn margin(self) -> i32 {
        self.scale(MARGIN_DIP)
    }

    pub(super) fn button_width(self) -> i32 {
        self.scale(BUTTON_WIDTH_DIP)
    }

    pub(super) fn button_height(self) -> i32 {
        self.scale(BUTTON_HEIGHT_DIP)
    }

    pub(super) fn button_gap(self) -> i32 {
        self.scale(BUTTON_GAP_DIP)
    }

    pub(super) fn label_height(self) -> i32 {
        self.scale(LABEL_HEIGHT_DIP)
    }

    pub(super) fn edit_height(self) -> i32 {
        self.scale(EDIT_HEIGHT_DIP)
    }

    pub(super) fn field_height(self) -> i32 {
        self.label_height() + self.edit_height() + self.scale(FIELD_GAP_DIP)
    }

    pub(super) fn window_size_for_client(
        self,
        client_width: i32,
        client_height: i32,
    ) -> (i32, i32) {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: client_width,
            bottom: client_height,
        };
        let adjusted = unsafe {
            AdjustWindowRectExForDpi(
                std::ptr::from_mut(&mut rect),
                DIALOG_STYLE,
                false,
                WINDOW_EX_STYLE::default(),
                self.dpi,
            )
            .is_ok()
        };
        if adjusted {
            (rect.right - rect.left, rect.bottom - rect.top)
        } else {
            (client_width, client_height)
        }
    }

    pub(super) fn button_rects(self, client_width: i32, y: i32) -> (ControlRect, ControlRect) {
        let w = self.button_width();
        let h = self.button_height();
        let gap = self.button_gap();
        let x = (client_width - w * 2 - gap) / 2;
        ((x, y, w, h), (x + w + gap, y, w, h))
    }
}

pub(super) struct DialogContext {
    hwnd: HWND,
    metrics: DialogMetrics,
    font: HFONT,
}

impl DialogContext {
    pub(super) fn metrics(&self) -> DialogMetrics {
        self.metrics
    }

    pub(super) fn client_size(&self) -> Result<(i32, i32)> {
        client_size(self.hwnd)
    }

    pub(super) fn create_control(
        &self,
        class: &str,
        text: &str,
        style: WINDOW_STYLE,
        ex_style: WINDOW_EX_STYLE,
        id: i32,
        rect: (i32, i32, i32, i32),
    ) -> Result<HWND> {
        let control = create_control(self.hwnd, class, text, style, ex_style, id, rect)?;
        if !self.font.is_invalid() {
            unsafe {
                SendMessageW(
                    control,
                    WM_SETFONT,
                    Some(WPARAM(self.font.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
        }
        Ok(control)
    }

    pub(super) fn create_action_buttons(
        &self,
        client_width: i32,
        y: i32,
        confirm_label: &str,
        default_id: i32,
    ) -> Result<()> {
        let button_style = |id| {
            let kind = if id == default_id {
                BS_DEFPUSHBUTTON
            } else {
                BS_PUSHBUTTON
            };
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(kind as u32)
        };
        let (confirm_rect, cancel_rect) = self.metrics.button_rects(client_width, y);
        self.create_control(
            "BUTTON",
            confirm_label,
            button_style(CONFIRM_ID),
            WINDOW_EX_STYLE::default(),
            CONFIRM_ID,
            confirm_rect,
        )?;
        self.create_control(
            "BUTTON",
            CANCEL_LABEL,
            button_style(CANCEL_ID),
            WINDOW_EX_STYLE::default(),
            CANCEL_ID,
            cancel_rect,
        )?;
        Ok(())
    }
}

struct DialogData {
    on_confirm: Rc<dyn Fn(HWND) -> bool>,
    closed: bool,
    focused: HWND,
}

/// GWLP_USERDATAから型付きポインタを取得する。
///
/// # Safety
/// USERDATAがnullでなければ、生存するTを指す型付きポインタであること。
/// この関数は参照を生成しない。参照へ変換する側が、生存期間と共有・排他の条件を守ること。
pub unsafe fn get_window_data<T>(hwnd: HWND) -> Option<std::ptr::NonNull<T>> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut T;
    std::ptr::NonNull::new(ptr)
}

struct DialogWindow(HWND);

impl Drop for DialogWindow {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.0, GWLP_USERDATA, 0);
            if IsWindow(Some(self.0)).as_bool() {
                let _ = DestroyWindow(self.0);
            }
        }
    }
}

pub(super) fn show_dialog(
    parent: HWND,
    title: &str,
    metrics: DialogMetrics,
    (client_width, client_height): (i32, i32),
    font_kind: DialogFont,
    create_content: impl FnOnce(&DialogContext) -> Result<()>,
    on_confirm: impl Fn(HWND) -> bool + 'static,
) -> Result<()> {
    REGISTERED
        .get_or_init(|| register_class().map_err(|e| format!("{e:#}")))
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut data = Box::new(DialogData {
        on_confirm: Rc::new(on_confirm),
        closed: false,
        focused: HWND::default(),
    });
    let (width, height) = metrics.window_size_for_client(client_width, client_height);
    let (x, y) = super::center_on_parent(parent, width, height);
    let class = to_wide(CLASS_NAME);
    let title = to_wide(title);
    // SAFETY: dataのBoxはウィンドウ破棄まで生存する。WM_CREATEへ同じ型のポインタを渡し、
    // 処理中はdataへのRust参照を保持しない。文字列のバッファは同期呼出の終了まで生存する。
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            DIALOG_STYLE,
            x,
            y,
            width,
            height,
            Some(parent),
            None,
            Some(GetModuleHandleW(None)?.into()),
            Some(std::ptr::from_mut(&mut *data).cast()),
        )
    }
    .context("ダイアログの作成に失敗しました")?;
    let window = DialogWindow(hwnd);
    let font = OwnedDialogFont::create(font_kind, metrics.dpi);
    let ctx = DialogContext {
        hwnd,
        metrics,
        font: font.hfont(),
    };
    create_content(&ctx)?;
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        if let Ok(edit) = GetDlgItem(Some(hwnd), ID_EDIT_BASE) {
            select_edit(edit);
        } else if let Some(button) = default_button(hwnd) {
            let _ = SetFocus(Some(button));
        }
    }
    #[cfg(test)]
    TEST_DRIVER.with(|driver| {
        let callback = driver.borrow_mut().take();
        if let Some(callback) = callback {
            callback(hwnd);
        }
    });
    // SAFETY: Box内のclosedはループとウィンドウ破棄の完了まで生存する。
    // コールバックが変更する間はdataを借用しない。
    unsafe {
        run_modal_loop(parent, hwnd, &raw const data.closed);
    }
    drop(window);
    drop(font);
    Ok(())
}

fn default_button(hwnd: HWND) -> Option<HWND> {
    const BS_TYPEMASK: i32 = 0xF;
    [1, 2]
        .into_iter()
        .filter_map(|id| unsafe { GetDlgItem(Some(hwnd), id) }.ok())
        .find(|&button| {
            let style = unsafe { GetWindowLongW(button, GWL_STYLE) };
            style & BS_TYPEMASK == BS_DEFPUSHBUTTON
        })
}

fn register_class() -> Result<()> {
    let class = to_wide(CLASS_NAME);
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(dialog_wnd_proc),
            hInstance: GetModuleHandleW(None)?.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as *mut _),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        if RegisterClassExW(std::ptr::from_ref(&wc)) == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
    }
    Ok(())
}

fn create_control(
    hwnd: HWND,
    class: &str,
    text: &str,
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    id: i32,
    rect: (i32, i32, i32, i32),
) -> Result<HWND> {
    let class = to_wide(class);
    let text = to_wide(text);
    let (x, y, width, height) = rect;
    // SAFETY: NUL終端のクラス名とテキストは同期呼出が戻るまで生存する。
    Ok(unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR(class.as_ptr()),
            PCWSTR(text.as_ptr()),
            style,
            x,
            y,
            width,
            height,
            Some(hwnd),
            (id != 0).then_some(HMENU(id as usize as *mut _)),
            None,
            None,
        )
    }?)
}

fn client_size(hwnd: HWND) -> Result<(i32, i32)> {
    let mut rect = RECT::default();
    unsafe {
        GetClientRect(hwnd, std::ptr::from_mut(&mut rect))?;
    }
    Ok((rect.right - rect.left, rect.bottom - rect.top))
}

pub(super) fn select_edit(edit: HWND) {
    unsafe {
        let _ = SetFocus(Some(edit));
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
    }
}

unsafe extern "system" fn dialog_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        // SAFETY: WindowsがWM_CREATEへ渡すCREATESTRUCTWはこの呼出中に有効。
        // lpCreateParamsはshow_dialogでBoxのDialogDataへのポインタとして渡した。
        unsafe {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return LRESULT(0);
    }
    if msg == WM_ACTIVATE {
        // 標準の処理はフォーカスを本体へ移し、Enterが既定でないボタンを押すため、離れる前の部品へ戻す。 (pyfltr: allow-comment)
        let focused = unsafe { GetFocus() };
        // SAFETY: 非nullのUSERDATAは生存するDialogDataを指す。SetFocusによる再入の前に参照の使用を終える。 (pyfltr: allow-comment)
        if let Some(data) =
            unsafe { get_window_data::<DialogData>(hwnd).map(|mut ptr| ptr.as_mut()) }
        {
            if wparam.0 as u32 & 0xFFFF == WA_INACTIVE {
                if unsafe { IsChild(hwnd, focused) }.as_bool() {
                    data.focused = focused;
                }
            } else if !data.focused.is_invalid() {
                let focused = data.focused;
                unsafe {
                    let _ = SetFocus(Some(focused));
                }
                return LRESULT(0);
            }
        }
    }
    if msg == WM_CLOSE || (msg == WM_COMMAND && matches!(wparam.0 & 0xFFFF, 1 | 2)) {
        // SAFETY: このクラスのUSERDATAは生存するDialogData。参照から値を取り出した後、
        // SendMessage等によるメッセージ再入の前に参照の使用を終える。
        let Some(data) =
            (unsafe { get_window_data::<DialogData>(hwnd).map(|mut ptr| ptr.as_mut()) })
        else {
            return LRESULT(0);
        };
        if msg == WM_CLOSE || wparam.0 & 0xFFFF == 2 {
            data.closed = true;
            return LRESULT(0);
        }
        let on_confirm = Rc::clone(&data.on_confirm);
        if on_confirm(hwnd) {
            // SAFETY: 非nullのUSERDATAは生存するDialogDataを指し、再入の終了後にだけ排他的に参照する。
            if let Some(data) =
                unsafe { get_window_data::<DialogData>(hwnd).map(|mut ptr| ptr.as_mut()) }
            {
                data.closed = true;
            }
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// # Safety
/// hwndとparentは有効なウィンドウで、closedはループ終了まで生存する値を指すこと。
pub unsafe fn run_modal_loop(parent: HWND, hwnd: HWND, closed: *const bool) {
    // SAFETY: closedの生存期間は呼出側の契約。参照を保持せず、メッセージ処理の間に読み取る。
    unsafe {
        let was_disabled = EnableWindow(parent, false);
        let mut msg = MSG::default();
        loop {
            if *closed {
                break;
            }
            let ret = GetMessageW(std::ptr::from_mut(&mut msg), None, 0, 0);
            if ret.0 <= 0 {
                if ret.0 == 0 {
                    PostQuitMessage(msg.wParam.0 as i32);
                }
                break;
            }
            if !IsDialogMessageW(hwnd, std::ptr::from_ref(&msg)).as_bool() {
                let _ = TranslateMessage(std::ptr::from_ref(&msg));
                DispatchMessageW(std::ptr::from_ref(&msg));
            }
        }
        if !was_disabled.as_bool() {
            let _ = EnableWindow(parent, true);
        }
        let _ = SetForegroundWindow(parent);
    }
}

#[cfg(test)]
type TestDriver = Box<dyn FnOnce(HWND)>;
#[cfg(test)]
thread_local! { static TEST_DRIVER: std::cell::RefCell<Option<TestDriver>> = const { std::cell::RefCell::new(None) }; }

#[cfg(test)]
pub(crate) fn with_test_driver<T>(
    driver: impl FnOnce(HWND) + 'static,
    action: impl FnOnce() -> T,
) -> T {
    struct ResetDriver;
    impl Drop for ResetDriver {
        fn drop(&mut self) {
            TEST_DRIVER.with(|driver| {
                driver.borrow_mut().take();
            });
        }
    }
    TEST_DRIVER.with(|slot| {
        assert!(slot.borrow_mut().replace(Box::new(driver)).is_none());
    });
    let _reset = ResetDriver;
    action()
}

#[cfg(test)]
pub(crate) fn assert_dialog_unconfirmed(hwnd: HWND) {
    // SAFETY: テストドライバーはshow_dialogのBoxが生存する間に同期実行する。
    // メッセージ送信の完了後だけ状態を読み、参照を保持しない。
    let data = unsafe { get_window_data::<DialogData>(hwnd).map(|ptr| ptr.as_ref()) }
        .expect("dialog data");
    assert!(!data.closed);
    assert!(unsafe { IsWindow(Some(hwnd)) }.as_bool());
}

#[cfg(test)]
pub(crate) fn submit_test_value(hwnd: HWND, index: i32, text: &str) {
    let text = to_wide(text);
    unsafe {
        let edit = GetDlgItem(Some(hwnd), ID_EDIT_BASE + index).expect("edit control");
        SetWindowTextW(edit, PCWSTR(text.as_ptr())).expect("set input");
        SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(1)), Some(LPARAM(0)));
    }
}

#[cfg(test)]
pub(crate) fn cancel_test_dialog(hwnd: HWND) {
    unsafe {
        SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(2)), Some(LPARAM(0)));
    }
}

#[cfg(test)]
pub(crate) fn confirm_test_dialog(hwnd: HWND) {
    unsafe {
        SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(1)), Some(LPARAM(0)));
    }
}

#[cfg(test)]
pub(crate) fn close_test_dialog(hwnd: HWND) {
    unsafe {
        SendMessageW(hwnd, WM_CLOSE, None, None);
    }
}

#[cfg(test)]
pub(crate) fn assert_button_text(hwnd: HWND, id: i32, expected: &str) {
    let mut text = [0u16; 64];
    let len = unsafe {
        let button = GetDlgItem(Some(hwnd), id).expect("button control");
        GetWindowTextW(button, &mut text)
    };
    assert_eq!(
        String::from_utf16_lossy(&text[..len.max(0) as usize]),
        expected
    );
}

#[cfg(test)]
pub(crate) fn assert_test_input_selected(hwnd: HWND, index: i32, expected_len: u32) {
    let (mut start, mut end) = (0u32, 0u32);
    // SAFETY: EM_GETSELへ渡すstartとendは同期呼出が完了するまで生存するu32。
    unsafe {
        let edit = GetDlgItem(Some(hwnd), ID_EDIT_BASE + index).expect("edit control");
        assert_eq!(
            windows::Win32::UI::Input::KeyboardAndMouse::GetFocus(),
            edit
        );
        SendMessageW(
            edit,
            0x00B0,
            Some(WPARAM(std::ptr::from_mut(&mut start) as usize)),
            Some(LPARAM(std::ptr::from_mut(&mut end) as isize)),
        );
    }
    assert_eq!((start, end), (0, expected_len));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_and_button_rects_scale_proportionally_without_overlap() {
        let m100 = DialogMetrics::for_dpi(96);
        for (dpi, factor) in [(96u32, 1.0f32), (144, 1.5), (192, 2.0)] {
            let m = DialogMetrics::for_dpi(dpi);
            assert_eq!(m.margin(), (m100.margin() as f32 * factor).round() as i32);
            assert_eq!(
                m.button_width(),
                (m100.button_width() as f32 * factor).round() as i32
            );
            assert_eq!(
                m.button_height(),
                (m100.button_height() as f32 * factor).round() as i32
            );
            let client_w = m.scale(344);
            let (confirm, cancel) = m.button_rects(client_w, m.scale(100));
            assert!(confirm.0 >= m.margin());
            assert!(confirm.0 + confirm.2 + m.button_gap() == cancel.0);
            assert!(cancel.0 + cancel.2 <= client_w - m.margin());
        }
    }
}
