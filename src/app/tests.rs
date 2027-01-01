use super::export::{ExportFormat, write_image_to_path};
use super::test_support::TestApp;
use super::*;
use crate::render::layout::DisplayMode;
use crate::shell::file_operations::test_driver::with_selected_path;
use crate::test_helpers::{TempDir, solid_image, write_png};
use std::fs;
use std::path::Path;

#[test]
fn synchronous_paint_and_size_are_deferred_until_borrow_ends() {
    use windows::Win32::Foundation::RECT;

    let app = TestApp::new();
    app.with_app(|state| {
        state
            .document
            .apply_edit(solid_image(20, 20, [10, 20, 30, 255]));
    });
    app.with_app(super::AppWindow::process_document_events);
    app.with_app(|state| state.execute_action(Action::ToggleFileList));
    app.with_app(super::AppWindow::on_paint);
    let hwnd = app.hwnd();
    let listview = app.borrow().file_list_panel.listview_hwnd();
    let before = app.borrow().redraw_request_count.get();
    let mut rect = RECT::default();
    let mut panel_dimensions = || {
        // SAFETY: listviewはTestAppの破棄まで生存し、rectは書き込み可能。
        unsafe { GetWindowRect(listview, &raw mut rect).unwrap() };
        (rect.right - rect.left, rect.bottom - rect.top)
    };
    app.with_app(|state| {
        let before_dimensions = panel_dimensions();
        unsafe {
            SendMessageW(
                hwnd,
                WM_SIZE,
                Some(WPARAM(0)),
                Some(LPARAM((200 << 16) | 0x012c)),
            );
            SendMessageW(
                hwnd,
                WM_SIZE,
                Some(WPARAM(0)),
                Some(LPARAM((240 << 16) | 0x0168)),
            );
        }
        assert_eq!(state.redraw_request_count.get(), before);
        assert_eq!(panel_dimensions(), before_dimensions);
    });
    assert!(app.borrow().redraw_request_count.get() > before);
    assert_eq!(panel_dimensions().1, 240);

    let before_paint = app.borrow().redraw_request_count.get();
    app.with_app(|state| {
        state.renderer.simulate_target_loss_on_next_draw();
        unsafe { SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0))) };
        assert_eq!(state.redraw_request_count.get(), before_paint);
        assert!(state.renderer.target_snapshot().is_some());
    });
    assert!(app.borrow().redraw_request_count.get() > before_paint);
    unsafe { SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0))) };
    assert!(app.borrow().renderer.target_snapshot().is_none());
    unsafe { SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0))) };
    assert!(app.borrow().renderer.target_snapshot().is_some());
    assert!(app.borrow().renderer.last_draw_rect().is_some());
    app.destroy();
}

#[test]
fn modal_reentry_paints_resizes_and_skips_result_after_parent_destroy() {
    use std::cell::Cell;
    use std::rc::Rc;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;

    let dir = TempDir::new("modal_reentry");
    let app = Rc::new(TestApp::new());
    app.with_app(|state| {
        state.pasted_images = file_ops::PastedImageFiles::new(dir.path().to_path_buf());
        state.open_pasted_image(&solid_image(20, 20, [10, 20, 30, 255]));
    });
    app.with_app(|state| state.execute_action(Action::ToggleFileList));
    let hwnd = app.hwnd();
    let listview = app.borrow().file_list_panel.listview_hwnd();
    let run_app = Rc::clone(&app);
    let finished = Rc::new(Cell::new(false));
    let finish_flag = Rc::clone(&finished);
    app.with_app(|state| {
        state.defer_modal(
            move || {
                assert!(run_app.borrow().document.current_image().is_some());
                unsafe {
                    let _ = EnableWindow(hwnd, false);
                    SendMessageW(
                        hwnd,
                        WM_SIZE,
                        Some(WPARAM(0)),
                        Some(LPARAM((190 << 16) | 0x0140)),
                    );
                }
                let mut rect = RECT::default();
                unsafe { GetWindowRect(listview, &raw mut rect).unwrap() };
                assert_eq!(rect.bottom - rect.top, 190);
                run_app.with_app(|state| state.renderer.simulate_target_loss_on_next_draw());
                unsafe { SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0))) };
                assert!(run_app.borrow().renderer.target_snapshot().is_none());
                unsafe {
                    SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
                    let _ = EnableWindow(hwnd, true);
                }
                assert!(run_app.borrow().renderer.target_snapshot().is_some());
                assert!(run_app.borrow().renderer.last_draw_rect().is_some());
                42
            },
            move |_, result| {
                assert_eq!(result, 42);
                finish_flag.set(true);
            },
        );
    });
    assert!(finished.get());

    let pasted = app.borrow().document.current_path().unwrap().to_path_buf();
    assert!(pasted.exists());
    finished.set(false);
    let run_app = Rc::clone(&app);
    let finish_flag = Rc::clone(&finished);
    app.with_app(|state| {
        state.defer_modal(
            move || {
                assert!(run_app.borrow().document.current_image().is_some());
                unsafe {
                    DestroyWindow(hwnd).unwrap();
                    assert!(!IsWindow(Some(hwnd)).as_bool());
                }
            },
            move |_, ()| finish_flag.set(true),
        );
    });
    assert!(!finished.get());
    assert!(!pasted.exists());
}

