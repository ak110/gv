use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::Path;

use windows::Win32::Storage::FileSystem::{
    FILE_SHARE_DELETE, FILE_SHARE_READ, GetDriveTypeW, GetVolumePathNameW,
};
use windows::core::PCWSTR;

use crate::archive::ArchiveManager;

use super::types::{ContainerResult, ContentError, ZipBuffer};

pub(super) fn process_single_container(
    path: &Path,
    archive_manager: &ArchiveManager,
    is_pdf: fn(&Path) -> bool,
) -> ContainerResult {
    if is_pdf(path) {
        match crate::pdf_renderer::get_pdf_page_count_safe(path) {
            Ok(page_count) => ContainerResult::Pdf {
                path: path.to_path_buf(),
                page_count,
            },
            Err(e) => ContainerResult::Error {
                path: path.to_path_buf(),
                error: ContentError::new(format!("{e:#}")),
            },
        }
    } else if archive_manager.supports_on_demand(path) {
        let buffer = if let Some((mmap, file)) = map_local_archive(path) {
            ZipBuffer::Mmap { mmap, _file: file }
        } else {
            match std::fs::read(path) {
                Ok(data) => ZipBuffer::Memory(data),
                Err(e) => {
                    return ContainerResult::Error {
                        path: path.to_path_buf(),
                        error: ContentError::new(format!("アーカイブ読み込み失敗: {e}")),
                    };
                }
            }
        };
        match archive_manager.list_images_from_buffer(buffer.as_ref(), path) {
            Ok(contents) => {
                match ContentError::from_failures(&contents.failures, contents.write_failed) {
                    Some(error) if contents.entries.is_empty() => ContainerResult::Error {
                        path: path.to_path_buf(),
                        error,
                    },
                    partial_error => ContainerResult::Zip {
                        path: path.to_path_buf(),
                        buffer,
                        entries: contents.entries,
                        partial_error,
                    },
                }
            }
            Err(e) => ContainerResult::Error {
                path: path.to_path_buf(),
                error: ContentError::new(format!("{e:#}")),
            },
        }
    } else {
        let temp_dir =
            match crate::temp_cleanup::create_temp_dir(crate::temp_cleanup::TempPurpose::Archive) {
                Ok(dir) => dir,
                Err(e) => {
                    return ContainerResult::Error {
                        path: path.to_path_buf(),
                        error: ContentError::unwritable(format!("一時ディレクトリ作成失敗: {e}")),
                    };
                }
            };
        let temp_dir = super::types::ExtractedDirectory(temp_dir);
        match archive_manager.extract_images(path, &temp_dir.0) {
            Ok(contents) => {
                match ContentError::from_failures(&contents.failures, contents.write_failed) {
                    Some(error) if contents.entries.is_empty() => ContainerResult::Error {
                        path: path.to_path_buf(),
                        error,
                    },
                    partial_error => ContainerResult::TempExtracted {
                        path: path.to_path_buf(),
                        temp_dir,
                        entries: contents.entries,
                        partial_error,
                    },
                }
            }
            Err(e) => ContainerResult::Error {
                path: path.to_path_buf(),
                error: ContentError::new(format!("{e:#}")),
            },
        }
    }
}

const DRIVE_FIXED: u32 = 3;

/// memmap2はマップ中のファイルがプロセス内外で書き換わることを未定義動作とし、 (pyfltr: allow-comment)
/// ネットワーク・リムーバブルドライブでは切断後のページ読込が`EXCEPTION_IN_PAGE_ERROR`で異常終了しうる。 (pyfltr: allow-comment)
/// そのためローカル固定ドライブ上のファイルを、他プロセスの書込を拒否する共有モードで開けた時だけマップし、 (pyfltr: allow-comment)
/// それ以外は呼び出し側が全体を読み込む。 (pyfltr: allow-comment)
fn map_local_archive(path: &Path) -> Option<(memmap2::Mmap, File)> {
    if !is_on_fixed_drive(path) {
        return None;
    }
    // 名前の変更は従来どおり許し、書込だけを拒否する。既に書込用に開かれていれば共有違反で失敗する。 (pyfltr: allow-comment)
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
        .open(path)
        .ok()?;
    // SAFETY: fileはFILE_SHARE_WRITEなしで開いており、他プロセスは書込用に開けず、既存の書込用ハンドルがあれば (pyfltr: allow-comment)
    // 上のopenが失敗する。fileはZipBuffer::Mmapでマップと同じ期間保持し、本プロセスもマップ中に書き込まない。 (pyfltr: allow-comment)
    // マップ中のファイルは切り詰められず、ローカル固定ドライブのため切断によるページ読込の失敗も起きない。 (pyfltr: allow-comment)
    let mmap = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    Some((mmap, file))
}

fn is_on_fixed_drive(path: &Path) -> bool {
    let Ok(absolute) = std::path::absolute(path) else {
        return false;
    };
    let wide = crate::util::to_wide(&absolute.to_string_lossy());
    let mut volume = vec![0u16; wide.len().max(261)];
    // SAFETY: wideはNUL終端の文字列で、volumeは長さを添えて渡すため書込は範囲内に収まる。 (pyfltr: allow-comment)
    if unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut volume) }.is_err() {
        return false;
    }
    // SAFETY: GetVolumePathNameWが成功し、volumeはNUL終端のボリュームのルートを持つ。 (pyfltr: allow-comment)
    unsafe { GetDriveTypeW(PCWSTR(volume.as_ptr())) == DRIVE_FIXED }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_local_fixed_drive_file_and_blocks_writers() {
        let dir = crate::test_helpers::TempDir::new("container_map");
        let path = dir.join("a.zip");
        std::fs::write(&path, b"zip").unwrap();
        assert!(is_on_fixed_drive(&path));
        let (mmap, _file) = map_local_archive(&path).unwrap();
        assert_eq!(&mmap[..], b"zip");
        assert!(OpenOptions::new().write(true).open(&path).is_err());
    }

    #[test]
    fn free_space_is_suggested_only_when_writing_failed() {
        for write_failed in [true, false] {
            let error = ContentError::from_failures(&["a".into(), "b".into()], write_failed);
            let result = ContainerResult::Error {
                path: "a.rar".into(),
                error: error.unwrap(),
            };
            let notice = result.notice().unwrap();
            assert_eq!(notice.next_action.contains("空き容量"), write_failed);
            assert_eq!(notice.detail.unwrap(), "a.rar: a（ほか1件）");
        }
    }

    #[test]
    fn does_not_map_file_already_open_for_writing() {
        let dir = crate::test_helpers::TempDir::new("container_map_writer");
        let path = dir.join("a.zip");
        std::fs::write(&path, b"zip").unwrap();
        let _writer = OpenOptions::new().write(true).open(&path).unwrap();
        assert!(map_local_archive(&path).is_none());
    }
}
