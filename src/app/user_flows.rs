use super::test_support::TestApp;
use super::*;
use crate::shell::file_operations::test_driver::with_selected_path;
use crate::test_helpers::{
    TempDir, assert_same_image, create_test_zip, in_child_process, png_bytes, solid_image,
    write_png,
};
use std::path::Path;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F11, VK_LEFT, VK_RIGHT};

const COLORS: [[u8; 3]; 4] = [[200, 20, 20], [20, 200, 20], [20, 20, 200], [200, 200, 20]];

fn write_images(dir: &Path, count: usize) -> Vec<PathBuf> {
    let dir = crate::util::strip_extended_length_prefix(&std::fs::canonicalize(dir).unwrap());
    (0..count)
        .map(|index| {
            let [r, g, b] = COLORS[index];
            let path = dir.join(format!("{}.png", index + 1));
            write_png(&path, &solid_image(200, 150, [r, g, b, 255]));
            path
        })
        .collect()
}

fn listed(app: &TestApp) -> Vec<String> {
    let state = app.borrow();
    let files = state.document.file_list().files();
    files.iter().map(|file| file.file_name.clone()).collect()
}

fn act(app: &TestApp, action: Action) {
    app.with_app(|state| state.execute_action(action));
}

#[test]
fn launch_arguments_open_and_draw_images() {
    let dir = TempDir::new("launch");
    let images = write_images(&dir, 3);
    for (arguments, names, color) in [
        (
            vec![images[1].clone()],
            vec!["1.png", "2.png", "3.png"],
            COLORS[1],
        ),
        (
            vec![dir.to_path_buf()],
            vec!["1.png", "2.png", "3.png"],
            COLORS[0],
        ),
        (
            vec![images[1].clone(), images[2].clone()],
            vec!["2.png", "3.png"],
            COLORS[1],
        ),
    ] {
        let app = TestApp::launch(Config::default(), &arguments);
        assert_eq!(listed(&app), names, "{arguments:?}");
        assert_eq!(app.shown_color(), color, "{arguments:?}");
        app.destroy();
    }
}

fn menu_command(menu: HMENU, label: &str) -> Option<u32> {
    let count = unsafe { GetMenuItemCount(Some(menu)) };
    (0..count).find_map(|position| {
        let submenu = unsafe { GetSubMenu(menu, position) };
        if !submenu.is_invalid() {
            return menu_command(submenu, label);
        }
        let mut text = [0u16; 128];
        let len = unsafe { GetMenuStringW(menu, position as u32, Some(&mut text), MF_BYPOSITION) };
        let text = String::from_utf16_lossy(&text[..len as usize]);
        (text.split('\t').next() == Some(label)).then(|| unsafe { GetMenuItemID(menu, position) })
    })
}

#[test]
fn keys_wheel_and_menu_move_between_images() {
    let dir = TempDir::new("input");
    let images = write_images(&dir, 4);
    let app = TestApp::launch(Config::default(), &images[..1]);
    let wheel = |delta: i16| usize::from(delta.cast_unsigned()) << 16;
    let menu = |label| {
        let menu = unsafe { GetMenu(app.hwnd()) };
        menu_command(menu, label).expect(label) as usize
    };
    for (msg, wparam, index) in [
        (WM_KEYDOWN, VK_RIGHT.0.into(), 1),
        (WM_MOUSEWHEEL, wheel(-120), 2),
        (WM_MOUSEWHEEL, wheel(120), 1),
        (WM_MOUSEWHEEL, wheel(-30), 1),
        (WM_MOUSEWHEEL, wheel(-30), 1),
        (WM_MOUSEWHEEL, wheel(-30), 1),
        (WM_MOUSEWHEEL, wheel(-30), 2),
        (WM_MOUSEWHEEL, wheel(270), 0),
        (WM_MOUSEWHEEL, wheel(-120), 0),
        (WM_MOUSEWHEEL, wheel(-30), 1),
        (WM_COMMAND, menu("最後へ"), 3),
        (WM_KEYDOWN, VK_LEFT.0.into(), 2),
        (WM_COMMAND, menu("最初へ"), 0),
    ] {
        app.send(msg, wparam, 0);
        assert_eq!(app.shown_color(), COLORS[index], "{msg:#x} {wparam:#x}");
    }
    app.destroy();
}

