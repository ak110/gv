use std::path::PathBuf;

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
    /// 対象そのものは開け、中の一部だけを開けなかった。 (pyfltr: allow-comment)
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
        partial_error: Option<String>,
    },
    TempExtracted {
        path: PathBuf,
        temp_dir: ExtractedDirectory,
        entries: Vec<crate::archive::ExtractedEntry>,
        partial_error: Option<String>,
    },
    Error {
        path: PathBuf,
        error: String,
    },
}

impl ContainerResult {
    pub(super) fn partial_error(&self) -> Option<(PathBuf, String)> {
        match self {
            Self::Zip {
                path,
                partial_error: Some(error),
                ..
            }
            | Self::TempExtracted {
                path,
                partial_error: Some(error),
                ..
            } => Some((path.clone(), format!("{}: {error}", path.display()))),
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
