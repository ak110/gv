use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, HWND, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

/// GitHub Pages経由のバージョン情報URL(APIレートリミット回避) (pyfltr: allow-comment)
const VERSION_URL: &str = "https://ak110.github.io/gv/version.json";

/// 呼び出し元はUIスレッドで待つため、ureqの既定（時間切れなし）では通信の停滞でウィンドウが応答しなくなる。 (pyfltr: allow-comment)
const VERSION_CHECK_TIMEOUT: Duration = Duration::from_secs(15);

const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// 低速回線でも完了できるよう全体には上限を置かず、通信の停滞だけを打ち切る。 (pyfltr: allow-comment)
const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// ureqの既定上限（10MB）を超えた配布物でも更新でき、異常な応答でディスクを埋めない値にする。 (pyfltr: allow-comment)
const DOWNLOAD_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// 公開済みの古い版が新しい実行ファイルを起動する時の公開契約。 (pyfltr: allow-comment)
/// `--pid`・`--target`・`--work-dir`・`--extra`を含め、将来の版でも互換性を保つ。 (pyfltr: allow-comment)
pub const APPLY_UPDATE_ARG: &str = "--apply-update";

const WAIT_EXIT_TIMEOUT: Duration = Duration::from_secs(30);
const RENAME_RETRY_COUNT: usize = 10;
const RENAME_RETRY_INTERVAL: Duration = Duration::from_millis(100);

const NEXT_ACTION_RETRY: &str = "他のぐらびゅや関連ファイルを閉じ、保存先の権限と空き容量を確認してからもう一度更新してください";
const NEXT_ACTION_CLOSE_OTHERS: &str =
    "実行中の他のぐらびゅをすべて閉じてから、もう一度更新してください";
const NEXT_ACTION_RESTORE_OLD: &str =
    "ぐらびゅ.exe.oldを削除せず、ぐらびゅを終了してからぐらびゅ.exeへ名前を戻してください";
const NEXT_ACTION_RESTORE_EXTRA: &str = "付属ファイルの.gv_update_bakを削除せず、使用中のアプリを閉じてから元のファイル名へ戻してください（実行ファイルも必要に応じてぐらびゅ.exe.oldから戻してください）";
const NEXT_ACTION_START_MANUALLY: &str =
    "更新ファイルの配置は完了しています。ぐらびゅ.exeを手動で起動してください";

fn version_check_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(VERSION_CHECK_TIMEOUT))
        .build()
        .new_agent()
}

fn download_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_resolve(Some(DOWNLOAD_CONNECT_TIMEOUT))
        .timeout_connect(Some(DOWNLOAD_CONNECT_TIMEOUT))
        .timeout_send_request(Some(DOWNLOAD_CONNECT_TIMEOUT))
        .timeout_recv_response(Some(DOWNLOAD_CONNECT_TIMEOUT))
        .timeout_per_read(Some(DOWNLOAD_STALL_TIMEOUT))
        .build()
        .new_agent()
}

pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub download_url: String,
    pub is_newer: bool,
}

pub fn check_for_update() -> Result<UpdateInfo> {
    let current_version = env!("CARGO_PKG_VERSION").to_string();

    let body = version_check_agent()
        .get(VERSION_URL)
        .header("User-Agent", &format!("gv/{current_version}"))
        .call()
        .context("バージョン情報の取得失敗")?
        .body_mut()
        .read_to_string()
        .context("レスポンス読み込み失敗")?;
    parse_update_info(&body, &current_version)
}

fn parse_update_info(body: &str, current_version: &str) -> Result<UpdateInfo> {
    let response: serde_json::Value = serde_json::from_str(body).context("JSONパース失敗")?;

    let tag = response["tag_name"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("tag_nameが見つからない"))?;
    let latest_version = tag.strip_prefix('v').unwrap_or(tag).to_string();

    let download_url = response["download_url"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("download_urlが見つからない"))?
        .to_string();

    let is_newer = match (
        parse_version(current_version),
        parse_version(&latest_version),
    ) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    };

    Ok(UpdateInfo {
        current_version: current_version.to_string(),
        latest_version,
        download_url,
        is_newer,
    })
}

pub fn perform_update(info: &UpdateInfo) -> Result<bool> {
    let exe_path = crate::paths::exe_path()?;
    let temp_dir = crate::temp_cleanup::create_temp_dir(crate::temp_cleanup::TempPurpose::Update)
        .context("更新用の一時フォルダを作成できませんでした")?;
    let result = prepare_update(info, &exe_path, &temp_dir);
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&temp_dir);
    }
    result
}

fn prepare_update(info: &UpdateInfo, exe_path: &Path, temp_dir: &Path) -> Result<bool> {
    prepare_update_with(info, exe_path, temp_dir, |staged, target, work, extras| {
        launch_updater_exe(staged, target, work, extras, std::process::id())
    })
}

fn prepare_update_with(
    info: &UpdateInfo,
    exe_path: &Path,
    temp_dir: &Path,
    launch: impl FnOnce(&Path, &Path, &Path, &[PathBuf]) -> Result<()>,
) -> Result<bool> {
    let download_path = temp_dir.join("download");
    download_file(&info.download_url, &download_path)?;

    let extracted = if Path::new(&info.download_url)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        extract_files_from_zip(&download_path, temp_dir)?
    } else {
        let dest = temp_dir.join("update.exe");
        std::fs::rename(&download_path, &dest).context("ダウンロードファイルのリネーム失敗")?;
        ExtractedFiles {
            exe_path: dest,
            extra_files: Vec::new(),
        }
    };

    if exe_path.is_file() {
        cleanup_old_exe_at(exe_path);
    }

    launch(
        &extracted.exe_path,
        exe_path,
        temp_dir,
        &extracted.extra_files,
    )?;

    Ok(true)
}

fn download_file(url: &str, dest: &Path) -> Result<()> {
    let mut response = download_agent()
        .get(url)
        .header("User-Agent", &format!("gv/{}", env!("CARGO_PKG_VERSION")))
        .call()
        .context("ダウンロード失敗")?;
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(DOWNLOAD_MAX_BYTES)
        .reader();
    let mut file = std::fs::File::create(dest).context("ダウンロードファイル作成失敗")?;
    std::io::copy(&mut reader, &mut file).context("ダウンロードデータの受信・書き込み失敗")?;
    Ok(())
}

