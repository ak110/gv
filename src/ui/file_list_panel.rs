use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetDC, HGDIOBJ, InvalidateRect, ReleaseDC, SelectObject};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::file_info::FileInfo;
use crate::util::{shorten_middle, text_width};

pub const FILE_LIST_CONTROL_ID: u16 = 0x100;

const DEFAULT_WIDTH_DIP: i32 = 250;

/// ListViewが列の左右に空ける余白（100%表示時の画素数、Common Controls v6の左右余白と選択枠を含む）。文字がこれを除いた幅を超えると、末尾が省略される。 (pyfltr: allow-comment)
const COLUMN_PADDING_DIP: i32 = 16;

const SUBCLASS_ID: usize = 1;

fn scale_for_dpi(dip: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { 96 } else { dpi };
    (dip as f32 * dpi as f32 / 96.0).round().max(1.0) as i32
}

#[derive(Clone)]
pub struct FileListPanel {
    listview: HWND,
    requested_visible: bool,
    visible: bool,
    width: i32,
    column_width: i32,
}

impl FileListPanel {
    pub fn create(parent: HWND) -> Self {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: u32::try_from(std::mem::size_of::<INITCOMMONCONTROLSEX>()).unwrap_or(0),
            dwICC: ICC_LISTVIEW_CLASSES,
        };
        unsafe {
            let _ = InitCommonControlsEx(&raw const icc);
        }

        let initial_dpi = unsafe { GetDpiForWindow(parent) };
        let initial_width = scale_for_dpi(DEFAULT_WIDTH_DIP, initial_dpi);
        let initial_col_width = (initial_width - scale_for_dpi(24, initial_dpi)).max(1);

