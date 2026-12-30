use std::path::Path;
use std::sync::Arc;

use anyhow::Result;

use super::{ArchiveContents, ArchiveHandler, ExtractedEntry};
use crate::extension_registry::ExtensionRegistry;
use crate::susie::plugin::SharedPlugin;
use crate::susie::util::from_ansi;

pub struct SusieArchiveHandler {
    plugin: SharedPlugin,
    registry: Arc<ExtensionRegistry>,
    extensions: Vec<String>,
}

impl SusieArchiveHandler {
    pub fn new(plugin: SharedPlugin, registry: Arc<ExtensionRegistry>) -> Self {
        let extensions = plugin
            .lock()
            .expect("Susie plugin lock poisoned")
            .supported_extensions();
        Self {
            plugin,
            registry,
            extensions,
        }
    }
}

impl ArchiveHandler for SusieArchiveHandler {
    fn supported_extensions(&self) -> Vec<String> {
        self.extensions.clone()
    }

    fn extract_images(
        &self,
        archive_path: &Path,
        target_dir: &Path,
    ) -> Result<ArchiveContents<ExtractedEntry>> {
        let path_str = archive_path.to_string_lossy().to_string();
        let locked = self.plugin.lock().expect("Susie plugin lock poisoned");

        let entries = locked.get_archive_info(&path_str)?;

        let mut contents = ArchiveContents::new();

        for entry in &entries {
            let raw_filename = from_ansi(&entry.filename);

            if !super::is_image_entry(&raw_filename, false, &self.registry) {
                continue;
            }

            // ほかの形式と同じ上限を、記載された大きさと、プラグインが返した大きさ（get_file_to_memoryの中で複製前に検査）の両方へ当てる。 (pyfltr: allow-comment)
            super::check_declared_size(entry.filesize, &raw_filename)?;
            let position = { entry.position };
            match locked.get_file_to_memory(&path_str, position) {
                Ok(data) => {
                    let timestamp = { entry.timestamp };
                    let duration = std::time::Duration::from_secs(timestamp.unsigned_abs());
                    let modified = if timestamp >= 0 {
                        std::time::SystemTime::UNIX_EPOCH.checked_add(duration)
                    } else {
                        std::time::SystemTime::UNIX_EPOCH.checked_sub(duration)
                    }
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                    contents.store(target_dir, raw_filename, &data, modified);
                }
                Err(e) if e.is::<super::EntryTooLarge>() => {
                    return Err(e.context(format!("エントリ: {raw_filename}")));
                }
                Err(e) => {
                    contents.failures.push(format!(
                        "Susieアーカイブエントリ展開失敗: {raw_filename}: {e:#}"
                    ));
                }
            }
        }

        Ok(contents)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_the_plugin_cannot_extract_is_reported() {
        let plugin = crate::susie::plugin::SusiePlugin::with_unreadable_second_image();
        let handler = SusieArchiveHandler::new(
            Arc::new(std::sync::Mutex::new(plugin)),
            Arc::new(ExtensionRegistry::new()),
        );
        let dir = crate::test_helpers::TempDir::new("susie_partial");
        let contents = handler
            .extract_images(Path::new("images.fake"), &dir)
            .unwrap();
        let names: Vec<_> = contents.entries.iter().map(|entry| &entry.1).collect();
        assert_eq!(names, ["1.png"]);
        assert_eq!(std::fs::read(dir.join("1.png")).unwrap(), b"image");
        assert_eq!(contents.failures.len(), 1);
        assert!(contents.failures[0].contains("2.png"));
    }
}