struct ExtractedFiles {
    exe_path: PathBuf,
    extra_files: Vec<PathBuf>,
}

fn extract_files_from_zip(zip_path: &Path, temp_dir: &Path) -> Result<ExtractedFiles> {
    let file = std::fs::File::open(zip_path).context("ZIPファイルオープン失敗")?;
    let mut archive = zip::ZipArchive::new(file).context("ZIPアーカイブ読み込み失敗")?;

    let mut exe_path = None;
    let mut extra_files = Vec::new();

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).context("ZIPエントリ取得失敗")?;
        if entry.is_dir() {
            continue;
        }
        let entry_name = entry.name().context("ZIPエントリ名の取得失敗")?;
        let file_name = Path::new(entry_name.as_ref())
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if file_name.is_empty() {
            continue;
        }

        let lower = file_name.to_lowercase();
        if lower == "ぐらびゅ.exe" {
            let dest = temp_dir.join("update.exe");
            let mut out = std::fs::File::create(&dest).context("展開先ファイル作成失敗")?;
            std::io::copy(&mut entry, &mut out).context("ZIPエントリ展開失敗")?;
            exe_path = Some(dest);
        } else {
            let dest = temp_dir.join(&file_name);
            let mut out = std::fs::File::create(&dest).context("展開先ファイル作成失敗")?;
            std::io::copy(&mut entry, &mut out).context("ZIPエントリ展開失敗")?;
            extra_files.push(dest);
        }
    }

    let exe_path = exe_path.ok_or_else(|| anyhow::anyhow!("ZIP内にぐらびゅ.exeが見つからない"))?;
    Ok(ExtractedFiles {
        exe_path,
        extra_files,
    })
}

fn build_apply_update_args(
    pid: u32,
    target_exe: &Path,
    work_dir: &Path,
    extra_files: &[PathBuf],
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--pid"),
        OsString::from(pid.to_string()),
        OsString::from("--target"),
        target_exe.as_os_str().to_owned(),
        OsString::from("--work-dir"),
        work_dir.as_os_str().to_owned(),
    ];
    for extra in extra_files {
        if let Some(name) = extra.file_name() {
            args.push(OsString::from("--extra"));
            args.push(name.to_owned());
        }
    }
    args
}

