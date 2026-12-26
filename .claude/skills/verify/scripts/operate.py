# /// script
# requires-python = ">=3.12"
# dependencies = ["numpy==2.5.5", "pillow==13.0.0"]
# ///

import argparse
import collections.abc
import contextlib
import ctypes
import functools
import json
import os
import pathlib
import struct
import subprocess
import sys
import time
import traceback
import typing
import zipfile
from ctypes import wintypes

# pylint: disable=import-error
import numpy as np  # type: ignore[import-not-found]
import PIL.Image  # type: ignore[import-not-found]
import PIL.ImageGrab  # type: ignore[import-not-found]

if sys.platform != "win32" or os.environ.get("GITHUB_ACTIONS") != "true":
    sys.exit(
        "この操作は表示スケール・解像度・クリップボードを書き換えるため、GitHub ActionsのWindowsだけで動く。"
        ".claude/skills/verify/SKILL.mdの手順で一時ブランチをプッシュして実行する。"
    )

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
shcore = ctypes.WinDLL("shcore")

HWND, UINT, INT, HANDLE = (
    wintypes.HWND,
    ctypes.c_uint,
    ctypes.c_int,
    ctypes.c_void_p,
)
SIGNATURES: tuple[tuple[typing.Any, typing.Any, list[typing.Any] | None], ...] = (
    (user32.SetProcessDpiAwarenessContext, wintypes.BOOL, [HANDLE]),
    (user32.GetMenu, HANDLE, [HWND]),
    (user32.GetSubMenu, HANDLE, [HANDLE, INT]),
    (user32.GetMenuItemCount, INT, [HANDLE]),
    (user32.GetMenuItemID, UINT, [HANDLE, INT]),
    (user32.GetMenuStringW, INT, [HANDLE, UINT, wintypes.LPWSTR, INT, UINT]),
    (
        user32.PostMessageW,
        wintypes.BOOL,
        [HWND, UINT, wintypes.WPARAM, wintypes.LPARAM],
    ),
    (user32.CreateWindowExW, HWND, None),
    (user32.DestroyWindow, wintypes.BOOL, [HWND]),
    (user32.SetClipboardData, HANDLE, [UINT, HANDLE]),
    (user32.OpenClipboard, wintypes.BOOL, [HWND]),
    (user32.GetForegroundWindow, HWND, []),
    (user32.SetForegroundWindow, wintypes.BOOL, [HWND]),
    (user32.GetDpiForWindow, UINT, [HWND]),
    (user32.SetWindowPos, wintypes.BOOL, [HWND, HWND, INT, INT, INT, INT, UINT]),
    (
        user32.SendMessageTimeoutW,
        ctypes.c_ssize_t,
        [
            HWND,
            UINT,
            wintypes.WPARAM,
            wintypes.LPARAM,
            UINT,
            UINT,
            ctypes.POINTER(ctypes.c_size_t),
        ],
    ),
    (kernel32.GlobalAlloc, HANDLE, [UINT, ctypes.c_size_t]),
    (kernel32.GlobalLock, HANDLE, [HANDLE]),
    (kernel32.GlobalUnlock, wintypes.BOOL, [HANDLE]),
)
for function, result_type, argument_types in SIGNATURES:
    function.restype = result_type
    if argument_types is not None:
        function.argtypes = argument_types

user32.SetProcessDpiAwarenessContext(-4)

WM_CLOSE, WM_NULL, WM_COMMAND, CF_DIB = 0x10, 0, 0x111, 8
VK_RETURN, VK_CONTROL, VK_MENU, VK_RIGHT, VK_A = 0x0D, 0x11, 0x12, 0x27, 0x41
KEYEVENTF_KEYUP, KEYEVENTF_UNICODE = 2, 4
MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP = 2, 4

Rect = tuple[int, int, int, int]