#[test]
fn broken_neighbor_reports_only_while_selected() {
    let dir = TempDir::new("broken_neighbor");
    let images = write_images(&dir, 3);
    std::fs::write(&images[1], b"broken").unwrap();
    let app = TestApp::new();
    let (tx, ready) = crossbeam_channel::unbounded();
    app.with_app(|state| {
        state
            .document
            .start_prefetch(
                Arc::new(move || {
                    let _ = tx.send(());
                }),
                1024 * 1024,
                120_000,
            )
            .unwrap();
        state.document.open_folder(&dir).unwrap();
    });
    for _ in 0..2 {
        ready
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
    }
    app.with_app(AppWindow::process_document_events);
    assert!(app.title().contains("1.png [1/3]"), "{}", app.title());
    app.with_app(AppWindow::start_slideshow);
    app.with_app(AppWindow::on_slideshow_timer);
    assert!(app.borrow().document.current_image().is_none());
    assert!(
        app.borrow()
            .title_state
            .message()
            .unwrap()
            .contains("2.png")
    );
    app.with_app(AppWindow::on_slideshow_timer);
    assert!(app.title().contains("3.png [3/3]"), "{}", app.title());
    act(&app, Action::NavigateBack);
    assert_eq!(app.shown_color(), COLORS[0]);
}

#[test]
fn slideshow_waits_for_containers_and_stops_on_list_edits() {
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::KillTimer;

    let dir = TempDir::new("slideshow_containers");
    let archives = ["a.zip", "b.zip", "c.zip"].map(|name| dir.join(name));
    let images: Vec<_> = (1..=4).map(|n| png_bytes([n, 0, 0, 255])).collect();
    create_test_zip(&archives[0], &[("1.png", &images[0])]);
    create_test_zip(
        &archives[1],
        &[("2.png", &images[1]), ("3.png", &images[2])],
    );
    create_test_zip(&archives[2], &[("4.png", &images[3])]);

    let app = TestApp::new();
    let (release_b, b) = crossbeam_channel::bounded::<()>(1);
    let (release_c, c) = crossbeam_channel::bounded::<()>(1);
    app.with_app(|state| {
        state
            .document
            .before_background_expansion_for_test(move |path| {
                let gate = if path.ends_with("b.zip") { &b } else { &c };
                let _ = gate.recv_timeout(Duration::from_secs(30));
            });
        state.document.open_multiple(&archives).unwrap();
    });
    app.with_app(AppWindow::process_document_events);
    let shown = || {
        let state = app.borrow();
        state.document.current_image().map(|image| image.data[0])
    };
    let process_until = |done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "expansion timed out");
            app.with_app(AppWindow::process_document_events);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let cancel_timer =
        || unsafe { KillTimer(Some(app.hwnd()), slideshow::TIMER_ID_SLIDESHOW).unwrap() };

    app.with_app(AppWindow::start_slideshow);
    assert_eq!(shown(), Some(1));
    release_b.send(()).unwrap();
    process_until(&|| listed(&app).len() == 4);
    assert!(app.borrow().slideshow_active);
    for expected in [Some(2), Some(3), None, None] {
        app.with_app(AppWindow::on_slideshow_timer);
        assert_eq!(shown(), expected);
        assert!(app.borrow().slideshow_active);
    }

    // 止めたタイマーが再び動くことで、画像が出た時点からの数え直しを確かめる。 (pyfltr: allow-comment)
    cancel_timer();
    release_c.send(()).unwrap();
    process_until(&|| shown().is_some());
    assert_eq!(shown(), Some(4));
    assert!(app.borrow().slideshow_active);
    cancel_timer();

    app.with_app(|state| state.document.remove_current_from_list());
    app.with_app(AppWindow::process_document_events);
    assert!(!app.borrow().slideshow_active);
    app.with_app(AppWindow::start_slideshow);
    assert!(app.borrow().slideshow_active);
    app.with_app(|state| state.document.open(&archives[0]).unwrap());
    app.with_app(AppWindow::process_document_events);
    assert!(!app.borrow().slideshow_active);
    app.destroy();
}

#[test]
fn config_files_next_to_executable_change_order_and_keys() {
    const NAME: &str = "app::user_flows::config_files_next_to_executable_change_order_and_keys";
    let installed = TempDir::new("installed");
    let exe = installed.join("ぐらびゅ.exe");
    if std::env::var_os("GV_TEST_CHILD").is_none() {
        std::fs::copy(crate::paths::exe_path().unwrap(), &exe).unwrap();
        std::fs::write(
            installed.join("ぐらびゅ.toml"),
            "[list]\ndefault_sort = \"size\"\n",
        )
        .unwrap();
        std::fs::write(
            installed.join("ぐらびゅ.keys.toml"),
            "[navigation]\nnavigate_last = \"F11\"\n",
        )
        .unwrap();
    }
    if !in_child_process(NAME, &exe) {
        return;
    }
    let dir = TempDir::new("configured");
    for (name, size) in [("a.png", 300), ("b.png", 100), ("c.png", 200)] {
        write_png(&dir.join(name), &solid_image(size, size, [9, 9, 9, 255]));
    }
    let app = TestApp::launch(Config::load(), &[dir.to_path_buf()]);
    assert_eq!(listed(&app), ["b.png", "c.png", "a.png"]);
    app.send(WM_KEYDOWN, VK_F11.0.into(), 0);
    assert_eq!(app.borrow().document.file_list().current_index(), Some(2));
    app.destroy();
}