fn launch_updater_exe(
    staged_exe: &Path,
    target_exe: &Path,
    work_dir: &Path,
    extra_files: &[PathBuf],
    pid: u32,
) -> Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;

    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let args = build_apply_update_args(pid, target_exe, work_dir, extra_files);
    let mut command = std::process::Command::new(staged_exe);
    command
        .arg(APPLY_UPDATE_ARG)
        .args(&args)
        .current_dir(work_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_BREAKAWAY_FROM_JOB);

    if command.spawn().is_err() {
        command
            .creation_flags(0)
            .spawn()
            .context("新しい実行ファイルの起動失敗")?;
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct ApplyUpdateArgs {
    pid: u32,
    staged_exe: PathBuf,
    target_exe: PathBuf,
    work_dir: PathBuf,
    extra_names: Vec<OsString>,
    no_ui: bool,
}

fn parse_apply_update_args(args: &[OsString], staged_exe: PathBuf) -> Result<ApplyUpdateArgs> {
    let mut pid: Option<u32> = None;
    let mut target_exe: Option<PathBuf> = None;
    let mut work_dir: Option<PathBuf> = None;
    let mut extra_names = Vec::new();
    let mut no_ui = false;

    let mut i = 0;
    while i < args.len() {
        let key = args[i].to_str();
        if key == Some("--no-ui") {
            no_ui = true;
            i += 1;
            continue;
        }
        let next = args.get(i + 1);
        match (key, next) {
            (Some("--pid"), Some(val)) => {
                let s = val.to_str().context("--pid の値が不正です")?;
                pid = Some(s.parse().context("--pid を数値として解釈できません")?);
                i += 2;
            }
            (Some("--target"), Some(val)) => {
                target_exe = Some(PathBuf::from(val));
                i += 2;
            }
            (Some("--work-dir"), Some(val)) => {
                work_dir = Some(PathBuf::from(val));
                i += 2;
            }
            (Some("--extra"), Some(val)) => {
                extra_names.push(val.clone());
                i += 2;
            }
            _ => anyhow::bail!("不明な更新引数: {}", args[i].to_string_lossy()),
        }
    }

    Ok(ApplyUpdateArgs {
        pid: pid.context("--pid が指定されていません")?,
        staged_exe,
        target_exe: target_exe.context("--target が指定されていません")?,
        work_dir: work_dir.context("--work-dir が指定されていません")?,
        extra_names,
        no_ui,
    })
}

fn wait_for_process_exit(pid: u32, timeout: Duration) -> Result<()> {
    let timeout_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(handle) => {
                let wait = WaitForSingleObject(handle, timeout_ms);
                let _ = CloseHandle(handle);
                if wait == WAIT_OBJECT_0 {
                    Ok(())
                } else {
                    anyhow::bail!("元のぐらびゅ（PID {pid}）の終了待機が時間切れになりました")
                }
            }
            Err(error)
                if error.code()
                    == windows::core::HRESULT::from_win32(ERROR_INVALID_PARAMETER.0) =>
            {
                Ok(())
            }
            Err(error) => Err(anyhow::Error::from(error)
                .context(format!("元のぐらびゅ（PID {pid}）の状態確認に失敗しました"))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UpdateError {
    summary: String,
    next_action: &'static str,
    detail: String,
}

trait UpdateOps {
    fn extra_count(&self) -> usize;
    fn extra_name(&self, index: usize) -> String;
    fn target_exists(&self) -> bool;
    fn backup_exists(&self) -> bool;
    fn backup_target(&mut self) -> Result<()>;
    fn install_target(&mut self) -> Result<()>;
    fn remove_target(&mut self) -> Result<()>;
    fn restore_target(&mut self) -> Result<()>;
    fn extra_exists(&self, index: usize) -> bool;
    fn backup_extra(&mut self, index: usize) -> Result<()>;
    fn install_extra(&mut self, index: usize) -> Result<()>;
    fn remove_extra(&mut self, index: usize) -> Result<()>;
    fn restore_extra(&mut self, index: usize) -> Result<()>;
    fn remove_extra_backup(&mut self, index: usize);
    fn launch_target(&mut self) -> Result<()>;
}

fn rollback_target(ops: &mut impl UpdateOps, cause: &str) -> (bool, UpdateError) {
    if ops.target_exists()
        && let Err(rm_err) = ops.remove_target()
    {
        return (
            false,
            UpdateError {
                summary: "更新に失敗し、元の実行ファイルを復元できませんでした".to_string(),
                next_action: NEXT_ACTION_RESTORE_OLD,
                detail: format!("{cause} / 中途配置ファイルの削除失敗: {rm_err:#}"),
            },
        );
    }
    if let Err(restore_err) = ops.restore_target() {
        return (
            false,
            UpdateError {
                summary: "更新に失敗し、元の実行ファイルを復元できませんでした".to_string(),
                next_action: NEXT_ACTION_RESTORE_OLD,
                detail: format!("{cause} / 復元失敗: {restore_err:#}"),
            },
        );
    }
    (
        true,
        UpdateError {
            summary: "更新に失敗したため、元のバージョンへ戻しました".to_string(),
            next_action: NEXT_ACTION_RETRY,
            detail: cause.to_string(),
        },
    )
}

fn rollback_all(
    ops: &mut impl UpdateOps,
    placed_extras: &[(usize, bool)],
    mut extra_errors: Vec<String>,
    cause: &str,
) -> UpdateError {
    for &(index, had_backup) in placed_extras.iter().rev() {
        let name = ops.extra_name(index);
        if ops.extra_exists(index)
            && let Err(e) = ops.remove_extra(index)
        {
            extra_errors.push(format!("{name}の削除失敗: {e:#}"));
            continue;
        }
        if had_backup && let Err(e) = ops.restore_extra(index) {
            extra_errors.push(format!("{name}の復元失敗: {e:#}"));
        }
    }
    let detail = if extra_errors.is_empty() {
        cause.to_string()
    } else {
        format!("{cause} / {}", extra_errors.join(" / "))
    };
    let (target_restored, mut err) = rollback_target(ops, &detail);
    if !extra_errors.is_empty() {
        err.summary = if target_restored {
            "更新に失敗し、一部の付属ファイルを元へ戻せませんでした".to_string()
        } else {
            "更新に失敗し、元の実行ファイルと一部の付属ファイルを復元できませんでした".to_string()
        };
        err.next_action = NEXT_ACTION_RESTORE_EXTRA;
    }
    err
}

fn execute_update_with_ops(ops: &mut impl UpdateOps) -> std::result::Result<(), UpdateError> {
    if ops.backup_exists() {
        let next_action = if ops.target_exists() {
            NEXT_ACTION_CLOSE_OTHERS
        } else {
            NEXT_ACTION_RESTORE_OLD
        };
        return Err(UpdateError {
            summary: "退避ファイル（.exe.old）が残っているため更新を停止しました".to_string(),
            next_action,
            detail: "前回の更新で残った退避ファイルが存在します".to_string(),
        });
    }

    if let Err(e) = ops.backup_target() {
        return Err(UpdateError {
            summary: "元の実行ファイルの退避に失敗したため更新を中止しました".to_string(),
            next_action: NEXT_ACTION_RETRY,
            detail: format!("{e:#}"),
        });
    }

    if let Err(e) = ops.install_target() {
        let (_, err) = rollback_target(
            ops,
            &format!("新しい実行ファイルの配置に失敗しました: {e:#}"),
        );
        return Err(err);
    }

    let mut placed_extras: Vec<(usize, bool)> = Vec::new();
    for index in 0..ops.extra_count() {
        let had_backup = ops.extra_exists(index);
        if had_backup && let Err(e) = ops.backup_extra(index) {
            return Err(rollback_all(
                ops,
                &placed_extras,
                Vec::new(),
                &format!("付属ファイルの退避に失敗しました: {e:#}"),
            ));
        }
        if let Err(e) = ops.install_extra(index) {
            let name = ops.extra_name(index);
            let mut extra_errors = Vec::new();
            let mut removed_ok = true;
            if ops.extra_exists(index)
                && let Err(rm_err) = ops.remove_extra(index)
            {
                extra_errors.push(format!("{name}の削除失敗: {rm_err:#}"));
                removed_ok = false;
            }
            if removed_ok
                && had_backup
                && let Err(rest_err) = ops.restore_extra(index)
            {
                extra_errors.push(format!("{name}の復元失敗: {rest_err:#}"));
            }
            return Err(rollback_all(
                ops,
                &placed_extras,
                extra_errors,
                &format!("付属ファイル（{name}）の配置に失敗しました: {e:#}"),
            ));
        }
        placed_extras.push((index, had_backup));
    }

    for &(index, had_backup) in &placed_extras {
        if had_backup {
            ops.remove_extra_backup(index);
        }
    }

    if let Err(e) = ops.launch_target() {
        return Err(UpdateError {
            summary: "更新後のぐらびゅを起動できませんでした".to_string(),
            next_action: NEXT_ACTION_START_MANUALLY,
            detail: format!("{e:#}"),
        });
    }

    Ok(())
}

struct FsUpdateOps<L> {
    staged_exe: PathBuf,
    target_exe: PathBuf,
    old_exe: PathBuf,
    old_exe_lock: Option<std::fs::File>,
    pending_created: bool,
    extras: Vec<(PathBuf, PathBuf, PathBuf)>,
    launch: L,
}

impl<L> FsUpdateOps<L>
where
    L: FnMut(&Path) -> Result<()>,
{
    fn new(args: &ApplyUpdateArgs, launch: L) -> Result<Self> {
        let target_dir = args
            .target_exe
            .parent()
            .context("exeの親ディレクトリ取得失敗")?;
        let old_exe = args.target_exe.with_extension("exe.old");
        let extras = args
            .extra_names
            .iter()
            .map(|name| {
                let src = args.work_dir.join(name);
                let dest = target_dir.join(name);
                let mut bak_name = name.clone();
                bak_name.push(".gv_update_bak");
                let bak = target_dir.join(bak_name);
                (src, dest, bak)
            })
            .collect();
        Ok(Self {
            staged_exe: args.staged_exe.clone(),
            target_exe: args.target_exe.clone(),
            old_exe,
            old_exe_lock: None,
            pending_created: false,
            extras,
            launch,
        })
    }

    fn prepare_extra_recovery(&mut self) -> Result<()> {
        use std::io::Write as _;
        let pending = self.target_exe.with_extension("exe.gv_update_pending");
        if read_pending(&pending)?.is_some() {
            std::fs::remove_file(&pending)?;
        }
        if !self.extras.is_empty() {
            crate::shell::file_operations::save_new(std::iter::once(pending), |file| {
                writeln!(file, "gv extras 1")?;
                for (_, dest, _) in &self.extras {
                    if let Some(name) = dest.file_name().and_then(|name| name.to_str()) {
                        writeln!(file, "{name}")?;
                    }
                }
                writeln!(file, "gv end")?;
                Ok(())
            })?;
            self.pending_created = true;
        }
        Ok(())
    }
}

impl<L> UpdateOps for FsUpdateOps<L>
where
    L: FnMut(&Path) -> Result<()>,
{
    fn extra_count(&self) -> usize {
        self.extras.len()
    }

    fn extra_name(&self, index: usize) -> String {
        self.extras[index].1.file_name().map_or_else(
            || format!("extra[{index}]"),
            |n| n.to_string_lossy().into_owned(),
        )
    }

    fn target_exists(&self) -> bool {
        self.target_exe.exists()
    }

    fn backup_exists(&self) -> bool {
        self.old_exe.exists()
    }

    fn backup_target(&mut self) -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

        let mut last_err = None;
        for attempt in 0..RENAME_RETRY_COUNT {
            match std::fs::rename(&self.target_exe, &self.old_exe) {
                Ok(()) => {
                    self.old_exe_lock = std::fs::OpenOptions::new()
                        .read(true)
                        .share_mode(FILE_SHARE_READ.0)
                        .open(&self.old_exe)
                        .ok();
                    return Ok(());
                }
                Err(e) => {
                    last_err = Some(e);
                    if attempt + 1 < RENAME_RETRY_COUNT {
                        std::thread::sleep(RENAME_RETRY_INTERVAL);
                    }
                }
            }
        }
        Err(anyhow::Error::from(last_err.expect("at least one attempt"))
            .context("実行ファイルのリネーム失敗"))
    }

    fn install_target(&mut self) -> Result<()> {
        self.prepare_extra_recovery()?;
        std::fs::copy(&self.staged_exe, &self.target_exe)
            .map(|_| ())
            .context("新しい実行ファイルのコピー失敗")
    }

    fn remove_target(&mut self) -> Result<()> {
        std::fs::remove_file(&self.target_exe).context("実行ファイルの削除失敗")
    }

    fn restore_target(&mut self) -> Result<()> {
        if self.pending_created {
            let _ = std::fs::remove_file(self.target_exe.with_extension("exe.gv_update_pending"));
        }
        self.old_exe_lock = None;
        std::fs::rename(&self.old_exe, &self.target_exe).context("元の実行ファイルの復元失敗")
    }

    fn extra_exists(&self, index: usize) -> bool {
        self.extras[index].1.exists()
    }

    fn backup_extra(&mut self, index: usize) -> Result<()> {
        let (_, dest, bak) = &self.extras[index];
        if bak.exists() {
            let _ = std::fs::remove_file(bak);
        }
        std::fs::rename(dest, bak).with_context(|| format!("退避失敗: {}", dest.display()))
    }

    fn install_extra(&mut self, index: usize) -> Result<()> {
        let (src, dest, _) = &self.extras[index];
        std::fs::copy(src, dest)
            .map(|_| ())
            .with_context(|| format!("配置失敗: {}", dest.display()))
    }

    fn remove_extra(&mut self, index: usize) -> Result<()> {
        let (_, dest, _) = &self.extras[index];
        std::fs::remove_file(dest).with_context(|| format!("削除失敗: {}", dest.display()))
    }

    fn restore_extra(&mut self, index: usize) -> Result<()> {
        let (_, dest, bak) = &self.extras[index];
        std::fs::rename(bak, dest).with_context(|| format!("復元失敗: {}", dest.display()))
    }

    fn remove_extra_backup(&mut self, index: usize) {
        let (_, _, bak) = &self.extras[index];
        let _ = std::fs::remove_file(bak);
    }

    fn launch_target(&mut self) -> Result<()> {
        if self.pending_created {
            let _ = std::fs::remove_file(self.target_exe.with_extension("exe.gv_update_pending"));
        }
        self.old_exe_lock = None;
        (self.launch)(&self.target_exe)
    }
}

fn spawn_installed_exe(target_exe: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB as WIN_CREATE_BREAKAWAY_FROM_JOB, CreateProcessW,
        PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
    };
    use windows::core::{PCWSTR, PWSTR};

    let app_wide: Vec<u16> = target_exe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dir_wide: Vec<u16> = std::env::temp_dir()
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let make_cmd_wide = || -> Vec<u16> {
        std::iter::once(u16::from(b'"'))
            .chain(target_exe.as_os_str().encode_wide())
            .chain([u16::from(b'"'), 0])
            .collect()
    };

    let mut cmd_wide = make_cmd_wide();
    let mut startup = STARTUPINFOW {
        cb: u32::try_from(std::mem::size_of::<STARTUPINFOW>()).unwrap_or(0),
        ..Default::default()
    };
    let mut proc_info = PROCESS_INFORMATION::default();

    // SAFETY: NUL 終端 UTF-16 バッファは呼び出し中生存し、bInheritHandles=false で親ハンドルを継承しない。
    let created = unsafe {
        CreateProcessW(
            PCWSTR(app_wide.as_ptr()),
            Some(PWSTR(cmd_wide.as_mut_ptr())),
            None,
            None,
            false,
            WIN_CREATE_BREAKAWAY_FROM_JOB,
            None,
            PCWSTR(dir_wide.as_ptr()),
            &raw const startup,
            &raw mut proc_info,
        )
        .or_else(|_| {
            cmd_wide = make_cmd_wide();
            startup = STARTUPINFOW {
                cb: u32::try_from(std::mem::size_of::<STARTUPINFOW>()).unwrap_or(0),
                ..Default::default()
            };
            proc_info = PROCESS_INFORMATION::default();
            CreateProcessW(
                PCWSTR(app_wide.as_ptr()),
                Some(PWSTR(cmd_wide.as_mut_ptr())),
                None,
                None,
                false,
                PROCESS_CREATION_FLAGS(0),
                None,
                PCWSTR(dir_wide.as_ptr()),
                &raw const startup,
                &raw mut proc_info,
            )
        })
    };
    created.with_context(|| format!("起動失敗: {}", target_exe.display()))?;
    // SAFETY: CreateProcessW が成功した直後に得た有効なプロセス・スレッドハンドルであり、ここで1回だけ解放する。
    unsafe {
        let _ = CloseHandle(proc_info.hThread);
        let _ = CloseHandle(proc_info.hProcess);
    }
    Ok(())
}

fn report_update_error(no_ui: bool, summary: &str, next_action: &str, detail: &str) {
    if no_ui {
        eprintln!(
            "{}",
            crate::util::format_error_box_text(summary, next_action, Some(detail))
        );
    } else {
        crate::util::show_error_box(
            HWND::default(),
            "ぐらびゅ 更新エラー",
            summary,
            next_action,
            Some(detail),
        );
    }
}

pub fn run_apply_update_from_args(args: &[OsString]) -> i32 {
    let no_ui = args.iter().any(|a| a == "--no-ui");
    let staged_exe = match crate::paths::exe_path() {
        Ok(path) => path,
        Err(e) => {
            report_update_error(
                no_ui,
                "更新用実行ファイルのパスを取得できませんでした",
                NEXT_ACTION_RETRY,
                &format!("{e:#}"),
            );
            return 1;
        }
    };
    let parsed = match parse_apply_update_args(args, staged_exe) {
        Ok(parsed) => parsed,
        Err(e) => {
            report_update_error(
                no_ui,
                "更新引数の解釈に失敗しました",
                NEXT_ACTION_RETRY,
                &format!("{e:#}"),
            );
            return 1;
        }
    };
    if let Err(e) = wait_for_process_exit(parsed.pid, WAIT_EXIT_TIMEOUT) {
        report_update_error(
            parsed.no_ui,
            "元のぐらびゅの終了を確認できませんでした",
            NEXT_ACTION_RETRY,
            &format!("{e:#}"),
        );
        return 1;
    }
    let mut ops = match FsUpdateOps::new(&parsed, spawn_installed_exe) {
        Ok(ops) => ops,
        Err(e) => {
            report_update_error(
                parsed.no_ui,
                "更新先の初期化に失敗しました",
                NEXT_ACTION_RETRY,
                &format!("{e:#}"),
            );
            return 1;
        }
    };
    if let Err(err) = execute_update_with_ops(&mut ops) {
        report_update_error(parsed.no_ui, &err.summary, err.next_action, &err.detail);
        return 1;
    }
    0
}

fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let s = s.strip_prefix('v').unwrap_or(s);
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() >= 3 {
        Some((
            parts[0].parse().ok()?,
            parts[1].parse().ok()?,
            parts[2].parse().ok()?,
        ))
    } else if parts.len() == 2 {
        Some((parts[0].parse().ok()?, parts[1].parse().ok()?, 0))
    } else {
        None
    }
}