#[test]
fn document_events_wait_until_chained_modal_finishes() {
    let dir = TempDir::new("modal_chain");
    let path = dir.join("image.png");
    write_png(&path, &solid_image(4, 4, [0, 0, 0, 255]));
    let app = std::rc::Rc::new(TestApp::new());
    app.open_image_file(&path);
    let hwnd = app.hwnd();
    let second_run = std::rc::Rc::new(std::cell::Cell::new(false));
    let (run_app, ran) = (std::rc::Rc::clone(&app), std::rc::Rc::clone(&second_run));
    app.with_app(|state| {
        state.document.reload();
        state.defer_modal(
            move || unsafe {
                SendMessageW(hwnd, WM_DOCUMENT_EVENT, None, None);
            },
            move |state, ()| {
                state.defer_modal(
                    move || {
                        assert!(!run_app.borrow().event_receiver.is_empty());
                        ran.set(true);
                    },
                    |_, ()| {},
                );
            },
        );
    });
    assert!(second_run.get());
    assert!(app.borrow().event_receiver.is_empty());
}

#[test]
fn modal_listview_text_notification_returns_label_within_buffer_limit() {
    use windows::Win32::UI::Controls::{
        LVIF_TEXT, LVITEMW, LVN_GETDISPINFOW, NMHDR, NMLVDISPINFOW,
    };
    use windows::core::PWSTR;

    let dir = TempDir::new("modal_notify");
    let path = dir.join("あいうえお.png");
    write_png(&path, &solid_image(4, 3, [10, 20, 30, 255]));
    let app = TestApp::new();
    app.open_image_file(&path);
    app.with_app(|state| state.execute_action(Action::MarkSet));
    app.with_app(|state| state.execute_action(Action::ToggleFileList));
    let hwnd = app.hwnd();
    let listview = app.borrow().file_list_panel.listview_hwnd();
    app.with_app(|state| {
        state.defer_modal(
            move || {
                let expected: Vec<u16> = "★ あいうえお.png".encode_utf16().collect();
                for capacity in [0usize, 1, 6, 64] {
                    let mut buffer = [0xFFFFu16; 64];
                    let mut info = NMLVDISPINFOW {
                        hdr: NMHDR {
                            hwndFrom: listview,
                            idFrom: usize::from(crate::ui::file_list_panel::FILE_LIST_CONTROL_ID),
                            code: LVN_GETDISPINFOW,
                        },
                        item: LVITEMW {
                            mask: LVIF_TEXT,
                            iItem: 0,
                            pszText: PWSTR(buffer.as_mut_ptr()),
                            cchTextMax: i32::try_from(capacity).unwrap(),
                            ..Default::default()
                        },
                    };
                    // SAFETY: WM_NOTIFYのNMLVDISPINFOWと書込先は同期SendMessageWが
                    // 戻るまでこのスコープに生存する。cchTextMaxはbufferの容量以下。
                    // 書込先と通知構造体は別のローカル変数で重ならない。
                    unsafe {
                        SendMessageW(
                            hwnd,
                            WM_NOTIFY,
                            Some(WPARAM(info.hdr.idFrom)),
                            Some(LPARAM(std::ptr::from_mut(&mut info) as isize)),
                        );
                    }
                    if capacity == 0 {
                        assert_eq!(buffer, [0xFFFF; 64]);
                    } else {
                        let written = expected.len().min(capacity - 1);
                        assert_eq!(&buffer[..written], &expected[..written]);
                        assert_eq!(buffer[written], 0);
                        assert!(buffer[written + 1..].iter().all(|&unit| unit == 0xFFFF));
                    }
                }
            },
            |_, ()| {},
        );
    });
    app.destroy();
}

