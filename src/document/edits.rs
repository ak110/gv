use crate::file_info::FileSource;
use crate::image::DecodedImage;

pub(super) struct KeptEdit {
    pub source: FileSource,
    pub image: DecodedImage,
    pub unsaved: bool,
}

/// 表示していない画像の編集結果。未保存の編集はここでは捨てず、上限を超える前に`app`がユーザーへ確かめる。 (pyfltr: allow-comment)
pub(super) struct KeptEdits {
    edits: Vec<KeptEdit>,
    limit: usize,
}

impl KeptEdits {
    pub fn new(limit: usize) -> Self {
        Self {
            edits: Vec::new(),
            limit,
        }
    }

    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
    }

    pub fn keep(&mut self, edit: KeptEdit) {
        self.edits.push(edit);
    }

    pub fn take(&mut self, source: &FileSource) -> Option<KeptEdit> {
        let index = self.edits.iter().position(|edit| edit.source == *source)?;
        Some(self.edits.remove(index))
    }

    pub fn has_room_for(&self, size: usize, destination: &FileSource) -> bool {
        let unsaved: usize = self
            .unsaved()
            .filter(|edit| edit.source != *destination)
            .map(|edit| edit.image.memory_size())
            .sum();
        unsaved.saturating_add(size) <= self.limit
    }

    pub fn forget_saved_at(&mut self, path: &std::path::Path) {
        self.edits.retain(|edit| {
            if edit.unsaved {
                return true;
            }
            let Some(original) = edit.source.file_path() else {
                return true;
            };
            original != path
                && super::Document::canonicalize(original).as_deref().ok() != Some(path)
        });
    }

    pub fn trim_saved(&mut self) {
        let mut total: usize = self.edits.iter().map(|edit| edit.image.memory_size()).sum();
        let limit = self.limit;
        self.edits.retain(|edit| {
            if total <= limit || edit.unsaved {
                return true;
            }
            total -= edit.image.memory_size();
            false
        });
    }

    pub fn retain_sources(&mut self, keep: impl Fn(&FileSource) -> bool) {
        self.edits.retain(|edit| keep(&edit.source));
    }

    pub fn unsaved(&self) -> impl Iterator<Item = &KeptEdit> {
        self.edits.iter().filter(|edit| edit.unsaved)
    }

    pub fn clear(&mut self) {
        self.edits.clear();
    }
}
