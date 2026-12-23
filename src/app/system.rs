use std::path::PathBuf;

use anyhow::{Context as _, Result};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::discard::{self, confirm_discard};
use super::{AppWindow, next_action};

fn ensure_dir(dir: PathBuf) -> Result<PathBuf> {
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("フォルダを作成できませんでした: {}", dir.display()))?;
    Ok(dir)
}

// 本文の自動の折り返しは括弧の途中でも改行するため、長い本文は語の切れ目に`\n`を入れ、文言を変えたら実描画で確かめる。 (pyfltr: allow-comment)
const SHELL_REGISTER_MESSAGE: &str =
    "ファイル関連付け・コンテキストメニュー・\n「送る」を登録しますか？";
const SHELL_UNREGISTER_MESSAGE: &str =
    "ファイル関連付け・コンテキストメニュー・\n「送る」を解除しますか？";

fn confirm(
    hwnd: windows::Win32::Foundation::HWND,
    title: &str,
    message: &str,
    confirm_label: &str,
) -> bool {
    crate::ui::confirm_dialog::show_confirm_dialog(hwnd, title, message, confirm_label)
        .unwrap_or_else(|e| {
            crate::util::show_error_box(
                hwnd,
                title,
                "確認ダイアログの表示に失敗しました",
                next_action::DIALOG_RETRY,
                Some(&format!("{e:#}")),
            );
            false
        })
}

impl AppWindow {
    pub(crate) fn check_for_update(&mut self) {
        let hwnd = self.hwnd;
        let prompt = self.discard_all_prompt(discard::UPDATE);
        self.defer_modal(
            move || {
                let prev_cursor = unsafe { SetCursor(LoadCursorW(None, IDC_WAIT).ok()) };

                let result = crate::updater::check_for_update();

                unsafe {
                    let _ = SetCursor(Some(prev_cursor));
                }

                match result {
                    Err(e) => crate::util::show_error_box(
                        hwnd,
                        "アップデート確認",
                        "更新の確認に失敗しました",
                        "ネットワーク接続を確認して「アップデートを確認...」を再実行してください。\
                         繰り返し失敗する場合は、ホームページ（https://github.com/ak110/gv）の\
                         Releasesから最新バージョンを入手してください",
                        Some(&format!("{e:#}")),
                    ),
                    Ok(info) if !info.is_newer => unsafe {
                        crate::util::show_message_box(
                            hwnd,
                            "アップデート確認",
                            &format!("最新バージョンです (v{})", info.current_version),
                            MB_OK | MB_ICONINFORMATION,
                        );
                    },
                    Ok(info) => {
                        let confirmed = confirm(
                            hwnd,
                            "アップデート確認",
                            &format!(
                                "v{} が利用可能です (現在: v{})。\n更新しますか？",
                                info.latest_version, info.current_version
                            ),
                            "更新する",
                        ) && confirm_discard(hwnd, prompt.as_ref());

                        if confirmed {
                            let prev = unsafe { SetCursor(LoadCursorW(None, IDC_WAIT).ok()) };

                            match crate::updater::perform_update(&info) {
                                Ok(true) => {
                                    unsafe {
                                        let _ = SetCursor(Some(prev));
                                        let _ = DestroyWindow(hwnd);
                                    }
                                }
                                Ok(false) => unsafe {
                                    let _ = SetCursor(Some(prev));
                                },
                                Err(e) => {
                                    unsafe {
                                        let _ = SetCursor(Some(prev));
                                    }
                                    crate::util::show_error_box(
                                        hwnd,
                                        "アップデート",
                                        "更新に失敗しました",
                                        "現在のバージョンのまま使い続けられます。\
                                         ネットワーク接続と実行ファイルのフォルダへの書き込み権限を確認し、\
                                         「アップデートを確認...」を再実行してください",
                                        Some(&format!("{e:#}")),
                                    );
                                }
                            }
                        }
                    }
                }
            },
            |_, ()| {},
        );
    }