#[test]
fn file_list_selection_opens_marked_and_unmarked_images_with_or_without_prefetch() {
    use std::time::{Duration, Instant};

    let dir = TempDir::new("list_selection");
    let first = dir.join("1.png");
    let target = dir.join("2.png");
    write_png(&first, &solid_image(4, 3, [10, 20, 30, 255]));
    write_png(&target, &solid_image(7, 5, [30, 20, 10, 255]));
    let app = TestApp::new();
    assert_eq!(app.title(), "ぐらびゅ");
    app.with_app(|state| state.execute_action(Action::ToggleFileList));
    let panel = app.borrow().file_list_panel.clone();
    for marked in [false, true] {
        for cached in [false, true] {
            app.with_app(|state| {
                state.document.open(&first).unwrap();
                state.sync_file_list_panel();
                if marked {
                    state.execute_action(Action::MarkInvertAll);
                }
            });
            if cached {
                let deadline = Instant::now() + Duration::from_secs(10);
                while !app.borrow().document.is_cached(1) {
                    assert!(Instant::now() < deadline, "prefetch timed out");
                    app.with_app(AppWindow::process_document_events);
                    std::thread::yield_now();
                }
            }
            {
                let state = app.borrow();
                assert_eq!(state.document.file_list().current_index(), Some(0));
                assert_eq!(state.document.is_cached(1), cached);
                let label = panel.format_label(state.document.file_list().files(), 1, false);
                assert_eq!(label.trim_start(), if marked { "★ 2.png" } else { "2.png" });
            }
            panel.set_selection(1);
            let state = app.borrow();
            let selected = state.document.current_path().unwrap();
            assert_eq!(
                selected.canonicalize().unwrap(),
                target.canonicalize().unwrap()
            );
            assert_eq!(state.document.current_image().unwrap().width, 7);
            assert_eq!(state.document.file_list().current().unwrap().marked, marked);
        }
    }
}