class Recorder:
    def __init__(self, directory: pathlib.Path) -> None:
        self.directory = directory
        self.results: list[dict[str, typing.Any]] = []
        directory.mkdir(parents=True)

    def add(self, name: str, ok: bool | None, **details: object) -> None:
        self.results.append({"name": name, "ok": ok, **details})
        mark = {True: "OK", False: "NG", None: "--"}[ok]
        print(
            mark, name, json.dumps(details, ensure_ascii=False, default=str), flush=True
        )
        (self.directory / "results.json").write_text(
            json.dumps(self.results, ensure_ascii=False, indent=1, default=str),
            encoding="utf-8",
        )

    def failed(self) -> list[str]:
        return [result["name"] for result in self.results if result["ok"] is False]


class MonitorInfo(ctypes.Structure):
    _fields_ = [
        ("size", wintypes.DWORD),
        ("monitor", wintypes.RECT),
        ("work", wintypes.RECT),
        ("flags", wintypes.DWORD),
        ("name", wintypes.WCHAR * 32),
    ]


class DeviceMode(ctypes.Structure):
    _fields_ = [
        ("device_name", wintypes.WCHAR * 32),
        ("spec_version", wintypes.WORD),
        ("driver_version", wintypes.WORD),
        ("size", wintypes.WORD),
        ("driver_extra", wintypes.WORD),
        ("fields", wintypes.DWORD),
        ("position", ctypes.c_byte * 16),
        ("color", ctypes.c_short * 5),
        ("form_name", wintypes.WCHAR * 32),
        ("log_pixels", wintypes.WORD),
        ("bits_per_pixel", wintypes.DWORD),
        ("width", wintypes.DWORD),
        ("height", wintypes.DWORD),
        ("display_flags", wintypes.DWORD),
        ("frequency", wintypes.DWORD),
        ("reserved", wintypes.DWORD * 8),
    ]


MONITOR_CALLBACK = ctypes.WINFUNCTYPE(
    wintypes.BOOL, HANDLE, HANDLE, ctypes.POINTER(wintypes.RECT), wintypes.LPARAM
)
WINDOW_CALLBACK = ctypes.WINFUNCTYPE(wintypes.BOOL, HWND, wintypes.LPARAM)

# 設定アプリが表示スケールの変更に使うDisplayConfigの要求。公開文書にない番号のため、結果は必ず実際のDPIで確かめる。 (pyfltr: allow-comment)
GET_SCALE, SET_SCALE, GET_SOURCE_NAME = -3, -4, 1
SCALES = (100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500)


def monitors() -> dict[str, dict[str, typing.Any]]:
    found = {}

    def collect(handle: int, *_: object) -> bool:
        info = MonitorInfo(size=ctypes.sizeof(MonitorInfo))
        user32.GetMonitorInfoW(HANDLE(handle), ctypes.byref(info))
        dpi_x, dpi_y = UINT(), UINT()
        shcore.GetDpiForMonitor(
            HANDLE(handle), 0, ctypes.byref(dpi_x), ctypes.byref(dpi_y)
        )
        area = info.monitor
        found[info.name] = {
            "rect": (area.left, area.top, area.right, area.bottom),
            "dpi": dpi_x.value,
        }
        return True

    user32.EnumDisplayMonitors(None, None, MONITOR_CALLBACK(collect), 0)
    return found


def display_sources() -> dict[str, bytes]:
    path_count, mode_count = UINT(), UINT()
    only_active = 2
    user32.GetDisplayConfigBufferSizes(
        only_active, ctypes.byref(path_count), ctypes.byref(mode_count)
    )
    paths = ctypes.create_string_buffer(72 * path_count.value)
    modes = ctypes.create_string_buffer(64 * mode_count.value)
    error = user32.QueryDisplayConfig(
        only_active,
        ctypes.byref(path_count),
        paths,
        ctypes.byref(mode_count),
        modes,
        None,
    )
    assert error == 0, f"QueryDisplayConfig: {error}"
    sources = {}
    for index in range(path_count.value):
        source = paths.raw[72 * index : 72 * index + 12]
        packet = ctypes.create_string_buffer(
            struct.pack("<iI", GET_SOURCE_NAME, 84) + source, 84
        )
        user32.DisplayConfigGetDeviceInfo(packet)
        name = packet.raw[20:84].decode("utf-16le").split("\0")[0]
        sources[name] = source
    return sources