pub fn cleanup_old_exe() {
    if let Ok(exe) = crate::paths::exe_path() {
        cleanup_old_exe_at(&exe);
    }
}

fn cleanup_old_exe_at(exe: &Path) {
    use std::os::windows::fs::OpenOptionsExt as _;
    let old = exe.with_extension("exe.old");
    if !exe.is_file() {
        return;
    }
    let Ok(lock) = std::fs::File::options().read(true).share_mode(0).open(&old) else {
        return;
    };
    if let Err(error) = recover_extras(exe) {
        eprintln!("付属ファイルを復旧できませんでした。次回起動時に再試行します: {error:#}");
        return;
    }
    drop(lock);
    let _ = std::fs::remove_file(&old);
}

fn read_pending(path: &Path) -> Result<Option<String>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(String::from_utf8(bytes)
            .ok()
            .filter(|text| text.starts_with("gv extras 1\n") && text.ends_with("\ngv end\n"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn recover_extras(exe: &Path) -> Result<()> {
    let extras: [(&str, &[u8]); 4] = [
        (
            "ぐらびゅ.default.toml",
            include_bytes!("../ぐらびゅ.default.toml"),
        ),
        (
            "ぐらびゅ.keys.default.toml",
            include_bytes!("../ぐらびゅ.keys.default.toml"),
        ),
        ("README.md", include_bytes!("../README.md")),
        ("LICENSE", include_bytes!("../LICENSE")),
    ];
    let pending = exe.with_extension("exe.gv_update_pending");
    let names = read_pending(&pending)?;
    for (name, contents) in extras {
        let dest = exe.with_file_name(name);
        let backup = exe.with_file_name(format!("{name}.gv_update_bak"));
        let backed_up = backup.try_exists()?;
        let incomplete = match std::fs::metadata(&dest) {
            Ok(meta) if meta.is_file() && meta.len() < contents.len() as u64 => {
                contents.starts_with(&std::fs::read(&dest)?)
            }
            Ok(_) => false,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => return Err(e.into()),
        };
        if backed_up
            || incomplete
            || names
                .as_ref()
                .is_some_and(|list| list.lines().any(|entry| entry == name))
        {
            crate::shell::file_operations::write_atomic(&dest, contents)?;
            if backed_up {
                std::fs::remove_file(backup)?;
            }
        }
    }
    if names.is_some() {
        std::fs::remove_file(pending)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt as _;

    #[test]
    fn parse_version_semver() {
        assert_eq!(parse_version("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("v0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_version("10.20.30"), Some((10, 20, 30)));
    }

    #[test]
    fn parse_version_two_parts() {
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
    }

    #[test]
    fn parse_version_invalid() {
        assert_eq!(parse_version("abc"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("1"), None);
    }

    #[test]
    fn parse_update_info_compares_versions() {
        let body = r#"{"tag_name":"v1.2.0","download_url":"https://example.com/gv.zip"}"#;
        let info = parse_update_info(body, "1.1.9").unwrap();
        assert_eq!(info.current_version, "1.1.9");
        assert_eq!(info.latest_version, "1.2.0");
        assert_eq!(info.download_url, "https://example.com/gv.zip");
        assert!(info.is_newer);
        assert!(!parse_update_info(body, "1.2.0").unwrap().is_newer);
        assert!(!parse_update_info(body, "1.3.0").unwrap().is_newer);
    }

    #[test]
    fn parse_update_info_rejects_invalid_response() {
        for (body, field) in [
            (r#"{"download_url":"u"}"#, "tag_name"),
            (r#"{"tag_name":"v1.0.0"}"#, "download_url"),
        ] {
            let error = parse_update_info(body, "1.0.0").err().unwrap();
            assert!(error.to_string().contains(field), "{error}");
        }
        let error = parse_update_info("not json", "1.0.0").err().unwrap();
        assert!(
            error
                .downcast_ref::<serde_json::Error>()
                .unwrap()
                .is_syntax()
        );
    }

    #[test]
    fn apply_update_args_round_trip_with_special_chars_and_emoji() {
        let target = PathBuf::from(r"C:\John (Work) & 100% 📁\ぐらびゅ.exe");
        let work = PathBuf::from(r"C:\tmp\gv_update_%TEMP% & (1) 📁");
        let extras = vec![
            work.join("ぐらびゅ.default.toml"),
            work.join("extra & (1) %.txt"),
        ];
        let raw = build_apply_update_args(12345, &target, &work, &extras);
        let parsed = parse_apply_update_args(&raw, work.join("update.exe")).unwrap();
        assert_eq!(parsed.pid, 12345);
        assert_eq!(parsed.target_exe, target);
        assert_eq!(parsed.work_dir, work);
        assert_eq!(
            parsed.extra_names,
            vec![
                OsString::from("ぐらびゅ.default.toml"),
                OsString::from("extra & (1) %.txt"),
            ]
        );
    }

    #[test]
    fn retry_update_after_restoring_old_exe_keeps_unrelated_files() {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

        for locked in [false, true] {
            let dir = crate::test_helpers::TempDir::new("retry_update");
            let work = dir.join("work");
            std::fs::create_dir(&work).unwrap();
            let target = dir.join("gv.exe");
            let pending = target.with_extension("exe.gv_update_pending");
            let args = ApplyUpdateArgs {
                pid: u32::MAX,
                staged_exe: work.join("update.exe"),
                target_exe: target.clone(),
                work_dir: work.clone(),
                extra_names: vec!["README.md".into()],
                no_ui: true,
            };
            std::fs::write(&target, b"old").unwrap();
            std::fs::write(&args.staged_exe, b"new").unwrap();
            std::fs::write(work.join("README.md"), b"new readme").unwrap();
            let make_ops = || FsUpdateOps::new(&args, |_| Ok(())).unwrap();
            std::fs::write(&pending, b"unrelated").unwrap();
            assert!(execute_update_with_ops(&mut make_ops()).is_err());
            assert_eq!(std::fs::read(&target).unwrap(), b"old");
            assert_eq!(std::fs::read(&pending).unwrap(), b"unrelated");
            std::fs::remove_file(&pending).unwrap();

            let mut ops = make_ops();
            ops.backup_target().unwrap();
            ops.prepare_extra_recovery().unwrap();
            if locked {
                let lock = std::fs::File::options()
                    .read(true)
                    .share_mode(FILE_SHARE_READ.0)
                    .open(&pending)
                    .unwrap();
                ops.restore_target().unwrap();
                drop(lock);
            } else {
                drop(ops);
                std::fs::rename(target.with_extension("exe.old"), &target).unwrap();
            }
            assert!(pending.exists());
            assert_eq!(std::fs::read(&target).unwrap(), b"old");
            execute_update_with_ops(&mut make_ops()).unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"new");
            assert_eq!(std::fs::read(dir.join("README.md")).unwrap(), b"new readme");
            assert!(!pending.exists());
        }
    }

    #[test]
    fn startup_recovers_missing_and_partial_extras_after_interruption() {
        let dir = crate::test_helpers::TempDir::new("interrupted_update");
        let target = dir.join("ぐらびゅ.exe");
        let staged = dir.join("update.exe");
        let settings = dir.join("ぐらびゅ.toml");
        let sample = dir.join("ぐらびゅ.default.toml");
        std::fs::write(&settings, b"user").unwrap();
        std::fs::write(&target, b"old").unwrap();
        std::fs::write(&staged, b"new").unwrap();
        std::fs::write(&sample, b"sample").unwrap();
        std::fs::write(dir.join("README.md"), b"older release").unwrap();
        let args = ApplyUpdateArgs {
            pid: u32::MAX,
            staged_exe: staged,
            target_exe: target.clone(),
            work_dir: dir.path().to_path_buf(),
            extra_names: vec!["ぐらびゅ.default.toml".into(), "README.md".into()],
            no_ui: true,
        };
        let mut ops = FsUpdateOps::new(&args, |_| Ok(())).unwrap();
        ops.backup_target().unwrap();
        ops.install_target().unwrap();
        ops.backup_extra(0).unwrap();
        cleanup_old_exe_at(&target);
        assert!(!sample.exists());
        drop(ops);
        let keys = dir.join("ぐらびゅ.keys.default.toml");
        std::fs::write(
            &keys,
            &include_bytes!("../ぐらびゅ.keys.default.toml")[..20],
        )
        .unwrap();
        cleanup_old_exe_at(&target);
        assert_eq!(
            std::fs::read(&sample).unwrap(),
            include_bytes!("../ぐらびゅ.default.toml").as_slice()
        );
        assert_eq!(
            std::fs::read(&keys).unwrap(),
            include_bytes!("../ぐらびゅ.keys.default.toml").as_slice()
        );
        assert_eq!(std::fs::read(&settings).unwrap(), b"user");
        assert_eq!(
            std::fs::read(dir.join("README.md")).unwrap(),
            include_bytes!("../README.md").as_slice()
        );
        assert!(!target.with_extension("exe.gv_update_pending").exists());
        assert!(!dir.join("ぐらびゅ.default.toml.gv_update_bak").exists());
        assert!(!target.with_extension("exe.old").exists());
    }

    #[test]
    fn fs_update_succeeds_in_folder_with_special_chars_and_emoji() {
        let base = crate::test_helpers::TempDir::new("fs_update_special");
        let install = base.join("John (Work) & 100% 📁");
        let work = base.join("work %TEMP% & (1) 📁");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&work).unwrap();

        let target = install.join("ぐらびゅ.exe");
        let staged = work.join("update.exe");
        let extra_src = work.join("ぐらびゅ.default.toml");
        let extra_dst = install.join("ぐらびゅ.default.toml");
        std::fs::write(&target, b"OLD_EXE").unwrap();
        std::fs::write(&staged, b"NEW_EXE").unwrap();
        std::fs::write(&extra_src, b"NEW_TOML").unwrap();
        std::fs::write(&extra_dst, b"OLD_TOML").unwrap();

        let args = ApplyUpdateArgs {
            pid: u32::MAX,
            staged_exe: staged,
            target_exe: target.clone(),
            work_dir: work,
            extra_names: vec![OsString::from("ぐらびゅ.default.toml")],
            no_ui: true,
        };
        let mut launched = None;
        let mut ops = FsUpdateOps::new(&args, |p| {
            launched = Some(p.to_path_buf());
            Ok(())
        })
        .unwrap();
        execute_update_with_ops(&mut ops).unwrap();

        assert_eq!(launched.as_deref(), Some(target.as_path()));
        assert_eq!(std::fs::read(&target).unwrap(), b"NEW_EXE");
        assert_eq!(
            std::fs::read(target.with_extension("exe.old")).unwrap(),
            b"OLD_EXE"
        );
        assert_eq!(std::fs::read(&extra_dst).unwrap(), b"NEW_TOML");
        assert!(!install.join("ぐらびゅ.default.toml.gv_update_bak").exists());
    }

    #[test]
    fn fs_update_rolls_back_all_files_on_extra_failure_without_mixing_versions() {
        let base = crate::test_helpers::TempDir::new("fs_update_rollback");
        let install = base.join("install");
        let work = base.join("work");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&work).unwrap();

        let target = install.join("ぐらびゅ.exe");
        let staged = work.join("update.exe");
        std::fs::write(&target, b"OLD_EXE").unwrap();
        std::fs::write(&staged, b"NEW_EXE").unwrap();
        std::fs::write(work.join("first.toml"), b"NEW_1").unwrap();
        std::fs::write(install.join("first.toml"), b"OLD_1").unwrap();
        std::fs::write(install.join("second.toml"), b"OLD_2").unwrap();

        let args = ApplyUpdateArgs {
            pid: u32::MAX,
            staged_exe: staged,
            target_exe: target.clone(),
            work_dir: work,
            extra_names: vec![OsString::from("first.toml"), OsString::from("second.toml")],
            no_ui: true,
        };
        let mut launched = false;
        let mut ops = FsUpdateOps::new(&args, |_| {
            launched = true;
            Ok(())
        })
        .unwrap();
        let err = execute_update_with_ops(&mut ops).unwrap_err();
        assert!(!launched);
        assert!(
            err.summary.contains("元のバージョンへ戻しました"),
            "{err:?}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"OLD_EXE");
        assert!(!target.with_extension("exe.old").exists());
        assert_eq!(std::fs::read(install.join("first.toml")).unwrap(), b"OLD_1");
        assert_eq!(
            std::fs::read(install.join("second.toml")).unwrap(),
            b"OLD_2"
        );
    }

    #[test]
    fn fs_update_rolls_back_when_extra_file_is_locked() {
        let base = crate::test_helpers::TempDir::new("fs_update_locked");
        let install = base.join("install");
        let work = base.join("work");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&work).unwrap();

        let target = install.join("ぐらびゅ.exe");
        let staged = work.join("update.exe");
        let locked_extra = install.join("locked.toml");
        std::fs::write(&target, b"OLD_EXE").unwrap();
        std::fs::write(&staged, b"NEW_EXE").unwrap();
        std::fs::write(work.join("locked.toml"), b"NEW_LOCKED").unwrap();
        std::fs::write(&locked_extra, b"OLD_LOCKED").unwrap();

        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&locked_extra)
            .unwrap();

        let args = ApplyUpdateArgs {
            pid: u32::MAX,
            staged_exe: staged,
            target_exe: target.clone(),
            work_dir: work,
            extra_names: vec![OsString::from("locked.toml")],
            no_ui: true,
        };
        let mut ops = FsUpdateOps::new(&args, |_| Ok(())).unwrap();
        let err = execute_update_with_ops(&mut ops).unwrap_err();
        assert!(
            err.summary.contains("元のバージョンへ戻しました"),
            "{err:?}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"OLD_EXE");
        assert!(!target.with_extension("exe.old").exists());
    }

    #[test]
    fn wait_for_process_exit_waits_for_real_child_process() {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let mut child = std::process::Command::new("cmd.exe")
            .args(["/c", "exit 0"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let pid = child.id();
        wait_for_process_exit(pid, Duration::from_secs(10)).unwrap();
        let _ = child.wait();
    }

    #[test]
    fn apply_update_args_contract_matches_frozen_literals() {
        assert_eq!(APPLY_UPDATE_ARG, "--apply-update");
        let built = build_apply_update_args(
            42,
            Path::new(r"C:\app\ぐらびゅ.exe"),
            Path::new(r"C:\tmp\work"),
            &[PathBuf::from(r"C:\tmp\work\ぐらびゅ.default.toml")],
        );
        let expected: Vec<OsString> = [
            "--pid",
            "42",
            "--target",
            r"C:\app\ぐらびゅ.exe",
            "--work-dir",
            r"C:\tmp\work",
            "--extra",
            "ぐらびゅ.default.toml",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(built, expected);
        let parsed =
            parse_apply_update_args(&expected, PathBuf::from(r"C:\tmp\work\update.exe")).unwrap();
        assert_eq!(parsed.pid, 42);
        assert_eq!(parsed.target_exe, Path::new(r"C:\app\ぐらびゅ.exe"));
        assert_eq!(parsed.work_dir, Path::new(r"C:\tmp\work"));
        assert_eq!(
            parsed.extra_names,
            vec![OsString::from("ぐらびゅ.default.toml")]
        );
    }

    #[test]
    fn backup_target_locks_old_exe_against_concurrent_cleanup() {
        let base = crate::test_helpers::TempDir::new("fs_update_old_lock");
        let install = base.join("install");
        let work = base.join("work");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let target = install.join("ぐらびゅ.exe");
        let staged = work.join("update.exe");
        std::fs::write(&target, b"OLD_EXE").unwrap();
        std::fs::write(&staged, b"NEW_EXE").unwrap();

        let args = ApplyUpdateArgs {
            pid: u32::MAX,
            staged_exe: staged,
            target_exe: target.clone(),
            work_dir: work,
            extra_names: Vec::new(),
            no_ui: true,
        };
        let mut ops = FsUpdateOps::new(&args, |_| Ok(())).unwrap();
        ops.backup_target().unwrap();
        cleanup_old_exe_at(&target);
        assert!(target.with_extension("exe.old").exists());
        ops.restore_target().unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"OLD_EXE");
    }

    #[test]
    fn extra_rollback_failure_reports_failed_file_and_bak_recovery() {
        struct FailingRollbackOps {
            fail_remove_extra: Option<usize>,
            fail_restore_extra: Option<usize>,
            target_exists: bool,
            extra_exists: [bool; 2],
        }
        impl UpdateOps for FailingRollbackOps {
            fn extra_count(&self) -> usize {
                2
            }
            fn extra_name(&self, index: usize) -> String {
                format!("extra_{index}.toml")
            }
            fn target_exists(&self) -> bool {
                self.target_exists
            }
            fn backup_exists(&self) -> bool {
                false
            }
            fn backup_target(&mut self) -> Result<()> {
                self.target_exists = false;
                Ok(())
            }
            fn install_target(&mut self) -> Result<()> {
                self.target_exists = true;
                Ok(())
            }
            fn remove_target(&mut self) -> Result<()> {
                self.target_exists = false;
                Ok(())
            }
            fn restore_target(&mut self) -> Result<()> {
                self.target_exists = true;
                Ok(())
            }
            fn extra_exists(&self, index: usize) -> bool {
                self.extra_exists[index]
            }
            fn backup_extra(&mut self, index: usize) -> Result<()> {
                self.extra_exists[index] = false;
                Ok(())
            }
            fn install_extra(&mut self, index: usize) -> Result<()> {
                self.extra_exists[index] = true;
                if index == 1 {
                    anyhow::bail!("disk full")
                }
                Ok(())
            }
            fn remove_extra(&mut self, index: usize) -> Result<()> {
                if self.fail_remove_extra == Some(index) {
                    anyhow::bail!("remove denied")
                }
                self.extra_exists[index] = false;
                Ok(())
            }
            fn restore_extra(&mut self, index: usize) -> Result<()> {
                if self.fail_restore_extra == Some(index) {
                    anyhow::bail!("restore denied")
                }
                self.extra_exists[index] = true;
                Ok(())
            }
            fn remove_extra_backup(&mut self, _index: usize) {}
            fn launch_target(&mut self) -> Result<()> {
                Ok(())
            }
        }

        for (fail_remove, fail_restore, expected_name) in [
            (Some(1), None, "extra_1.toml"),
            (None, Some(1), "extra_1.toml"),
            (Some(0), None, "extra_0.toml"),
            (None, Some(0), "extra_0.toml"),
        ] {
            let mut ops = FailingRollbackOps {
                fail_remove_extra: fail_remove,
                fail_restore_extra: fail_restore,
                target_exists: true,
                extra_exists: [true, true],
            };
            let err = execute_update_with_ops(&mut ops).unwrap_err();
            assert!(
                err.summary
                    .contains("一部の付属ファイルを元へ戻せませんでした"),
                "{err:?}"
            );
            assert!(err.next_action.contains(".gv_update_bak"), "{err:?}");
            assert!(err.detail.contains(expected_name), "{err:?}");
        }
    }

    #[test]
    fn launch_updater_exe_replaces_target_in_special_folder_after_parent_exits() {
        use std::os::windows::process::CommandExt as _;
        use std::process::{Command, Stdio};

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let current = std::env::current_exe().unwrap();
        let bin_exe = current
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("ぐらびゅ.exe");
        if !bin_exe.is_file() {
            let status = Command::new(env!("CARGO"))
                .args(["build", "--bin", "ぐらびゅ", "--locked"])
                .status()
                .unwrap();
            assert!(status.success(), "ぐらびゅ.exeのビルド失敗");
        }
        assert!(bin_exe.is_file());

        let temp = crate::test_helpers::TempDir::new("launch_updater_real");
        let root = temp.path();
        let install = root.join("John (Work) & 100% 📁");
        let work = root.join("work %TEMP% & (1) 📁");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&work).unwrap();

        let target = install.join("ぐらびゅ.exe");
        let staged = work.join("update.exe");
        let extra_src = work.join("ぐらびゅ.default.toml");
        let extra_dst = install.join("ぐらびゅ.default.toml");

        std::fs::write(&target, b"OLD_PLACEHOLDER").unwrap();
        std::fs::copy(&bin_exe, &staged).unwrap();
        std::fs::write(&extra_src, b"NEW_TOML").unwrap();
        std::fs::write(&extra_dst, b"OLD_TOML").unwrap();

        let mut parent = Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::ReadLine()",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let parent_pid = parent.id();

        launch_updater_exe(&staged, &target, &work, &[extra_src], parent_pid).unwrap();

        wait_for_process_exit(parent_pid, Duration::ZERO).expect_err("親は入力待ち");
        assert!(parent.try_wait().unwrap().is_none());
        let before_exit = std::fs::read(&target).unwrap() == b"OLD_PLACEHOLDER";
        assert!(parent.wait().unwrap().success());
        let expected_exe = std::fs::read(&staged).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            if std::fs::read(&target).ok().as_deref() == Some(expected_exe.as_slice())
                && std::fs::read(&extra_dst).ok().as_deref() == Some(b"NEW_TOML".as_slice())
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        let dir_name = root.file_name().unwrap().to_os_string();
        let _ = Command::new("powershell")
            .env("GV_TEST_DIR_NAME", &dir_name)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-Process | Where-Object { $_.Path -and $_.Path.Contains($env:GV_TEST_DIR_NAME) } | Stop-Process -Force",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        assert!(before_exit, "親プロセスの終了前に配置先が書き換わった");

        assert_eq!(std::fs::read(&target).unwrap(), expected_exe);
        assert_eq!(std::fs::read(&extra_dst).unwrap(), b"NEW_TOML");
    }
}

#[cfg(test)]
mod exhaustive;