#[test]
fn fullscreen_hides_panel_and_restores_image_origin() {
    let app = TestApp::new();
    app.with_app(|state| {
        state
            .document
            .apply_edit(solid_image(4096, 1, [30, 60, 90, 255]));
    });
    app.with_app(super::AppWindow::process_document_events);
    app.with_app(|state| state.execute_action(Action::DisplayAutoFit));
    app.with_app(|state| state.execute_action(Action::ToggleFileList));
    let panel_width = app.borrow().file_list_panel.panel_width();
    let expected_width = || {
        let max_width = (250.0 * window::dpi_scale(app.hwnd())).round() as i32;
        max_width.min((window::get_client_size(app.hwnd()).0 / 2) as i32)
    };
    assert_eq!(panel_width, expected_width());
    app.with_app(super::AppWindow::on_paint);
    assert!((app.borrow().renderer.last_draw_rect().unwrap().x - panel_width as f32).abs() < 0.01);

    app.with_app(|state| state.execute_action(Action::ToggleFullscreen));
    assert!(app.borrow().file_list_panel.requested_visible());
    assert!(!app.borrow().file_list_panel.is_visible());
    assert_eq!(app.borrow().file_list_panel.panel_width(), 0);
    app.with_app(super::AppWindow::on_paint);
    assert!(app.borrow().renderer.last_draw_rect().unwrap().x.abs() < 0.01);

    app.with_app(|state| state.execute_action(Action::ToggleFullscreen));
    assert!(app.borrow().file_list_panel.is_visible());
    assert_eq!(app.borrow().file_list_panel.panel_width(), panel_width);
    app.with_app(super::AppWindow::on_paint);
    assert!((app.borrow().renderer.last_draw_rect().unwrap().x - panel_width as f32).abs() < 0.01);

    app.with_app(|state| state.execute_action(Action::ToggleFullscreen));
    app.with_app(|state| state.execute_action(Action::ToggleFileList));
    assert!(!app.borrow().file_list_panel.requested_visible());
    assert!(!app.borrow().file_list_panel.is_visible());
    app.with_app(|state| state.execute_action(Action::ToggleFullscreen));
    assert!(!app.borrow().file_list_panel.is_visible());
    app.with_app(super::AppWindow::on_paint);
    assert!(app.borrow().renderer.last_draw_rect().unwrap().x.abs() < 0.01);

    let resize = |width| unsafe {
        SetWindowPos(
            app.hwnd(),
            None,
            0,
            0,
            width,
            480,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .unwrap();
    };
    let check_image = || {
        app.with_app(AppWindow::on_paint);
        let state = app.borrow();
        let mut panel = windows::Win32::Foundation::RECT::default();
        unsafe { GetWindowRect(state.file_list_panel.listview_hwnd(), &raw mut panel).unwrap() };
        let width = window::get_client_size(app.hwnd()).0 as f32;
        let image = state.renderer.last_draw_rect().unwrap();
        assert!(panel.right > panel.left);
        assert!((image.x - (panel.right - panel.left) as f32).abs() < 0.01);
        assert!(image.width >= width / 2.0);
        assert!((image.x + image.width - width).abs() < 0.01);
    };
    resize(240);
    app.with_app(|state| state.execute_action(Action::ToggleFileList));
    check_image();
    resize(1024);
    assert_eq!(app.borrow().file_list_panel.panel_width(), expected_width());
    resize(240);
    check_image();
    app.with_app(|state| state.execute_action(Action::ToggleFileList));

    app.with_app(|state| state.execute_action(Action::ToggleFullscreen));
    app.with_app(|state| state.execute_action(Action::ToggleFileList));
    assert!(app.borrow().file_list_panel.requested_visible());
    assert!(!app.borrow().file_list_panel.is_visible());
    app.with_app(|state| state.execute_action(Action::ToggleFullscreen));
    assert!(app.borrow().file_list_panel.is_visible());
    check_image();
    app.destroy();
}

#[test]
fn zoom_steps_from_the_drawn_size_beside_file_list() {
    let app = TestApp::new();
    app.with_app(|state| {
        state
            .document
            .apply_edit(solid_image(4096, 64, [30, 60, 90, 255]));
    });
    app.with_app(AppWindow::process_document_events);
    unsafe {
        SetWindowPos(
            app.hwnd(),
            None,
            0,
            0,
            800,
            480,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .unwrap();
    }
    let drawn_width = || {
        app.with_app(AppWindow::on_paint);
        app.borrow().renderer.last_draw_rect().unwrap().width
    };
    app.with_app(|state| state.execute_action(Action::ToggleFileList));
    for (action, factor) in [(Action::ZoomOut, 0.7), (Action::ZoomIn, 1.4)] {
        app.with_app(|state| state.execute_action(Action::DisplayAutoFit));
        let before = drawn_width();
        app.with_app(|state| state.execute_action(action));
        let after = drawn_width();
        assert!(
            (after - before * factor).abs() <= 1.0,
            "{before} -> {after}, expected factor {factor}"
        );
    }
    app.destroy();
}

#[derive(Debug, PartialEq)]
struct ViewState {
    image: Vec<u8>,
    size: (u32, u32),
    edited: bool,
    selection: Option<(i32, i32, i32, i32)>,
    mode: DisplayMode,
    draw_rect: Option<(f32, f32, f32, f32)>,
    panel_visible: bool,
}

fn view_state(state: &AppWindow) -> ViewState {
    let img = state.document.current_image().expect("image");
    ViewState {
        image: img.data.clone(),
        size: (img.width, img.height),
        edited: state.document.has_unsaved_edit(),
        selection: state
            .selection
            .current_rect()
            .map(|r| (r.x, r.y, r.width, r.height)),
        mode: state.renderer.layout().mode,
        draw_rect: state
            .renderer
            .last_draw_rect()
            .map(|r| (r.x, r.y, r.width, r.height)),
        panel_visible: state.file_list_panel.is_visible(),
    }
}

#[test]
fn paint_recovers_after_target_loss_keeping_state() {
    let dir = TempDir::new("paint_recover");
    let path = dir.join("image.png");
    write_png(&path, &solid_image(40, 30, [10, 200, 30, 128]));
    let app = TestApp::new();
    app.open_image_file(&path);
    app.with_app(|state| state.execute_action(Action::ToggleFileList));
    app.with_app(|state| state.execute_action(Action::ZoomIn));
    app.with_app(|state| state.execute_action(Action::FlipHorizontal));
    app.with_app(super::AppWindow::on_paint);
    app.drag_select((5, 5), (20, 15));
    app.with_app(super::AppWindow::on_paint);
    let before = view_state(&app.borrow());
    assert!(before.edited && before.panel_visible && before.selection.is_some());

    app.with_app(|state| state.renderer.simulate_target_loss_on_next_draw());
    assert!(app.paint_and_check_redraw(), "loss must request a redraw");
    assert!(app.borrow().renderer.target_snapshot().is_none());

    assert!(!app.paint_and_check_redraw());
    assert!(app.borrow().renderer.target_snapshot().is_some());
    assert_eq!(view_state(&app.borrow()), before);
    assert!(!app.title().contains("エラー"), "{}", app.title());

    app.destroy();
}

#[test]
fn paint_reports_recreate_failure_without_endless_redraw() {
    let dir = TempDir::new("paint_fail");
    let path = dir.join("image.png");
    write_png(&path, &solid_image(8, 8, [0, 0, 0, 255]));
    let app = TestApp::new();
    app.open_image_file(&path);
    app.with_app(super::AppWindow::on_paint);

    app.with_app(|state| state.renderer.simulate_target_loss_on_next_draw());
    assert!(app.paint_and_check_redraw());
    app.with_app(|state| state.renderer.fail_next_target_creation());
    assert!(!app.paint_and_check_redraw());
    assert!(
        app.title().contains("描画に失敗しました"),
        "{}",
        app.title()
    );

    let (w, h) = window::get_client_size(app.hwnd());
    let before = app.borrow().redraw_request_count.get();
    app.with_app(|state| state.on_size(w, h));
    assert_ne!(app.borrow().redraw_request_count.get(), before);
    assert!(!app.paint_and_check_redraw());
    assert!(app.borrow().renderer.target_snapshot().is_some());
    assert!(!app.title().contains("エラー"), "{}", app.title());

    for _ in 0..MAX_RENDER_RECOVERY_ATTEMPTS {
        app.with_app(|state| state.renderer.simulate_target_loss_on_next_draw());
        assert!(app.paint_and_check_redraw());
    }
    app.with_app(|state| state.renderer.simulate_target_loss_on_next_draw());
    assert!(!app.paint_and_check_redraw());
    assert!(
        app.title().contains("描画を復旧できませんでした"),
        "{}",
        app.title()
    );

    app.destroy();
}

#[test]
fn operation_failure_is_shown_and_survives_title_update() {
    let dir = TempDir::new("op_fail");
    let path = dir.join("image.png");
    write_png(&path, &solid_image(4, 4, [0, 0, 0, 255]));
    let app = TestApp::new();
    app.open_image_file(&path);

    let result: Result<Option<()>> = Err(anyhow::anyhow!("アクセスが拒否されました"));
    assert_eq!(
        app.with_app(|state| state.take_success("ファイルの移動", "移動先を確認する", result)),
        None
    );
    let title = app.title();
    assert!(
        title.contains(
            "ファイルの移動に失敗しました。移動先を確認する。詳細: アクセスが拒否されました"
        ),
        "{title}"
    );

    app.with_app(|state| state.document.reload());
    app.with_app(super::AppWindow::process_document_events);
    assert_eq!(app.title(), title);

    app.with_app(|state| {
        state.handle_paint_outcome(Err(anyhow::anyhow!("描画エラー")));
        state.handle_paint_outcome(Ok(super::DrawOutcome::Drawn));
    });
    assert_eq!(app.title(), title);

    app.with_app(super::AppWindow::begin_user_operation);
    assert!(!app.title().contains("エラー"), "{}", app.title());

    app.destroy();
}

#[test]
fn document_read_failure_is_shown() {
    let dir = TempDir::new("read_fail");
    let first = dir.join("a.png");
    let second = dir.join("b.png");
    write_png(&first, &solid_image(4, 4, [0, 0, 0, 255]));
    write_png(&second, &solid_image(4, 4, [255, 0, 0, 255]));
    let app = TestApp::new();
    app.with_app(|state| state.document.open(&first).unwrap());
    app.with_app(super::AppWindow::process_document_events);
    assert!(app.borrow().document.current_image().is_some());
    fs::remove_file(&second).unwrap();
    let expected_error = fs::read(&second).unwrap_err();
    assert_eq!(expected_error.kind(), std::io::ErrorKind::NotFound);
    app.with_app(|state| state.document.reload());

    app.with_app(|state| state.execute_action(Action::NavigateForward));
    let title = app.title();
    assert!(title.contains("エラー"), "{title}");
    assert!(title.contains("画像を読み込めませんでした"), "{title}");
    let (_, detail) = title.split_once("詳細: ").expect("失敗の詳細");
    assert!(detail.contains("b.png"), "{detail}");
    assert!(detail.contains("画像読み込み失敗"), "{detail}");
    assert!(app.borrow().document.current_image().is_none());

    app.destroy();
}

#[test]
fn cancel_and_success_are_not_reported_as_failure() {
    let app = TestApp::new();
    let normal = app.title();

    assert_eq!(
        app.with_app(|state| state.take_success::<PathBuf>(
            "保存ダイアログの表示",
            "再操作する",
            Ok(None)
        )),
        None
    );
    let aborted: Result<bool> = Ok(false);
    assert_eq!(
        app.with_app(|state| state.take_success(
            "ファイルの削除",
            "再操作する",
            aborted.map(|done| done.then_some(()))
        )),
        None
    );
    assert_eq!(app.title(), normal);

    let dest = PathBuf::from("dest");
    assert_eq!(
        app.with_app(|state| state.take_success(
            "保存ダイアログの表示",
            "再操作する",
            Ok(Some(dest.clone()))
        )),
        Some(dest)
    );
    let done: Result<bool> = Ok(true);
    assert_eq!(
        app.with_app(|state| state.take_success(
            "ファイルの削除",
            "再操作する",
            done.map(|done| done.then_some(()))
        )),
        Some(())
    );
    assert_eq!(app.title(), normal);

    app.destroy();
}

#[test]
fn oriented_image_is_exported_as_displayed() {
    use crate::test_helpers::{
        asymmetric_rgba, encode_with_exif, exif_with_orientation, expected_oriented,
    };
    let dir = TempDir::new("oriented_export");
    let src = asymmetric_rgba(4, 3);
    let original = encode_with_exif(
        &src,
        image::ImageFormat::Png,
        Some(exif_with_orientation(6)),
    );
    let path = dir.join("photo.png");
    fs::write(&path, &original).unwrap();
    let displayed = expected_oriented(&src, 6);

    let app = TestApp::new();
    app.open_image_file(&path);
    app.with_app(super::AppWindow::on_paint);

    for (format, name, lossless) in [
        (ExportFormat::Png, "out.png", true),
        (ExportFormat::Bmp, "out.bmp", true),
        (ExportFormat::Jpg, "out.jpg", false),
    ] {
        let out = dir.join(name);
        app.with_app(|state| state.write_current_image(format, &out).unwrap());
        let written = image::open(&out).unwrap().into_rgba8();
        assert_eq!(written.dimensions(), (3, 4), "{name}");
        if lossless {
            assert_eq!(written.as_raw(), displayed.as_raw(), "{name}");
        }
    }

    app.drag_select((0, 1), (2, 3));
    let sel = app.borrow().selection.current_rect().expect("selected");
    let expected_crop = image::imageops::crop_imm(
        &displayed,
        sel.x as u32,
        sel.y as u32,
        sel.width as u32,
        sel.height as u32,
    )
    .to_image();
    for format in [ExportFormat::Png, ExportFormat::Bmp] {
        let out = dir.join(format!("selection.{}", format.extension()));
        app.with_app(|state| state.write_current_image(format, &out).unwrap());
        assert_eq!(image::open(&out).unwrap().into_rgba8(), expected_crop);
        assert_eq!(
            &app.borrow().document.current_image().unwrap().data,
            displayed.as_raw()
        );
    }
    app.with_app(|state| state.execute_action(Action::Crop));
    let state = app.borrow();
    let cropped = state.document.current_image().unwrap();
    assert_eq!((cropped.width, cropped.height), expected_crop.dimensions());
    assert_eq!(&cropped.data, expected_crop.as_raw());

    assert_eq!(fs::read(&path).unwrap(), original);
    drop(state);
    app.destroy();
}

#[test]
fn write_jpg_with_txt_extension_writes_jpeg_bytes() {
    let image = solid_image(8, 4, [40, 120, 200, 255]);
    let dir = TempDir::new("export");
    let path = dir.join("mismatch.txt");
    let result = write_image_to_path(&image, ExportFormat::Jpg, &path);
    assert!(
        result.is_ok(),
        "txt extension with Jpg format should succeed: {result:?}"
    );
    let bytes = fs::read(&path).unwrap();
    let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)
        .unwrap()
        .into_rgb8();
    assert_eq!(decoded.dimensions(), (8, 4));
    for (&actual, expected) in decoded.get_pixel(4, 2).0.iter().zip([40u8, 120, 200]) {
        assert!(actual.abs_diff(expected) <= 4, "{actual} vs {expected}");
    }
}

#[test]
fn only_jpg_flattens_transparency_on_white() {
    let dir = TempDir::new("export_alpha");
    let mut image = solid_image(24, 8, [0; 4]);
    for (i, pixel) in image.data.chunks_exact_mut(4).enumerate() {
        pixel[3] = [0, 255, 128][i % 24 / 8];
    }
    for format in [ExportFormat::Png, ExportFormat::Bmp, ExportFormat::Jpg] {
        let path = dir.join(format!("alpha.{}", format.extension()));
        write_image_to_path(&image, format, &path).unwrap();
        let decoded = image::open(path).unwrap().into_rgba8();
        if matches!(format, ExportFormat::Jpg) {
            for (x, expected) in [(4, 255), (12, 0), (20, 127)] {
                assert!(
                    decoded.get_pixel(x, 4).0[..3]
                        .iter()
                        .all(|v| v.abs_diff(expected) <= 4)
                );
            }
        } else {
            assert_eq!(decoded.as_raw(), &image.data);
        }
    }
}

#[test]
fn export_format_returns_expected_extensions() {
    assert_eq!(ExportFormat::Png.extension(), "png");
    assert_eq!(ExportFormat::Jpg.extension(), "jpg");
    assert_eq!(ExportFormat::Bmp.extension(), "bmp");
}

#[test]
fn image_export_failure_keeps_existing_file_and_can_retry() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let dir = TempDir::new("export_preserve");
    let path = dir.join("保存画像.png");
    write_png(&path, &solid_image(4, 3, [10, 20, 30, 255]));
    let before = fs::read(&path).unwrap();
    let app = TestApp::new();
    app.open_image_file(&path);
    app.with_app(|state| state.execute_action(Action::InvertColors));
    let edited = app.borrow().document.current_image().unwrap().data.clone();
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    let export = || {
        with_selected_path(path.clone(), || {
            app.with_app(|state| state.execute_action(Action::ExportPng));
        });
    };
    export();
    assert!(app.title().contains("画像の出力に失敗しました"));
    drop(locked);
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(app.borrow().document.current_image().unwrap().data, edited);
    assert!(app.borrow().document.has_unsaved_edit());

    export();
    assert!(!app.borrow().document.has_unsaved_edit());
    assert_eq!(image::open(&path).unwrap().into_rgba8().into_raw(), edited);
    app.destroy();
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
}

