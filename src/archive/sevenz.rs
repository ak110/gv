use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result};

use super::{ArchiveContents, ArchiveHandler, ExtractedEntry};
use crate::extension_registry::ExtensionRegistry;

pub(super) const EXTENSIONS: &[&str] = &[".7z"];

pub struct SevenZHandler {
    registry: Arc<ExtensionRegistry>,
}

impl SevenZHandler {
    pub fn new(registry: Arc<ExtensionRegistry>) -> Self {
        Self { registry }
    }
}

impl ArchiveHandler for SevenZHandler {
    fn supported_extensions(&self) -> Vec<String> {
        EXTENSIONS.iter().map(ToString::to_string).collect()
    }

    fn extract_images(
        &self,
        archive_path: &Path,
        target_dir: &Path,
    ) -> Result<ArchiveContents<ExtractedEntry>> {
        let file = File::open(archive_path)
            .with_context(|| format!("アーカイブを開けない: {}", archive_path.display()))?;

        let mut contents = ArchiveContents::new();
        let registry = Arc::clone(&self.registry);

        let mut reader = sevenz_rust2::ArchiveReader::new(file, sevenz_rust2::Password::empty())
            .with_context(|| format!("7zアーカイブ読み取り失敗: {}", archive_path.display()))?;

        reader
            .for_each_entries(|entry, data_reader| {
                let entry_path = entry.name().to_string();

                if !super::is_image_entry(&entry_path, entry.is_directory(), &registry) {
                    return Ok(true);
                }

                let data = super::read_entry_limited(data_reader, entry.size(), &entry_path)
                    .map_err(|e| sevenz_rust2::Error::Other(format!("{e:#}").into()))?;

                let modified = if entry.has_last_modified_date {
                    entry.last_modified_date().into()
                } else {
                    std::time::SystemTime::UNIX_EPOCH
                };
                contents.store(target_dir, entry_path, &data, modified);

                Ok(true)
            })
            .with_context(|| format!("7zアーカイブ展開失敗: {}", archive_path.display()))?;

        Ok(contents)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_failure_is_distinguished_from_a_broken_7z() {
        let handler = SevenZHandler::new(Arc::new(ExtensionRegistry::new()));
        let dir = crate::test_helpers::TempDir::new("7z_write_failure");
        let path = dir.join("images.7z");
        crate::test_helpers::create_test_7z(&path, &[("1.png", b"1"), ("2.png", b"2")]);
        let contents = handler.extract_images(&path, &dir.join("missing")).unwrap();
        assert!(contents.entries.is_empty() && contents.write_failed);
        assert_eq!(contents.failures.len(), 2);

        let data = std::fs::read(&path).unwrap();
        std::fs::write(&path, &data[..data.len() / 2]).unwrap();
        assert!(handler.extract_images(&path, &dir).is_err());
    }

    #[test]
    fn nonexistent_7z_returns_error() {
        let reg = Arc::new(ExtensionRegistry::new());
        let manager = super::super::ArchiveManager::new(reg);
        let dir = crate::test_helpers::TempDir::new("7z_noexist");
        let error = manager
            .extract_images(&dir.join("missing.7z"), &dir)
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }
}