        let listview = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("SysListView32"),
                None,
                WINDOW_STYLE(
                    WS_CHILD.0
                        | WS_VSCROLL.0
                        | WS_BORDER.0
                        | LVS_REPORT
                        | LVS_OWNERDATA
                        | LVS_SINGLESEL
                        | LVS_NOCOLUMNHEADER
                        | LVS_SHOWSELALWAYS,
                ),
                0,
                0,
                initial_width,
                600,
                Some(parent),
                Some(HMENU(FILE_LIST_CONTROL_ID as *mut _)),
                None,
                None,
            )
            .unwrap_or_default()
        };

        let ex_style: u32 = LVS_EX_DOUBLEBUFFER | LVS_EX_FULLROWSELECT;
        unsafe {
            SendMessageW(
                listview,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(ex_style as usize)),
                Some(LPARAM(ex_style as isize)),
            );
        }

        let mut col = LVCOLUMNW {
            mask: LVCOLUMNW_MASK(LVCF_WIDTH.0 | LVCF_FMT.0),
            fmt: LVCOLUMNW_FORMAT(LVCFMT_LEFT.0),
            cx: initial_col_width,
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                listview,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(0)),
                Some(LPARAM(std::ptr::from_mut(&mut col) as isize)),
            );
        }

        unsafe {
            let _ = SetWindowSubclass(
                listview,
                Some(listview_subclass_proc),
                SUBCLASS_ID,
                parent.0 as usize,
            );
        }

        Self {
            listview,
            requested_visible: false,
            visible: false,
            width: initial_width,
            column_width: initial_col_width,
        }
    }

    pub fn toggle(&mut self, fullscreen: bool) {
        self.requested_visible = !self.requested_visible;
        self.sync_visibility(fullscreen);
    }

    pub fn sync_visibility(&mut self, fullscreen: bool) {
        self.visible = self.requested_visible && !fullscreen;
    }

    pub fn apply_visibility(&self) {
        let cmd = if self.visible { SW_SHOW } else { SW_HIDE };
        unsafe {
            let _ = ShowWindow(self.listview, cmd);
        }
    }

    pub fn fit_to_parent(&mut self, parent_width: u32) {
        let dpi = unsafe { GetDpiForWindow(self.listview) };
        let dpi = if dpi == 0 { 96 } else { dpi };
        let max_width = scale_for_dpi(DEFAULT_WIDTH_DIP, dpi);
        self.width = (parent_width / 2).min(max_width as u32) as i32;
        let scrollbar = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) };
        let border = unsafe { GetSystemMetricsForDpi(SM_CXBORDER, dpi) };
        self.column_width = (self.width - scrollbar - 2 * border).max(1);
    }

    pub fn panel_width(&self) -> i32 {
        if self.visible { self.width } else { 0 }
    }

    pub fn resize(&self, parent_height: i32) {
        if self.visible {
            unsafe {
                let _ = MoveWindow(self.listview, 0, 0, self.width, parent_height, true);
                SendMessageW(
                    self.listview,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(0)),
                    Some(LPARAM(self.column_width as isize)),
                );
            }
        }
    }

    pub fn update(&self, count: usize) {
        unsafe {
            // LVSICF_NOINVALIDATEALL: 可視範囲外は再描画しない
            // LVSICF_NOSCROLL: スクロール位置を維持
            // LVSICF_NOINVALIDATEALL=0x1, LVSICF_NOSCROLL=0x2
            const FLAGS: isize = 0x1 | 0x2;
            SendMessageW(
                self.listview,
                LVM_SETITEMCOUNT,
                Some(WPARAM(count)),
                Some(LPARAM(FLAGS)),
            );
            let _ = InvalidateRect(Some(self.listview), None, true);
        }
    }

    pub fn update_item(&self, index: usize) {
        let i = i32::try_from(index).unwrap_or(i32::MAX);
        unsafe {
            SendMessageW(
                self.listview,
                LVM_REDRAWITEMS,
                Some(WPARAM(i as usize)),
                Some(LPARAM(i as isize)),
            );
        }
    }

    pub fn format_label(&self, files: &[FileInfo], index: usize, unsaved: bool) -> String {
        let dpi = unsafe { GetDpiForWindow(self.listview) };
        self.format_label_for_dpi(files, index, unsaved, dpi)
    }

    fn format_label_for_dpi(
        &self,
        files: &[FileInfo],
        index: usize,
        unsaved: bool,
        dpi: u32,
    ) -> String {
        let info = &files[index];
        let neighbors: Vec<&str> = [index.checked_sub(1), index.checked_add(1)]
            .into_iter()
            .flatten()
            .filter_map(|at| files.get(at))
            .map(|neighbor| neighbor.file_name.as_str())
            .collect();
        let mark = if info.marked { "\u{2605}" } else { "\u{3000}" };
        let unsaved_mark = if unsaved { "\u{FF0A}" } else { "" };
        let marks = format!("{mark} {unsaved_mark}");
        // SAFETY: fontはListViewが所有する描画用フォントで、dcはReleaseDCまで有効である。
        let name = unsafe {
            let dc = GetDC(Some(self.listview));
            let font = SendMessageW(self.listview, WM_GETFONT, None, None);
            let previous = SelectObject(dc, HGDIOBJ(font.0 as *mut _));
            let padding = scale_for_dpi(COLUMN_PADDING_DIP, dpi);
            let limit = self.column_width - padding - text_width(dc, &marks);
            let name = shorten_middle(dc, &info.file_name, &neighbors, limit);
            SelectObject(dc, previous);
            ReleaseDC(Some(self.listview), dc);
            name
        };
        format!("{marks}{name}")
    }

    pub fn set_selection(&self, index: usize) {
        let i = i32::try_from(index).unwrap_or(i32::MAX);
        let sel_focus = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        unsafe {
            let current = SendMessageW(
                self.listview,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
            .0;
            if current == i as isize {
                return;
            }

            let mut clear = LVITEMW {
                stateMask: sel_focus,
                state: LIST_VIEW_ITEM_STATE_FLAGS(0),
                ..Default::default()
            };
            SendMessageW(
                self.listview,
                LVM_SETITEMSTATE,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(std::ptr::from_mut(&mut clear) as isize)),
            );

            let mut item = LVITEMW {
                stateMask: sel_focus,
                state: sel_focus,
                ..Default::default()
            };
            SendMessageW(
                self.listview,
                LVM_SETITEMSTATE,
                Some(WPARAM(i as usize)),
                Some(LPARAM(std::ptr::from_mut(&mut item) as isize)),
            );

            let visible_count = SendMessageW(self.listview, LVM_GETCOUNTPERPAGE, None, None).0;
            let total = SendMessageW(self.listview, LVM_GETITEMCOUNT, None, None).0;
            if total <= 0 {
                return;
            }
            let margin = (visible_count * 2 / 5).max(0);
            let target = i as isize;
            let high = (target + margin).min(total - 1).max(0);
            let low = (target - margin).max(0);
            SendMessageW(
                self.listview,
                LVM_ENSUREVISIBLE,
                Some(WPARAM(high as usize)),
                Some(LPARAM(0)),
            );
            SendMessageW(
                self.listview,
                LVM_ENSUREVISIBLE,
                Some(WPARAM(low as usize)),
                Some(LPARAM(0)),
            );
        }
    }

    pub fn listview_hwnd(&self) -> HWND {
        self.listview
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn requested_visible(&self) -> bool {
        self.requested_visible
    }
}