#[test]
fn partial_container_failure_shows_next_action() {
    let dir = TempDir::new("partial_container");
    let image = dir.join("image.png");
    write_png(&image, &solid_image(2, 2, [0, 0, 0, 255]));
    let broken = dir.join("broken.zip");
    fs::write(&broken, b"not a zip").unwrap();
    let app = TestApp::new();

    app.with_app(|state| state.document.open_multiple(&[image, broken]).unwrap());
    app.with_app(super::AppWindow::process_document_events);
    let title = app.title();
    assert!(
        title.contains(
            "broken.zip: 1件のコンテナを開けませんでした。ファイルの破損やパスワード保護"
        ),
        "{title}"
    );
    let (_, detail) = title.split_once("詳細: ").expect("失敗の詳細");
    assert!(detail.contains("broken.zip"), "{detail}");
    assert!(detail.contains("ZIPバッファの読み取りに失敗"), "{detail}");

    app.destroy();
}

#[cfg(not(gv_no_rar))]
fn create_truncated_rar(path: &Path, images: &[(&str, &[u8])]) {
    crate::test_helpers::create_test_rar(path, images);
    let data = fs::read(path).unwrap();
    let last = images.last().unwrap().1;
    let start = data
        .windows(last.len())
        .rposition(|window| window == last)
        .unwrap();
    fs::write(path, &data[..start + last.len() / 2]).unwrap();
}