def set_scale(name: str, percent: int) -> None:
    source = display_sources()[name]
    query = ctypes.create_string_buffer(struct.pack("<iI", GET_SCALE, 32) + source, 32)
    user32.DisplayConfigGetDeviceInfo(query)
    (lowest,) = struct.unpack_from("<i", query.raw, 20)
    request = ctypes.create_string_buffer(
        struct.pack("<iI", SET_SCALE, 24)
        + source
        + struct.pack("<i", SCALES.index(percent) + lowest),
        24,
    )
    error = user32.DisplayConfigSetDeviceInfo(request)
    applied = wait_for(lambda: monitors()[name]["dpi"] == percent * 96 // 100, 10)
    assert applied, f"{name}を{percent}%にできない: error={error}, {monitors()}"
    time.sleep(1)


def set_resolution(name: str, width: int, height: int) -> None:
    mode = DeviceMode(
        size=ctypes.sizeof(DeviceMode), width=width, height=height, fields=0x180000
    )
    error = user32.ChangeDisplaySettingsExW(name, ctypes.byref(mode), None, 1, None)
    assert error == 0, f"{name}の解像度を変えられない: {error}"
    time.sleep(2)


class MouseInput(ctypes.Structure):
    _fields_ = [
        ("dx", wintypes.LONG),
        ("dy", wintypes.LONG),
        ("data", wintypes.DWORD),
        ("flags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("extra", ctypes.c_size_t),
    ]


class KeyInput(ctypes.Structure):
    _fields_ = [
        ("key", wintypes.WORD),
        ("scan", wintypes.WORD),
        ("flags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("extra", ctypes.c_size_t),
    ]


class InputBody(ctypes.Union):
    _fields_ = [("mouse", MouseInput), ("key", KeyInput)]


class Input(ctypes.Structure):
    _fields_ = [("type", wintypes.DWORD), ("body", InputBody)]


def send_inputs(*inputs: Input) -> None:
    sent = user32.SendInput(
        len(inputs), (Input * len(inputs))(*inputs), ctypes.sizeof(Input)
    )
    assert sent == len(inputs), f"SendInput: {sent}/{len(inputs)}"
    time.sleep(0.05)


def key_input(key: int = 0, flags: int = 0, scan: int = 0) -> Input:
    return Input(1, InputBody(key=KeyInput(key, scan, flags, 0, 0)))


def press(*keys: int) -> None:
    send_inputs(
        *(key_input(key) for key in keys),
        *(key_input(key, KEYEVENTF_KEYUP) for key in reversed(keys)),
    )


def type_text(text: str) -> None:
    for character in text:
        send_inputs(
            key_input(flags=KEYEVENTF_UNICODE, scan=ord(character)),
            key_input(flags=KEYEVENTF_UNICODE | KEYEVENTF_KEYUP, scan=ord(character)),
        )


def drag(start: tuple[int, int], end: tuple[int, int], steps: int = 12) -> None:
    def button(flags: int) -> None:
        send_inputs(Input(0, InputBody(mouse=MouseInput(0, 0, 0, flags, 0, 0))))
        time.sleep(0.2)

    user32.SetCursorPos(*start)
    time.sleep(0.2)
    button(MOUSEEVENTF_LEFTDOWN)
    for step in range(1, steps + 1):
        user32.SetCursorPos(
            start[0] + (end[0] - start[0]) * step // steps,
            start[1] + (end[1] - start[1]) * step // steps,
        )
        time.sleep(0.04)
    time.sleep(0.2)
    button(MOUSEEVENTF_LEFTUP)
    time.sleep(0.2)


def wait_for(
    probe: collections.abc.Callable[[], typing.Any], seconds: float = 20
) -> typing.Any:
    deadline = time.monotonic() + seconds
    while not (value := probe()) and time.monotonic() < deadline:
        time.sleep(0.2)
    return value


def window_text(window: int) -> str:
    buffer = ctypes.create_unicode_buffer(2048)
    user32.GetWindowTextW(HWND(window), buffer, len(buffer))
    return buffer.value


def find_window(process_id: int, class_name: str) -> int | None:
    found = []

    def collect(window: int, _: int) -> bool:
        owner = wintypes.DWORD()
        user32.GetWindowThreadProcessId(HWND(window), ctypes.byref(owner))
        name = ctypes.create_unicode_buffer(64)
        user32.GetClassNameW(HWND(window), name, len(name))
        if (
            owner.value == process_id
            and name.value == class_name
            and user32.IsWindowVisible(HWND(window))
        ):
            found.append(window)
        return True

    user32.EnumWindows(WINDOW_CALLBACK(collect), 0)
    return found[0] if found else None


class Gv:
    def __init__(
        self, app: pathlib.Path, output: pathlib.Path, *files: pathlib.Path
    ) -> None:
        self.output = output
        self.process = subprocess.Popen(  # pylint: disable=consider-using-with
            [str(app / "ぐらびゅ.exe"), *map(str, files)], cwd=app
        )
        window = wait_for(lambda: find_window(self.process.pid, "gv_main"))
        if window is None:
            self.process.kill()
            raise AssertionError(
                f"メインウィンドウが現れない: 終了コード={self.process.wait()}"
            )
        self.window = window
        time.sleep(1.5)

    def __enter__(self) -> typing.Self:
        return self

    def __exit__(self, *_: object) -> None:
        user32.PostMessageW(self.window, WM_CLOSE, 0, 0)
        try:
            self.process.wait(10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()

    @property
    def title(self) -> str:
        return window_text(self.window)

    def shows(self, text: str) -> bool:
        return text in self.title

    @property
    def dpi(self) -> int:
        return user32.GetDpiForWindow(self.window)

    def responds(self) -> bool:
        result = ctypes.c_size_t()
        abort_if_hung = 2
        return self.process.poll() is None and bool(
            user32.SendMessageTimeoutW(
                self.window,
                WM_NULL,
                0,
                0,
                abort_if_hung,
                10000,
                ctypes.byref(result),
            )
        )

    def menu(self, label: str, wait: float = 1.0) -> None:
        def search(menu: int) -> int | None:
            for index in range(user32.GetMenuItemCount(menu)):
                submenu = user32.GetSubMenu(menu, index)
                if submenu:
                    found = search(submenu)
                    if found is not None:
                        return found
                    continue
                buffer = ctypes.create_unicode_buffer(256)
                by_position = 0x400
                user32.GetMenuStringW(menu, index, buffer, len(buffer), by_position)
                if buffer.value.split("\t")[0].split("(&")[0] == label:
                    return user32.GetMenuItemID(menu, index)
            return None

        identifier = search(user32.GetMenu(self.window))
        assert identifier is not None, f"メニュー項目がない: {label}"
        user32.PostMessageW(self.window, WM_COMMAND, identifier, 0)
        time.sleep(wait)

    def rect(self) -> Rect:
        rect = wintypes.RECT()
        user32.GetWindowRect(self.window, ctypes.byref(rect))
        return rect.left, rect.top, rect.right, rect.bottom

    def client(self) -> Rect:
        rect, origin = wintypes.RECT(), wintypes.POINT(0, 0)
        user32.GetClientRect(self.window, ctypes.byref(rect))
        user32.ClientToScreen(self.window, ctypes.byref(origin))
        return origin.x, origin.y, rect.right, rect.bottom

    def bring_to_front(self) -> None:
        if user32.GetForegroundWindow() != self.window:
            # 直前に入力したプロセスだけが前面のウィンドウを変えられる。 (pyfltr: allow-comment)
            press(VK_MENU)
            user32.SetForegroundWindow(self.window)
        time.sleep(0.4)

    def move(self, left: int, top: int, width: int, height: int) -> None:
        no_z_order = 4
        user32.SetWindowPos(self.window, None, left, top, width, height, no_z_order)
        time.sleep(1)

    def screenshot(self, name: str) -> np.ndarray:
        user32.SetCursorPos(0, 0)
        time.sleep(0.3)
        left, top, width, height = self.client()
        image = PIL.ImageGrab.grab(
            (left, top, left + width, top + height), all_screens=True
        ).convert("RGB")
        image.save(self.output / f"{name}.png")
        return np.asarray(image).astype(int)

    def show_actual_size(
        self, expected: np.ndarray, name: str
    ) -> tuple[np.ndarray, int, tuple[int, int]]:
        height, width = expected.shape[:2]
        self.menu("等倍")
        # 画像の左右・上下の余白が整数画素になるよう、クライアント領域と画像の偶奇をそろえる。 (pyfltr: allow-comment)
        left, top, right, bottom = self.rect()
        _, _, client_width, client_height = self.client()
        self.move(
            left,
            top,
            right - left + (client_width - width) % 2,
            bottom - top + (client_height - height) % 2,
        )
        shot = self.screenshot(name)
        x, y = (shot.shape[1] - width) // 2, (shot.shape[0] - height) // 2
        assert x >= 0 and y >= 0, (
            f"画像がウィンドウに収まらない: {shot.shape} < {expected.shape}"
        )
        part = shot[y : y + height, x : x + width]
        return part, int(np.abs(part - expected).max()), (x, y)

    def drag_selection(self, image_origin: tuple[int, int], selection: Rect) -> None:
        left, top, _, _ = self.client()
        x, y, width, height = selection
        start = (left + image_origin[0] + x, top + image_origin[1] + y)
        drag(start, (start[0] + width, start[1] + height))

    def save_png(self, path: pathlib.Path) -> np.ndarray:
        self.bring_to_front()
        self.menu("PNGとして保存", 0.5)
        dialog = wait_for(lambda: find_window(self.process.pid, "#32770"))
        assert dialog, "保存ダイアログが現れない"
        time.sleep(1.5)
        user32.SetForegroundWindow(HWND(dialog))
        time.sleep(0.3)
        press(VK_CONTROL, VK_A)
        type_text(str(path))
        time.sleep(0.3)
        press(VK_RETURN)
        assert wait_for(lambda: path.exists() and path.stat().st_size), (
            f"保存されない: {self.title}"
        )
        time.sleep(0.5)
        with PIL.Image.open(path) as image:
            return np.asarray(image.convert("RGBA")).astype(int)


def coordinate_image(blue: int) -> np.ndarray:
    # 各画素の色が座標を表すので、1画素のずれも検出できる。 (pyfltr: allow-comment)
    y, x = np.mgrid[0:300, 0:400]
    return np.stack([x % 256, y % 256, (x // 256) * 64 + (y // 256) * 32 + blue], -1)


def write_image(path: pathlib.Path, pixels: np.ndarray) -> pathlib.Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    PIL.Image.fromarray(pixels.astype("uint8")).save(path)
    return path


SOURCE = coordinate_image(40)
SELECTION: Rect = (50, 40, 200, 150)
SELECTION_TITLE = "選択: (50, 40) 200×150"


class Checks:
    def __init__(
        self, app: pathlib.Path, work: pathlib.Path, recorder: Recorder
    ) -> None:
        self.app, self.work, self.recorder = app, work, recorder
        self.add = recorder.add
        self.source = write_image(work / "source" / "map.png", SOURCE)

    def launch(self, *files: pathlib.Path) -> Gv:
        return Gv(self.app, self.recorder.directory, *files)

    def primary_monitor(self) -> str:
        return next(
            name for name, info in monitors().items() if info["rect"][:2] == (0, 0)
        )

    def selection(self) -> None:
        monitor = self.primary_monitor()
        for percent in (100, 125, 150):
            set_scale(monitor, percent)
            with self.launch(self.source) as gv:
                gv.bring_to_front()
                _, difference, origin = gv.show_actual_size(
                    SOURCE, f"selection-{percent}-original"
                )
                self.add(
                    f"{percent}%: 等倍の表示が元画像と一致",
                    difference == 0 and gv.dpi == percent * 96 // 100,
                    max_difference=difference,
                    dpi=gv.dpi,
                )
                gv.drag_selection(origin, SELECTION)
                shot = gv.screenshot(f"selection-{percent}-selected")
                columns, rows = self.frame_position(shot, origin)
                x, y, width, height = SELECTION
                self.add(
                    f"{percent}%: 選択枠がドラッグ位置と一致",
                    SELECTION_TITLE in gv.title
                    and self.is_frame(columns, x, x + width)
                    and self.is_frame(rows, y, y + height),
                    title=gv.title,
                    frame_columns=columns[:20],
                    frame_rows=rows[:20],
                )
                gv.menu("画像のトリミング")
                saved = gv.save_png(self.recorder.directory / f"crop-{percent}.png")
                expected = SOURCE[y : y + height, x : x + width]
                self.add(
                    f"{percent}%: 保存したPNGが選択範囲と一致",
                    saved.shape == (height, width, 4)
                    and bool((saved[..., :3] == expected).all())
                    and bool((saved[..., 3] == 255).all()),
                    shape=saved.shape,
                )
        set_scale(monitor, 100)

    @staticmethod
    def frame_position(
        shot: np.ndarray, origin: tuple[int, int]
    ) -> tuple[list[int], list[int]]:
        x, y = origin
        changed = np.abs(shot[y : y + 300, x : x + 400] - SOURCE).max(-1) > 8
        return (
            np.flatnonzero(changed[SELECTION[1] + 30]).tolist(),
            np.flatnonzero(changed[:, SELECTION[0] + 40]).tolist(),
        )

    @staticmethod
    def is_frame(positions: list[int], start: int, end: int) -> bool:
        near = [
            [abs(position + 0.5 - edge) <= 2.5 for position in positions]
            for edge in (start, end)
        ]
        return (
            all(a or b for a, b in zip(*near, strict=True))
            and any(near[0])
            and any(near[1])
        )

    def scale_change(self) -> None:
        primary = self.primary_monitor()
        with self.launch(self.source) as gv:
            gv.move(60, 60, 700, 500)
            gv.bring_to_front()
            for percent in (150, 100):
                self.follow(
                    gv,
                    f"表示中に{percent}%へ変更",
                    f"runtime-{percent}",
                    percent,
                    functools.partial(set_scale, primary, percent),
                )
        others = [name for name in monitors() if name != primary]
        if not others:
            self.add(
                "モニター間の移動（未確認: 仮想モニターを追加できず、モニターが1台）",
                None,
            )
            return
        set_scale(others[0], 150)
        with self.launch(self.source) as gv:
            gv.move(60, 60, 700, 500)
            gv.bring_to_front()
            for name, percent in ((others[0], 150), (primary, 100)):
                left, top, right, _ = monitors()[name]["rect"]
                self.follow(
                    gv,
                    f"{percent}%のモニターへ移動",
                    f"move-{percent}",
                    percent,
                    functools.partial(
                        self.drag_title_bar, gv, ((left + right) // 2, top + 90)
                    ),
                )
        set_scale(others[0], 100)

    @staticmethod
    def drag_title_bar(gv: Gv, target: tuple[int, int]) -> None:
        left, top, right, _ = gv.rect()
        drag(((left + right) // 2, top + 14), target, 40)

    def follow(
        self,
        gv: Gv,
        label: str,
        shot_name: str,
        percent: int,
        action: collections.abc.Callable[[], None],
    ) -> None:
        before, before_dpi = gv.rect(), gv.dpi
        action()
        time.sleep(1)
        after, after_dpi = gv.rect(), gv.dpi
        ratio = (after[2] - after[0]) / (before[2] - before[0])
        _, difference, origin = gv.show_actual_size(SOURCE, shot_name)
        self.add(
            f"{label}: ウィンドウの大きさと等倍の表示が追従",
            before_dpi != after_dpi == percent * 96 // 100
            and abs(ratio - after_dpi / before_dpi) < 0.02
            and difference == 0,
            dpi=(before_dpi, after_dpi),
            width_ratio=ratio,
            max_difference=difference,
        )
        gv.drag_selection(origin, SELECTION)
        self.add(
            f"{label}: 選択がドラッグ位置と一致",
            SELECTION_TITLE in gv.title,
            title=gv.title,
        )
        gv.menu("選択範囲を取り消し")

    def archive(self) -> None:
        folder = self.work / "archive"
        pages = {
            f"{number}ページ.png": coordinate_image(blue)
            for number, blue in ((1, 40), (2, 80), (10, 120))
        }
        book = folder / "book.zip"
        for name, pixels in pages.items():
            write_image(folder / "pages" / name, pixels)
        with zipfile.ZipFile(book, "w") as archive:
            archive.writestr("メモ.txt", "画像ではないファイル")
            for name in reversed(pages):
                archive.write(folder / "pages" / name, name)
        with self.launch(book) as gv:
            gv.bring_to_front()
            for index, (name, pixels) in enumerate(pages.items(), 1):
                if index > 1:
                    press(VK_RIGHT)
                position = f"{name} [{index}/{len(pages)}]"
                wait_for(functools.partial(gv.shows, position))
                time.sleep(1)
                _, difference, _ = gv.show_actual_size(pixels, f"archive-{index}")
                self.add(
                    f"ZIPの{index}枚目が自然順で表示される",
                    position in gv.title and difference == 0,
                    title=gv.title,
                    max_difference=difference,
                )
        broken = folder / "broken.zip"
        broken.write_bytes(book.read_bytes()[:100])
        with self.launch(broken) as gv:
            shown = wait_for(lambda: gv.title.startswith("ぐらびゅ - エラー:"))
            gv.screenshot("archive-broken")
            self.add(
                "壊れたZIPは、応答を保ったままタイトルバーにエラーを示す",
                shown and gv.responds(),
                title=gv.title,
            )

    def clipboard(self) -> None:
        with self.launch(self.source) as gv:
            gv.bring_to_front()
            gv.menu("画像をコピー")
            copied = PIL.ImageGrab.grabclipboard()
            assert isinstance(copied, PIL.Image.Image), (
                f"クリップボードに画像がない: {copied!r}"
            )
            pixels = np.asarray(copied.convert("RGB")).astype(int)
            self.add(
                "コピーした画像が元画像と一致",
                pixels.shape == SOURCE.shape and bool((pixels == SOURCE).all()),
                shape=pixels.shape,
            )
        red, translucent_blue = (255, 0, 0, 255), (0, 0, 255, 128)
        with self.launch() as gv:
            set_clipboard_dib(red, translucent_blue)
            gv.bring_to_front()
            gv.menu("クリップボードから貼り付け", 2)
            left_half = np.full((100, 50, 3), red[:3])
            shown, _, _ = gv.show_actual_size(
                np.hstack([left_half, left_half]), "clipboard-paste"
            )
            # 半透明の青は市松模様の2色が透ける。青は255のまま、赤・緑が背景の約半分になる。 (pyfltr: allow-comment)
            colors = np.unique(shown[2:98, 52:98].reshape(-1, 3), axis=0).tolist()
            self.add(
                "貼り付けた画像の表示が色と不透明度のとおり",
                bool((shown[2:98, 2:48] == red[:3]).all())
                and len(colors) == 2
                and all(r == g > 50 and abs(b - (128 + r)) <= 2 for r, g, b in colors),
                title=gv.title,
                translucent_colors=colors[:10],
            )
            saved = gv.save_png(self.recorder.directory / "pasted.png")
            self.add(
                "貼り付けた画像の保存が色と不透明度のとおり",
                saved.shape == (100, 100, 4)
                and bool((saved[:, :50] == red).all())
                and bool((saved[:, 50:] == translucent_blue).all()),
                shape=saved.shape,
            )


def set_clipboard_dib(left: Rect, right: Rect) -> None:
    header = bytearray(124)
    bitfields, srgb = 3, 0x73524742
    struct.pack_into(
        "<IiiHHII", header, 0, len(header), 100, 100, 1, 32, bitfields, 40000
    )
    struct.pack_into("<IIIII", header, 40, 0xFF0000, 0xFF00, 0xFF, 0xFF000000, srgb)
    row = b"".join(bytes((b, g, r, a)) * 50 for r, g, b, a in (left, right))
    data = bytes(header) + row * 100
    movable = 2
    memory = kernel32.GlobalAlloc(movable, len(data))
    ctypes.memmove(kernel32.GlobalLock(memory), data, len(data))
    kernel32.GlobalUnlock(memory)
    owner = user32.CreateWindowExW(
        0, "STATIC", None, 0, 0, 0, 0, 0, None, None, None, None
    )
    try:
        assert wait_for(lambda: user32.OpenClipboard(owner), 5), (
            "クリップボードを開けない"
        )
        user32.EmptyClipboard()
        stored = user32.SetClipboardData(CF_DIB, memory)
        user32.CloseClipboard()
        assert stored, "クリップボードへ置けない"
    finally:
        user32.DestroyWindow(owner)


def main() -> None:
    parser = argparse.ArgumentParser(
        description="ぐらびゅの配布版を画面から操作し、画面と保存結果を記録する。"
    )
    parser.add_argument(
        "--app",
        type=pathlib.Path,
        required=True,
        help="配布ZIPを展開した直後のフォルダー",
    )
    parser.add_argument(
        "--tag", required=True, help="確かめるバージョンのタグ（v1.2.3の形）"
    )
    parser.add_argument(
        "--output",
        type=pathlib.Path,
        required=True,
        help="証拠を書き出す、まだないフォルダー",
    )
    args = parser.parse_args()
    app, output = args.app.resolve(), args.output.resolve()

    recorder = Recorder(output)
    shown_version = subprocess.run(
        [app / "ぐらびゅ.exe", "--help"],
        capture_output=True,
        encoding="utf-8",
        check=True,
        timeout=30,
    ).stdout.partition("\n")[0]
    same_version = shown_version.startswith(f"ぐらびゅ {args.tag} ")
    recorder.add("起動したバージョンが指定と一致", same_version, shown=shown_version)
    if not same_version:
        sys.exit(
            "指定と違うバージョンのため、操作せずに終える。配布ZIPの中身を確かめる。"
        )
    extracted = sorted(path.name for path in app.iterdir())
    recorder.add(
        "設定・キー設定・ブックマークのない状態から始まる",
        not {"ぐらびゅ.toml", "ぐらびゅ.keys.toml", "bookmarks"} & set(extracted),
        files=extracted,
    )
    for name in monitors():
        with contextlib.suppress(AssertionError):
            set_resolution(name, 1920, 1080)
    recorder.add("モニター", None, monitors=monitors())

    checks = Checks(app, app.parent / "work", recorder)
    for check in (
        checks.selection,
        checks.scale_change,
        checks.archive,
        checks.clipboard,
    ):
        try:
            check()
        except Exception as error:  # noqa: BLE001  # pylint: disable=broad-exception-caught
            traceback.print_exc()
            recorder.add(
                f"{check.__name__}: 操作を続けられない", False, error=repr(error)
            )
            PIL.ImageGrab.grab(all_screens=True).save(
                output / f"error-{check.__name__}.png"
            )

    failed = recorder.failed()
    print("不一致:", failed or "なし")
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