unsafe extern "system" fn listview_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    parent_ptr: usize,
) -> LRESULT {
    let parent = HWND(parent_ptr as *mut _);

    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            unsafe {
                let _ = PostMessageW(Some(parent), msg, wparam, lparam);
            }
            return LRESULT(0);
        }
        WM_CHAR => {
            return LRESULT(0);
        }
        _ => {}
    }

    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_info::FileSource;
    use crate::test_helpers::HiddenWindow;
    use crate::ui::font::MonospaceFont;
    use std::path::PathBuf;

    fn make_file_info(name: &str, marked: bool) -> FileInfo {
        FileInfo {
            source: FileSource::File(PathBuf::from(name)),
            file_name: name.to_string(),
            file_size: 0,
            modified: std::time::SystemTime::UNIX_EPOCH,
            marked,
            load_failed: false,
        }
    }

    #[test]
    fn formatted_labels_fit_within_v6_listview_text_area_across_dpi_scales() {
        let host = HiddenWindow::new();
        let mut panel = FileListPanel::create(host.0);
        let names = [
            "short.png",
            "medium_length_sample_image_01.png",
            "very_long_filename_for_dpi_confirm_dialog_wrapping_check_0123456789_日本語の長いファイル名確認用テスト画像_01.png",
            "very_long_filename_for_dpi_confirm_dialog_wrapping_check_0123456789_日本語の長いファイル名確認用テスト画像_02.png",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa_01.png",
        ];

        for dpi in [96_u32, 120, 144, 168, 192] {
            let font = MonospaceFont::for_dpi(dpi);
            unsafe {
                SendMessageW(
                    panel.listview,
                    WM_SETFONT,
                    Some(WPARAM(font.hfont().0 as usize)),
                    Some(LPARAM(0)),
                );
            }
            panel.width = scale_for_dpi(DEFAULT_WIDTH_DIP, dpi);
            let sb = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) };
            let border = unsafe { GetSystemMetricsForDpi(SM_CXBORDER, dpi) } * 2;
            panel.column_width = (panel.width - sb - border).max(1);
            let v6_side_padding = scale_for_dpi(12, dpi);

            for marked in [false, true] {
                let files: Vec<FileInfo> =
                    names.iter().map(|n| make_file_info(n, marked)).collect();
                for unsaved in [false, true] {
                    for idx in 0..files.len() {
                        let label = panel.format_label_for_dpi(&files, idx, unsaved, dpi);
                        let wide = crate::util::to_wide(&label);
                        let drawn_width = unsafe {
                            let dc = GetDC(Some(panel.listview));
                            let prev = SelectObject(dc, HGDIOBJ(font.hfont().0));
                            let w = text_width(dc, &label);
                            SelectObject(dc, prev);
                            ReleaseDC(Some(panel.listview), dc);
                            w
                        };
                        let lv_width = unsafe {
                            SendMessageW(
                                panel.listview,
                                LVM_GETSTRINGWIDTHW,
                                None,
                                Some(LPARAM(wide.as_ptr() as isize)),
                            )
                            .0 as i32
                        };
                        let measured = drawn_width.max(lv_width);
                        assert!(
                            measured + v6_side_padding <= panel.column_width,
                            "dpi={dpi} marked={marked} unsaved={unsaved} idx={idx} label={label:?}: measured={measured} + pad={v6_side_padding} > col={}",
                            panel.column_width
                        );
                    }
                }
            }
        }
    }
}