/// エクスプローラーと同じ形（`DROPFILES`とパスの一覧）のメモリーを作る。受け取った側が解放する。 (pyfltr: allow-comment)
fn dropped_files(paths: &[PathBuf]) -> usize {
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

    let mut data = Vec::new();
    for field in [20u32, 0, 0, 0, 1] {
        data.extend(field.to_le_bytes());
    }
    for path in paths {
        let wide = crate::util::to_wide(path.to_str().unwrap());
        data.extend(wide.into_iter().flat_map(u16::to_le_bytes));
    }
    data.extend([0, 0]);
    // SAFETY: 確保した領域の大きさはdataの長さと等しく、ロック中だけ書き込む。
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, data.len()).unwrap();
        let target = GlobalLock(memory).cast::<u8>();
        std::ptr::copy_nonoverlapping(data.as_ptr(), target, data.len());
        let _ = GlobalUnlock(memory);
        memory.0 as usize
    }
}

#[test]
fn dropped_and_selected_files_open_with_the_same_range_as_launch() {
    let dir = TempDir::new("open_inputs");
    let images = write_images(&dir, 3);
    let app = TestApp::new();
    app.send(WM_DROPFILES, dropped_files(&images[1..]), 0);
    assert_eq!(listed(&app), ["2.png", "3.png"]);
    assert_eq!(app.shown_color(), COLORS[1]);

    app.drag_select((10, 10), (90, 90));
    let selection = app.borrow().selection.current_rect().unwrap();
    let missing = dir.join("missing.zip");
    let bookmarks = TempDir::new("missing_bookmark");
    let bookmark = bookmarks.join("missing.gvbm");
    std::fs::write(
        &bookmark,
        format!("# gv3 bookmark v1\narchive\t{}\t1.png\n", missing.display()),
    )
    .unwrap();
    for (action, path) in [
        (Action::OpenFile, missing.clone()),
        (Action::OpenFolder, dir.join("missing")),
        (Action::BookmarkLoad, bookmark),
    ] {
        with_selected_path(path, || act(&app, action));
        assert_eq!(app.borrow().selection.current_rect(), Some(selection));
    }
    app.send(WM_DROPFILES, dropped_files(&[missing]), 0);
    assert_eq!(app.borrow().selection.current_rect(), Some(selection));

    with_selected_path(images[2].clone(), || act(&app, Action::OpenFile));
    assert!(app.borrow().selection.current_rect().is_none());
    assert_eq!(listed(&app), ["1.png", "2.png", "3.png"]);
    assert_eq!(app.shown_color(), COLORS[2]);

    with_selected_path(dir.to_path_buf(), || act(&app, Action::OpenFolder));
    assert_eq!(listed(&app), ["1.png", "2.png", "3.png"]);
    assert_eq!(app.shown_color(), COLORS[0]);
    app.destroy();
}

#[test]
fn saved_bookmark_reopens_the_same_page() {
    let dir = TempDir::new("bookmark_flow");
    let archive = dir.join("book.zip");
    let pages = [[10, 0, 0, 255], [20, 0, 0, 255], [30, 0, 0, 255]];
    let images = pages.map(png_bytes);
    create_test_zip(
        &archive,
        &[
            ("1.png", &images[0]),
            ("2.png", &images[1]),
            ("3.png", &images[2]),
        ],
    );
    let bookmark = dir.join("読みかけ.gvbm");
    let app = TestApp::launch(Config::default(), &[archive]);
    act(&app, Action::NavigateForward);
    with_selected_path(bookmark.clone(), || act(&app, Action::BookmarkSave));
    act(&app, Action::CloseAll);
    assert!(app.borrow().document.current_image().is_none());

    with_selected_path(bookmark, || act(&app, Action::BookmarkLoad));
    assert_eq!(listed(&app), ["1.png", "2.png", "3.png"]);
    let state = app.borrow();
    assert_eq!(state.document.current_image().unwrap().data, pages[1]);
    drop(state);
    app.destroy();
}