    pub(crate) fn action_register_shell(&mut self) {
        let hwnd = self.hwnd;
        self.defer_modal(
            move || {
                if !confirm(hwnd, "シェル統合", SHELL_REGISTER_MESSAGE, "登録する") {
                    return;
                }

                match crate::shell::register_all() {
                    Ok(()) => unsafe {
                        crate::util::show_message_box(
                            hwnd,
                            "シェル統合",
                            "シェル統合を登録しました。",
                            MB_OK | MB_ICONINFORMATION,
                        );
                    },
                    Err(e) => crate::util::show_error_box(
                        hwnd,
                        "シェル統合",
                        "シェル統合の登録に失敗しました",
                        "「シェル統合を登録...」を再実行するか、コマンドプロンプトで\
                         「ぐらびゅ.exe --register」を実行してください",
                        Some(&format!("{e:#}")),
                    ),
                }
            },
            |_, ()| {},
        );
    }

    pub(crate) fn action_unregister_shell(&mut self) {
        let hwnd = self.hwnd;
        self.defer_modal(
            move || {
                if !confirm(hwnd, "シェル統合", SHELL_UNREGISTER_MESSAGE, "解除する") {
                    return;
                }

                match crate::shell::unregister_all() {
                    Ok(()) => unsafe {
                        crate::util::show_message_box(
                            hwnd,
                            "シェル統合",
                            "シェル統合を解除しました。",
                            MB_OK | MB_ICONINFORMATION,
                        );
                    },
                    Err(e) => crate::util::show_error_box(
                        hwnd,
                        "シェル統合",
                        "シェル統合の解除に失敗しました",
                        "「シェル統合を解除...」を再実行するか、コマンドプロンプトで\
                         「ぐらびゅ.exe --unregister」を実行してください",
                        Some(&format!("{e:#}")),
                    ),
                }
            },
            |_, ()| {},
        );
    }

    pub(crate) fn action_open_exe_folder(&mut self) {
        self.open_folder_in_explorer("実行ファイルのフォルダを開く操作", crate::paths::exe_dir());
    }

    pub(crate) fn action_open_bookmark_folder(&mut self) {
        let dir = ensure_dir(crate::bookmark::bookmark_dir());
        self.open_folder_in_explorer("ブックマークフォルダを開く操作", dir);
    }

    pub(crate) fn action_open_spi_folder(&mut self) {
        let dir = self
            .susie_plugin_dir
            .clone()
            .context("Susieプラグインの配置を解決できませんでした")
            .and_then(ensure_dir);
        self.open_folder_in_explorer("spiフォルダを開く操作", dir);
    }

    fn open_folder_in_explorer(&mut self, operation: &str, dir: Result<PathBuf>) {
        if let Some(dir) = self.take_success(operation, next_action::FOLDER_CREATE, dir.map(Some)) {
            self.open_in_explorer(&dir);
        }
    }

    pub(crate) fn action_open_temp_folder(&mut self) {
        let dir = std::env::temp_dir();
        self.open_in_explorer(&dir);
    }

    pub(crate) fn action_open_homepage(&mut self) {
        let hwnd = self.hwnd;
        self.defer_call(
            move || {
                let url = windows::core::w!("https://github.com/ak110/gv");
                let result = unsafe {
                    windows::Win32::UI::Shell::ShellExecuteW(
                        Some(hwnd),
                        windows::core::PCWSTR::null(),
                        url,
                        windows::core::PCWSTR::null(),
                        windows::core::PCWSTR::null(),
                        SW_SHOWNORMAL,
                    )
                };
                result.0 as isize
            },
            |app, code| {
                // ShellExecuteW は戻り値が32以下の場合エラー（WinSDK仕様）
                if code <= 32 {
                    app.show_error_title(
                        "ブラウザの起動に失敗しました",
                        next_action::BROWSER,
                        Some(&format!("ShellExecuteWの戻り値 {code}")),
                    );
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_confirm_messages_break_lines_outside_brackets() {
        for message in [SHELL_REGISTER_MESSAGE, SHELL_UNREGISTER_MESSAGE] {
            let lines: Vec<_> = message.split('\n').collect();
            assert!(lines.len() >= 2, "{message}");
            for line in lines {
                assert_eq!(
                    line.matches('「').count(),
                    line.matches('」').count(),
                    "{line}"
                );
            }
        }
    }
}