fn create_zip_with_broken_header(path: &Path, images: &[(&str, &[u8])]) {
    crate::test_helpers::create_test_zip(path, images);
    let mut data = fs::read(path).unwrap();
    let start = data
        .windows(4)
        .rposition(|window| window == b"PK\x03\x04")
        .unwrap();
    data[start] = 0;
    fs::write(path, data).unwrap();
}

#[test]
fn damaged_archive_keeps_readable_images_and_reports_the_rest() {
    type Create = fn(&Path, &[(&str, &[u8])]);
    let archives = [
        ("damaged.zip", create_zip_with_broken_header as Create),
        #[cfg(not(gv_no_rar))]
        ("damaged.rar", create_truncated_rar as Create),
    ];
    let dir = TempDir::new("damaged_archive");
    let other = dir.join("0.png");
    write_png(&other, &solid_image(1, 1, [1, 2, 3, 255]));
    let first = crate::test_helpers::png_bytes([200, 10, 20, 255]);
    let second = crate::test_helpers::png_bytes([10, 200, 20, 255]);
    for (name, create) in archives {
        let path = dir.join(name);
        create(&path, &[("1.png", &first), ("2.png", &second)]);
        for paths in [vec![path.clone()], vec![other.clone(), path.clone()]] {
            let app = TestApp::new();
            app.with_app(|state| {
                state.document.open_multiple(&paths).unwrap();
                state.document.wait_background_expansion_for_test();
                state.process_document_events();
            });
            assert_eq!(
                app.borrow().document.file_list().len(),
                paths.len(),
                "{name}"
            );
            let title = app.title();
            assert!(
                title.contains(&format!(
                    "{name}: 一部の画像を開けませんでした。ファイルの破損"
                )),
                "{title}"
            );
            assert!(!title.contains("空き容量"), "{title}");
            app.with_app(|state| {
                state.document.navigate(crate::file_list::Navigation::Last);
            });
            assert_eq!(
                app.borrow().document.current_image().unwrap().data,
                [200, 10, 20, 255],
                "{name}"
            );
            app.destroy();
        }

        create(&path, &[("1.png", &first)]);
        let app = TestApp::new();
        app.with_app(|state| {
            let result = state.document.open(&path);
            state.finish_open(result, "", "");
        });
        let title = app.title();
        assert!(
            title.contains(&format!(
                "{name}: 1件のコンテナを開けませんでした。ファイルの破損"
            )),
            "{title}"
        );
        app.destroy();
    }
}

