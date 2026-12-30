use std::path::{Path, PathBuf};

use crate::archive::ArchiveImageEntry;

#[derive(Debug)]
pub enum ZipBuffer {
    /// マップ中に他プロセスが書き込めないよう、書込共有を拒否して開いたファイルをマップと同じ期間保持する。 (pyfltr: allow-comment)
    Mmap {
        mmap: memmap2::Mmap,
        _file: std::fs::File,
    },
    Memory(Vec<u8>),
}

impl AsRef<[u8]> for ZipBuffer {
    fn as_ref(&self) -> &[u8] {
        match self {
            ZipBuffer::Mmap { mmap, .. } => mmap,
            ZipBuffer::Memory(v) => v,
        }
    }
}

#[derive(Debug)]
pub enum DocumentEvent {
    ImageReady,
    FileListChanged,
    NavigationChanged { index: usize },
    UnsavedEditsChanged,
    Error(ErrorNotice),
    ImageError(ErrorNotice),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorNotice {
    pub summary: String,
    pub targets: Vec<String>,
    pub next_action: &'static str,
    pub detail: Option<String>,
    pub partial: bool,
}

impl ErrorNotice {
    pub fn new(summary: impl Into<String>, next_action: &'static str) -> Self {
        Self {
            summary: summary.into(),
            targets: Vec::new(),
            next_action,
            detail: None,
            partial: false,
        }
    }

    pub fn partial(summary: impl Into<String>, next_action: &'static str) -> Self {
        Self {
            partial: true,
            ..Self::new(summary, next_action)
        }
    }

    pub fn with_targets(mut self, failures: Vec<(PathBuf, String)>) -> Self {
        let mut details = Vec::new();
        for (path, detail) in failures {
            self.targets.push(
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .into_owned(),
            );
            details.push(detail);
        }
        self.with_detail(details.join(" / "))
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

pub(super) struct ExtractedDirectory(pub(super) PathBuf);

impl Drop for ExtractedDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const CONTENT_ACTION: &str = "ファイルの破損やパスワード保護、読み取り権限を確認してください";
const WRITE_ACTION: &str =
    "一時フォルダ（「一時フォルダ」で開ける）の空き容量と書き込み権限を確認し、開き直してください";

pub(super) struct ContentError {
    detail: String,
    next_action: &'static str,
}

impl ContentError {
    pub(super) fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
            next_action: CONTENT_ACTION,
        }
    }

    pub(super) fn unwritable(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
            next_action: WRITE_ACTION,
        }
    }

    /// 一時フォルダの空きがない時などは画像の数だけ失敗が並ぶため、最初の理由と残りの件数にまとめる。 (pyfltr: allow-comment)
    pub(super) fn from_failures(failures: &[String], write_failed: bool) -> Option<Self> {
        let detail = match failures {
            [] => return None,
            [only] => only.clone(),
            [first, rest @ ..] => format!("{first}（ほか{}件）", rest.len()),
        };
        Some(Self {
            detail,
            next_action: if write_failed {
                WRITE_ACTION
            } else {
                CONTENT_ACTION
            },
        })
    }
}

/// 1つも開けなかった時の、対象ごとの理由。 (pyfltr: allow-comment)
#[derive(Debug)]
pub struct NothingOpened(pub Vec<ErrorNotice>);

impl std::fmt::Display for NothingOpened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let details: Vec<_> = self
            .0
            .iter()
            .filter_map(|notice| notice.detail.as_deref())
            .collect();
        f.write_str(&details.join(" / "))
    }
}

impl std::error::Error for NothingOpened {}

pub(super) enum ContainerResult {
    StartFailed {
        path: PathBuf,
        error: String,
    },
    Pdf {
        path: PathBuf,
        page_count: u32,
    },
    Zip {
        path: PathBuf,
        buffer: ZipBuffer,
        entries: Vec<ArchiveImageEntry>,
        partial_error: Option<ContentError>,
    },
    TempExtracted {
        path: PathBuf,
        temp_dir: ExtractedDirectory,
        entries: Vec<crate::archive::ExtractedEntry>,
        partial_error: Option<ContentError>,
    },
    Error {
        path: PathBuf,
        error: ContentError,
    },
}

impl ContainerResult {
    pub(super) fn notice(&self) -> Option<ErrorNotice> {
        let of = |path: &Path, notice: ErrorNotice, detail: &str| {
            Some(notice.with_targets(vec![(
                path.to_path_buf(),
                format!("{}: {detail}", path.display()),
            )]))
        };
        match self {
            Self::StartFailed { path, error } => of(
                path,
                ErrorNotice::new(
                    "展開を開始できなかったコンテナ",
                    "ぐらびゅを再起動し、該当するコンテナを開き直してください",
                ),
                error,
            ),
            Self::Error { path, error } => of(
                path,
                ErrorNotice::new("コンテナ", error.next_action),
                &error.detail,
            ),
            Self::Zip {
                path,
                partial_error: Some(error),
                ..
            }
            | Self::TempExtracted {
                path,
                partial_error: Some(error),
                ..
            } => of(
                path,
                ErrorNotice::partial("一部の画像", error.next_action),
                &error.detail,
            ),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ContainerState {
    Pending,
    InFlight,
    Expanded,
}

pub(super) enum ContainerExpandEvent {
    Expanded {
        container_path: PathBuf,
        result: ContainerResult,
        generation: u64,
    },
    AllDone {
        generation: u64,
    },
}