#[test]
fn previous_image_and_list_disappear_when_nothing_can_be_shown() {
    let dir = TempDir::new("nothing_to_show");
    let images = write_images(&dir, 2);
    let removed = TempDir::new("removed_images");
    let bookmark = dir.join("missing.gvbm");
    let app = TestApp::launch(Config::default(), &write_images(&removed, 1));
    with_selected_path(bookmark.clone(), || act(&app, Action::BookmarkSave));
    std::fs::remove_file(removed.join("1.png")).unwrap();
    let broken = dir.join("broken.zip");
    std::fs::write(&broken, b"not a zip").unwrap();

    let next = || act(&app, Action::NavigateForward);
    let drop_broken = || {
        let dropped = dropped_files(std::slice::from_ref(&broken));
        app.send(WM_DROPFILES, dropped, 0);
    };
    let load_bookmark = || {
        with_selected_path(bookmark.clone(), || act(&app, Action::BookmarkLoad));
    };
    let cases: [(&str, &dyn Fn(), bool, isize); 3] = [
        ("消えた画像へ移る", &next, false, 2),
        ("壊れたZIPをドロップする", &drop_broken, true, 2),
        (
            "画像が全て消えたブックマークを開く",
            &load_bookmark,
            true,
            2,
        ),
    ];
    for (name, operation, keeps_previous_image, rows) in cases {
        write_images(&dir, 2);
        app.with_app(|state| state.document.open_multiple(&images).unwrap());
        std::fs::remove_file(&images[1]).unwrap();
        app.with_app(|state| state.document.reload());
        app.with_app(AppWindow::process_document_events);
        assert_eq!(app.shown_color(), COLORS[0], "{name}");

        let before = app.borrow().redraw_request_count.get();
        operation();
        if !keeps_previous_image {
            assert!(app.borrow().redraw_request_count.get() > before, "{name}");
        }
        app.with_app(AppWindow::on_paint);
        let (width, height) = window::get_client_size(app.hwnd());
        let center = app.borrow().renderer.drawn_pixel(width / 2, height / 2);
        if keeps_previous_image {
            assert_eq!(center, COLORS[0], "{name}");
        } else {
            assert_ne!(center, COLORS[0], "{name}");
        }
        let list = app.borrow().file_list_panel.listview_hwnd();
        let count = windows::Win32::UI::Controls::LVM_GETITEMCOUNT;
        let listed = unsafe { SendMessageW(list, count, None, None).0 };
        assert_eq!(listed, rows, "{name}");
    }
    app.destroy();
}

#[test]
fn copied_image_and_selection_can_be_pasted() {
    if !in_child_process(
        "app::user_flows::copied_image_and_selection_can_be_pasted",
        &crate::paths::exe_path().unwrap(),
    ) {
        return;
    }
    crate::test_helpers::assert_isolated_desktop();
    let dir = TempDir::new("clipboard");
    let raw = crate::test_helpers::asymmetric_rgba(7, 5);
    let image = crate::image::DecodedImage {
        width: 7,
        height: 5,
        data: raw
            .into_raw()
            .chunks_exact(4)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
    };
    let path = dir.join("source.png");
    write_png(&path, &image);
    let app = TestApp::launch(Config::default(), &[path]);
    app.with_app(|state| state.pasted_images = file_ops::PastedImageFiles::new(dir.to_path_buf()));
    act(&app, Action::CopyImage);
    act(&app, Action::CloseAll);
    act(&app, Action::PasteImage);
    assert_same_image(app.borrow().document.current_image().unwrap(), &image);

    app.with_app(AppWindow::on_paint);
    app.drag_select((1, 1), (4, 3));
    let selected = app.borrow().selection.current_rect().unwrap();
    act(&app, Action::CopyImage);
    act(&app, Action::PasteImage);
    assert_same_image(
        app.borrow().document.current_image().unwrap(),
        &crate::filter::transform::crop(&image, &selected),
    );

    app.open_image_file(&dir.join("source.png"));
    act(&app, Action::InvertColors);
    app.with_app(AppWindow::on_paint);
    app.drag_select((1, 1), (4, 3));
    let selected = app.borrow().selection.current_rect().unwrap();
    let expected =
        crate::filter::transform::crop(app.borrow().document.current_image().unwrap(), &selected);
    for limit in [usize::MAX, 0] {
        app.with_app(|state| state.document.set_edit_memory_limit(limit));
        crate::ui::dialog::with_test_driver(
            |_| panic!("unexpected discard prompt"),
            || act(&app, Action::NavigateFirst),
        );
        assert!(app.borrow().document.has_unsaved_edit());
        assert_eq!(app.borrow().selection.current_rect(), Some(selected));
        act(&app, Action::CopyImage);
        let copied = crate::clipboard::paste_image_from_clipboard(app.hwnd())
            .unwrap()
            .unwrap();
        assert_same_image(&copied, &expected);
    }
    app.destroy();
}
