use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, INFINITE, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
    STARTUPINFOW, WaitForSingleObject,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

static BENCH_MODE: AtomicBool = AtomicBool::new(false);

#[allow(dead_code)]
pub const ISOLATED_ENV_VAR: &str = "GV_TEST_ISOLATED_DESKTOP";

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowStationW(
        name: *const u16,
        flags: u32,
        access: u32,
        security: *const c_void,
    ) -> *mut c_void;
    safe fn SetProcessWindowStation(station: *mut c_void) -> BOOL;
    safe fn GetProcessWindowStation() -> *mut c_void;
    safe fn CloseWindowStation(station: *mut c_void) -> BOOL;
    fn CreateDesktopW(
        name: *const u16,
        device: *const u16,
        mode: *const c_void,
        flags: u32,
        access: u32,
        security: *const c_void,
    ) -> *mut c_void;
    safe fn CloseDesktop(desktop: *mut c_void) -> BOOL;
    safe fn GetThreadDesktop(thread_id: u32) -> *mut c_void;
    fn GetUserObjectInformationW(
        obj: *mut c_void,
        index: i32,
        info: *mut c_void,
        len: u32,
        needed: *mut u32,
    ) -> BOOL;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    safe fn GetCommandLineW() -> *const u16;
    safe fn GetCurrentProcessId() -> u32;
    safe fn GetCurrentThreadId() -> u32;
    safe fn GetLastError() -> u32;
    fn GetModuleFileNameW(module: *mut c_void, buf: *mut u16, size: u32) -> u32;
    fn GetEnvironmentVariableW(name: *const u16, buf: *mut u16, size: u32) -> u32;
    fn SetEnvironmentVariableW(name: *const u16, value: *const u16) -> BOOL;
    safe fn GetStdHandle(std_handle: u32) -> *mut c_void;
    fn WriteFile(
        file: *mut c_void,
        buf: *const u8,
        len: u32,
        written: *mut u32,
        overlapped: *mut c_void,
    ) -> BOOL;
    safe fn CloseHandle(handle: *mut c_void) -> BOOL;
    safe fn ExitProcess(exit_code: u32) -> !;
}

fn to_wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn fail_and_exit(step: &str, err: u32) -> ! {
    const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
    let msg = format!(
        "テスト用デスクトップの隔離に失敗したため実行を中止しました ({step}: Win32 error={err})。\n\
         ユーザーの画面で試験を動かさないよう終了します。権限やデスクトップ資源を確認して再実行してください。\n"
    );
    let handle = GetStdHandle(STD_ERROR_HANDLE);
    if !handle.is_null() && handle as isize != -1 {
        let mut written = 0u32;
        let bytes = msg.as_bytes();
        // SAFETY: bytesは有効なスライスであり、writtenは書き込み可能なローカル変数である。
        unsafe {
            let _ = WriteFile(
                handle,
                bytes.as_ptr(),
                u32::try_from(bytes.len()).unwrap_or(0),
                &raw mut written,
                std::ptr::null_mut(),
            );
        }
    }
    ExitProcess(1)
}

fn read_wide_nul(ptr: *const u16) -> Vec<u16> {
    if ptr.is_null() {
        return vec![0];
    }
    let mut len = 0usize;
    // SAFETY: GetCommandLineWが返すNUL終端UTF-16文字列を読み取る。
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let mut buf = std::slice::from_raw_parts(ptr, len).to_vec();
        buf.push(0);
        buf
    }
}

fn command_line_is_benchmark(cmd_wide: &[u16]) -> bool {
    let end = cmd_wide
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(cmd_wide.len());
    let text = String::from_utf16_lossy(&cmd_wide[..end]);
    text.contains("display_benchmark") || text.contains("large_image_memory_benchmark")
}

fn env_is_set(name: &str) -> bool {
    let key = to_wide_nul(name);
    let mut buf = [0u16; 4];
    // SAFETY: keyはNUL終端UTF-16文字列、bufは4要素の書き込み可能バッファである。
    unsafe { GetEnvironmentVariableW(key.as_ptr(), buf.as_mut_ptr(), 4) != 0 }
}

fn try_user_object_name(handle: *mut c_void) -> Option<String> {
    const UOI_NAME: i32 = 2;
    if handle.is_null() {
        return None;
    }
    let mut buf = [0u16; 256];
    let mut needed = 0u32;
    // SAFETY: bufは書き込み可能な256個のu16バッファで、サイズをバイト数で渡している。
    let ok = unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            buf.as_mut_ptr().cast(),
            u32::try_from(std::mem::size_of_val(&buf)).unwrap_or(0),
            &raw mut needed,
        )
    };
    if !ok.as_bool() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