#[test]
fn mixed_open_keeps_each_failure_in_the_title() {
    for start_failed in [true, false] {
        let dir = TempDir::new("mixed_failures");
        let paths = ["a.zip", "b.zip", "c.zip", "broken.gvbm"].map(|name| dir.join(name));
        crate::test_helpers::create_test_zip(
            &paths[0],
            &[("a.png", &crate::test_helpers::create_1x1_white_png())],
        );
        for path in &paths[1..] {
            fs::write(path, [0xff]).unwrap();
        }
        let app = TestApp::new();
        app.with_app(|state| {
            if start_failed {
                crate::document::FAILED_WORKER.set("bg-expansion");
            }
            state.document.open_multiple(&paths).unwrap();
            state.process_document_events();
            state.document.wait_background_expansion_for_test();
            state.process_document_events();
        });
        let title = app.title();
        let (header, _) = title.split_once("詳細: ").unwrap();
        assert!(header.contains("ブックマーク1件（broken.gvbm）"), "{title}");
        assert!(
            header.contains("コンテナ") && header.contains("2件（b.zip、c.zip）"),
            "{title}"
        );
        let action = if start_failed {
            "再起動"
        } else {
            "パスワード"
        };
        assert_eq!(title.matches(action).count(), 1, "{title}");
        assert!(header.contains(action), "{title}");
        for text in ["broken.gvbm", "UTF-8", "b.zip", "c.zip"] {
            assert!(title.contains(text), "{title}");
        }
        if start_failed {
            assert!(
                title.contains("再起動") && !title.contains("パスワード"),
                "{title}"
            );
        } else {
            assert!(title.contains("ZIPバッファ"), "{title}");
        }
        assert_eq!(
            app.borrow().document.current_image().unwrap().data,
            [255; 4]
        );
        app.destroy();
    }
}