extern "C" fn init_isolated_desktop() {
    let mut cmd_wide = read_wide_nul(GetCommandLineW());
    if command_line_is_benchmark(&cmd_wide) {
        BENCH_MODE.store(true, Ordering::Release);
        return;
    }
    if env_is_set(ISOLATED_ENV_VAR) {
        return;
    }

    const GENERIC_ALL: u32 = 0x1000_0000;
    let pid = GetCurrentProcessId();
    let fallback_station_wide = to_wide_nul(&format!("gv_test_winsta_{pid}"));
    let desktop_name = "gv_test_desk";
    let desktop_wide = to_wide_nul(desktop_name);
    let env_key = to_wide_nul(ISOLATED_ENV_VAR);

    let mut exe_buf = vec![0u16; 32_768];
    // SAFETY: exe_bufは32768個の書き込み可能u16バッファである。
    let exe_len = unsafe {
        GetModuleFileNameW(
            std::ptr::null_mut(),
            exe_buf.as_mut_ptr(),
            u32::try_from(exe_buf.len()).unwrap_or(0),
        )
    };
    if exe_len == 0 {
        fail_and_exit("GetModuleFileNameW", GetLastError());
    }

    let orig_station = GetProcessWindowStation();
    let null: *const c_void = std::ptr::null();
    // SAFETY: 各UTF-16バッファは呼び出し中生存し、CreateProcessWはSTARTUPINFOW.lpDesktopに専用ステーション・デスクトップを指定して自身を再起動する。
    unsafe {
        // 非昇格権限では名前なしCreateWindowStationW(NULL)が成功し、昇格セッションでは名前付きが必要になるため順に試す。 (pyfltr: allow-comment)
        let mut station = CreateWindowStationW(null.cast(), 0, GENERIC_ALL, null);
        if station.is_null() {
            station = CreateWindowStationW(fallback_station_wide.as_ptr(), 0, GENERIC_ALL, null);
        }
        if station.is_null() {
            fail_and_exit("CreateWindowStationW", GetLastError());
        }
        let Some(actual_station_name) = try_user_object_name(station) else {
            let err = GetLastError();
            let _ = CloseWindowStation(station);
            fail_and_exit("GetUserObjectInformationW(station)", err);
        };
        if !SetProcessWindowStation(station).as_bool() {
            let err = GetLastError();
            let _ = CloseWindowStation(station);
            fail_and_exit("SetProcessWindowStation", err);
        }
        let desktop = CreateDesktopW(
            desktop_wide.as_ptr(),
            null.cast(),
            null,
            0,
            GENERIC_ALL,
            null,
        );
        if !orig_station.is_null() {
            let _ = SetProcessWindowStation(orig_station);
        }
        if desktop.is_null() {
            let err = GetLastError();
            let _ = CloseWindowStation(station);
            fail_and_exit("CreateDesktopW", err);
        }

        let mut lp_desktop_wide = to_wide_nul(&format!("{actual_station_name}\\{desktop_name}"));
        let _ = SetEnvironmentVariableW(env_key.as_ptr(), lp_desktop_wide.as_ptr());

        let startup = STARTUPINFOW {
            cb: u32::try_from(std::mem::size_of::<STARTUPINFOW>()).unwrap_or(0),
            lpDesktop: PWSTR(lp_desktop_wide.as_mut_ptr()),
            ..Default::default()
        };
        let mut proc_info = PROCESS_INFORMATION::default();
        let created = CreateProcessW(
            PCWSTR(exe_buf.as_ptr()),
            Some(PWSTR(cmd_wide.as_mut_ptr())),
            None,
            None,
            true,
            PROCESS_CREATION_FLAGS(0),
            None,
            PCWSTR::null(),
            &raw const startup,
            &raw mut proc_info,
        );
        if let Err(err) = created {
            let _ = SetEnvironmentVariableW(env_key.as_ptr(), std::ptr::null());
            let _ = CloseDesktop(desktop);
            let _ = CloseWindowStation(station);
            fail_and_exit("CreateProcessW", err.code().0 as u32);
        }

        let _ = WaitForSingleObject(proc_info.hProcess, INFINITE);
        let mut exit_code = 1u32;
        let _ = GetExitCodeProcess(proc_info.hProcess, &raw mut exit_code);
        let _ = CloseHandle(proc_info.hThread.0);
        let _ = CloseHandle(proc_info.hProcess.0);
        let _ = CloseDesktop(desktop);
        let _ = CloseWindowStation(station);
        ExitProcess(exit_code);
    }
}

/// テストバイナリ起動直後（main前）に、専用ウィンドウステーションとデスクトップをlpDesktopに指定して自身を再起動する。 (pyfltr: allow-comment)
// SAFETY: Windows MSVCの.CRT$XCUセクションにextern "C" fn()を配置し、CRT初期化後・main前に1回だけ呼び出されるABIと実行順序の前提を満たす。
#[used]
#[unsafe(link_section = ".CRT$XCU")]
static INIT_ISOLATED_DESKTOP: extern "C" fn() = init_isolated_desktop;

#[allow(dead_code)]
pub fn current_window_station_name() -> String {
    try_user_object_name(GetProcessWindowStation()).expect("GetProcessWindowStation failed")
}

#[allow(dead_code)]
pub fn current_desktop_name() -> String {
    try_user_object_name(GetThreadDesktop(GetCurrentThreadId())).expect("GetThreadDesktop failed")
}

pub fn assert_isolated_desktop() {
    if BENCH_MODE.load(Ordering::Acquire) {
        return;
    }
    let station = current_window_station_name();
    let desktop = current_desktop_name();
    assert!(
        !station.eq_ignore_ascii_case("WinSta0"),
        "テストがユーザーの対話ウィンドウステーション上で動いています: station={station}, desktop={desktop}"
    );
    assert_eq!(
        desktop, "gv_test_desk",
        "テストスレッドが専用デスクトップ上で動いていません: station={station}, desktop={desktop}"
    );
}
