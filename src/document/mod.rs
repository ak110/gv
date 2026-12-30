pub(crate) mod container;
mod edits;
pub(crate) mod types;
pub(crate) mod utils;

pub use types::{DocumentEvent, ErrorNotice, ZipBuffer};

const DECODE_FAILED_ACTION: &str =
    "ファイルが壊れていないか確認してください。他の画像へ移動すると表示を続けられます";
const PARTIAL_OPEN_ACTION: &str = "開けたコンテナの画像は表示を続けられます。開けなかったコンテナはファイルの破損やパスワード保護を確認してください";

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, RwLock};

use anyhow::{Context as _, Result};
use crossbeam_channel::{Receiver, Sender};

use crate::archive::ArchiveManager;
use crate::extension_registry::ExtensionRegistry;
use crate::file_info::FileSource;
use crate::file_list::{FileList, Navigation, NavigationDirection, SortOrder};
use crate::filter_spec::FilterKind;
use crate::image::{DecodedImage, DecoderChain};
use crate::persistent_filter::{FilterOperation, PersistentFilter};
use crate::prefetch::{PrefetchCoordinator, PrefetchEngine};

use self::container::process_single_container;
use self::edits::{KeptEdit, KeptEdits};
use self::types::{ContainerExpandEvent, ContainerResult, ContainerState};
use self::utils::{
    collect_folder_files_recursive, set_current_thread_background_io_priority, sort_paths_natural,
};

pub(crate) struct BookmarkSnapshot {
    pub entries: Vec<FileSource>,
    pub index: Option<usize>,
}

struct PreparedOpen {
    files: Vec<crate::file_info::FileInfo>,
    zip_buffers: HashMap<PathBuf, ZipBuffer>,
    archive_temp_dirs: Vec<types::ExtractedDirectory>,
    container_states: HashMap<PathBuf, ContainerState>,
    errors: Vec<(PathBuf, String)>,
    bookmark_errors: Vec<(PathBuf, String)>,
    sort_files: bool,
}

impl PreparedOpen {
    fn new(sort_files: bool) -> Self {
        Self {
            files: Vec::new(),
            zip_buffers: HashMap::new(),
            archive_temp_dirs: Vec::new(),
            container_states: HashMap::new(),
            errors: Vec::new(),
            bookmark_errors: Vec::new(),
            sort_files,
        }
    }

    fn has_openable_image(&self) -> bool {
        self.files.iter().any(|f| !f.source.is_pending_container())
    }

    fn integrate_container(&mut self, result: ContainerResult) -> bool {
        let file_entries = Document::build_container_entries(&result);
        match result {
            ContainerResult::Error { path, error }
            | ContainerResult::StartFailed { path, error } => {
                let detail = format!("{}: {error}", path.display());
                self.errors.push((path, detail));
                return false;
            }
            ContainerResult::Pdf { path, page_count } => {
                if page_count == 0 {
                    return false;
                }
                self.container_states.insert(path, ContainerState::Expanded);
            }
            ContainerResult::Zip {
                path,
                buffer,
                entries,
            } => {
                if entries.is_empty() {
                    return false;
                }
                self.zip_buffers.insert(path.clone(), buffer);
                self.container_states.insert(path, ContainerState::Expanded);
            }
            ContainerResult::TempExtracted {
                path,
                temp_dir,
                entries,
            } => {
                if entries.is_empty() {
                    return false;
                }
                self.archive_temp_dirs.push(temp_dir);
                self.container_states.insert(path, ContainerState::Expanded);
            }
        }
        let added = !file_entries.is_empty();
        self.files.extend(file_entries);
        added
    }

    fn push_pending_container(&mut self, path: PathBuf) {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let (file_size, modified) =
            std::fs::metadata(&path).map_or((0, std::time::SystemTime::UNIX_EPOCH), |m| {
                (
                    m.len(),
                    m.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                )
            });
        self.files.push(crate::file_info::FileInfo {
            source: FileSource::PendingContainer {
                container_path: path.clone(),
            },
            file_name,
            file_size,
            modified,
            marked: false,
            load_failed: false,
        });
        self.container_states.insert(path, ContainerState::Pending);
    }
}

struct BookmarkSelection {
    entries: Vec<FileSource>,
    index: usize,
    candidates: Vec<FileSource>,
}

impl BookmarkSelection {
    fn from_data(data: &crate::bookmark::BookmarkData) -> Self {
        let candidates = data.entries.iter().skip(data.index).cloned().collect();
        Self {
            entries: data.entries.clone(),
            index: data.index,
            candidates,
        }
    }

    fn has_existing_file_target(&self) -> bool {
        for source in &self.candidates {
            match source {
                FileSource::File(path) => {
                    if path.exists() {
                        return true;
                    }
                }
                FileSource::ArchiveEntry { archive: path, .. }
                | FileSource::PdfPage { pdf_path: path, .. }
                | FileSource::PendingContainer {
                    container_path: path,
                } => {
                    if path.exists() {
                        return false;
                    }
                }
            }
        }
        false
    }

    fn preferred_containers(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for source in &self.candidates {
            match source {
                FileSource::File(path) => {
                    if path.exists() {
                        break;
                    }
                }
                FileSource::ArchiveEntry { archive: path, .. }
                | FileSource::PdfPage { pdf_path: path, .. }
                | FileSource::PendingContainer {
                    container_path: path,
                } => {
                    if path.exists() && !out.contains(path) {
                        out.push(path.clone());
                    }
                }
            }
        }
        out
    }

    fn select_in(&self, file_list: &mut FileList) {
        let target = self.candidates.iter().find_map(|source| {
            let files = file_list.files();
            match source {
                FileSource::File(_) => {
                    let earlier = self.entries[..self.index.min(self.entries.len())]
                        .iter()
                        .filter(|s| *s == source)
                        .count();
                    files
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| &f.source == source)
                        .nth(earlier)
                        .map(|(index, _)| index)
                }
                FileSource::PendingContainer { container_path } => files.iter().position(|f| {
                    f.source.bookmark_container_key().as_ref() == Some(container_path)
                }),
                FileSource::ArchiveEntry { archive: path, .. }
                | FileSource::PdfPage { pdf_path: path, .. } => files
                    .iter()
                    .position(|f| FileList::source_matches(&f.source, source))
                    .or_else(|| {
                        files.iter().position(|f| {
                            matches!(
                                &f.source,
                                FileSource::PendingContainer { container_path }
                                    if container_path == path
                            )
                        })
                    }),
            }
        });
        if let Some(index) = target {
            file_list.navigate(Navigation::To(index));
        } else if file_list.len() > 0 {
            file_list.navigate(Navigation::Last);
        }
    }
}

type ExpandFn = Arc<dyn Fn(&Path) -> ContainerResult + Send + Sync>;

struct SharedQueueState {
    closed: bool,
    all_done_sent: bool,
    bg_queue: VecDeque<PathBuf>,
    priority_target: Option<PathBuf>,
    in_flight: HashSet<PathBuf>,
    completed: HashSet<PathBuf>,
    bg_running: bool,
    priority_running: bool,
}

struct SharedExpansionQueue {
    state: Mutex<SharedQueueState>,
    cvar: Condvar,
}

impl SharedExpansionQueue {
    fn new(paths: Vec<PathBuf>, priority: Option<PathBuf>) -> Self {
        Self {
            state: Mutex::new(SharedQueueState {
                closed: false,
                all_done_sent: false,
                bg_queue: paths.into(),
                priority_target: priority,
                in_flight: HashSet::new(),
                completed: HashSet::new(),
                bg_running: true,
                priority_running: false,
            }),
            cvar: Condvar::new(),
        }
    }
}

struct ActiveExpansion {
    rx: Receiver<ContainerExpandEvent>,
    tx: Sender<ContainerExpandEvent>,
    queue: Arc<SharedExpansionQueue>,
    expand_fn: ExpandFn,
    ui_notify: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[derive(Default)]
struct ExpansionJob {
    generation: u64,
    active: Option<ActiveExpansion>,
}

impl ExpansionJob {
    fn sync_schedule(
        &mut self,
        paths: Vec<PathBuf>,
        priority: Option<PathBuf>,
        expand_fn: ExpandFn,
        ui_notify: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        if let Some(active) = &self.active {
            let spawn_priority = {
                let mut state = active
                    .queue
                    .state
                    .lock()
                    .expect("expansion queue lock poisoned");
                if state.closed {
                    false
                } else {
                    state.bg_queue = paths
                        .into_iter()
                        .filter(|p| !state.in_flight.contains(p) && !state.completed.contains(p))
                        .collect();
                    state.priority_target = priority
                        .filter(|p| !state.in_flight.contains(p) && !state.completed.contains(p));
                    let need_priority = state.priority_target.is_some() && !state.priority_running;
                    if need_priority {
                        state.priority_running = true;
                    }
                    active.queue.cvar.notify_all();
                    need_priority
                }
            };
            if spawn_priority {
                spawn_priority_worker(
                    Arc::clone(&active.queue),
                    active.tx.clone(),
                    Arc::clone(&active.expand_fn),
                    active.ui_notify.clone(),
                    self.generation,
                );
            }
            return;
        }

        if paths.is_empty() && priority.is_none() {
            return;
        }

        let (tx, rx) = crossbeam_channel::unbounded();
        let queue = Arc::new(SharedExpansionQueue::new(paths, priority));
        let spawn_priority = {
            let mut state = queue.state.lock().expect("expansion queue lock poisoned");
            if state.priority_target.is_some() {
                state.priority_running = true;
                true
            } else {
                false
            }
        };
        let generation = self.generation;
        self.active = Some(ActiveExpansion {
            rx,
            tx: tx.clone(),
            queue: Arc::clone(&queue),
            expand_fn: Arc::clone(&expand_fn),
            ui_notify: ui_notify.clone(),
        });

        if let Err(error) = spawn_bg_worker(
            Arc::clone(&queue),
            tx.clone(),
            Arc::clone(&expand_fn),
            ui_notify.clone(),
            generation,
        ) {
            let mut state = queue.state.lock().expect("expansion queue lock poisoned");
            state.bg_running = false;
            state.priority_running = false;
            state.priority_target = None;
            while let Some(path) = state.bg_queue.pop_front() {
                state.completed.insert(path.clone());
                let _ = tx.send(ContainerExpandEvent::Expanded {
                    container_path: path.clone(),
                    result: ContainerResult::StartFailed {
                        path,
                        error: error.to_string(),
                    },
                    generation,
                });
            }
            send_all_done_if_finished(&mut state, &tx, generation);
            drop(state);
            if let Some(notify) = ui_notify {
                notify();
            }
            return;
        }
        if spawn_priority {
            spawn_priority_worker(queue, tx, expand_fn, ui_notify, generation);
        }
    }

    fn cancel_and_advance(&mut self) {
        if let Some(active) = self.active.take() {
            let mut state = active
                .queue
                .state
                .lock()
                .expect("expansion queue lock poisoned");
            state.closed = true;
            state.bg_queue.clear();
            state.priority_target = None;
            active.queue.cvar.notify_all();
        }
        self.generation += 1;
    }

    fn poll(&mut self) -> Option<(PathBuf, ContainerResult)> {
        loop {
            match self.active.as_ref()?.rx.try_recv() {
                Ok(ContainerExpandEvent::AllDone { generation }) => {
                    if generation == self.generation {
                        self.active = None;
                        return None;
                    }
                }
                Ok(ContainerExpandEvent::Expanded {
                    container_path,
                    result,
                    generation,
                }) => {
                    if generation == self.generation {
                        return Some((container_path, result));
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => return None,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.active = None;
                    return None;
                }
            }
        }
    }
}

fn send_all_done_if_finished(
    state: &mut SharedQueueState,
    tx: &Sender<ContainerExpandEvent>,
    generation: u64,
) -> bool {
    if !state.closed
        && !state.all_done_sent
        && state.bg_queue.is_empty()
        && state.priority_target.is_none()
        && state.in_flight.is_empty()
    {
        state.all_done_sent = true;
        let _ = tx.send(ContainerExpandEvent::AllDone { generation });
        true
    } else {
        false
    }
}

fn finish_expanded(
    queue: &SharedExpansionQueue,
    tx: &Sender<ContainerExpandEvent>,
    ui_notify: Option<&Arc<dyn Fn() + Send + Sync>>,
    generation: u64,
    path: PathBuf,
    result: ContainerResult,
) {
    let notified = {
        let mut state = queue.state.lock().expect("expansion queue lock poisoned");
        state.in_flight.remove(&path);
        state.completed.insert(path.clone());
        let send_result = !state.closed;
        if send_result {
            let _ = tx.send(ContainerExpandEvent::Expanded {
                container_path: path,
                result,
                generation,
            });
            send_all_done_if_finished(&mut state, tx, generation);
        }
        queue.cvar.notify_all();
        send_result
    };
    if notified && let Some(notify) = ui_notify {
        notify();
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static FAILED_WORKER: std::cell::Cell<&'static str> = const {std::cell::Cell::new("")};
}

fn spawn_expansion(name: &str, work: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    #[cfg(test)]
    if FAILED_WORKER.get() == name {
        FAILED_WORKER.set("");
        return Err(std::io::Error::other("thread creation failed"));
    }
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(work)
        .map(|_| ())
}

fn spawn_bg_worker(
    queue: Arc<SharedExpansionQueue>,
    tx: Sender<ContainerExpandEvent>,
    expand_fn: ExpandFn,
    ui_notify: Option<Arc<dyn Fn() + Send + Sync>>,
    generation: u64,
) -> std::io::Result<()> {
    spawn_expansion("bg-expansion", move || {
        if let Err(e) = set_current_thread_background_io_priority() {
            eprintln!("背景展開スレッドの I/O 優先度設定に失敗: {e}");
        }
        loop {
            let (next, sent_done) = {
                let mut state = queue.state.lock().expect("expansion queue lock poisoned");
                loop {
                    if state.closed {
                        state.bg_running = false;
                        queue.cvar.notify_all();
                        return;
                    }
                    let mut chosen = None;
                    while let Some(path) = state.bg_queue.pop_front() {
                        if !state.in_flight.contains(&path) && !state.completed.contains(&path) {
                            state.in_flight.insert(path.clone());
                            chosen = Some(path);
                            break;
                        }
                    }
                    if chosen.is_some() {
                        break (chosen, false);
                    }
                    if !state.in_flight.is_empty() || state.priority_target.is_some() {
                        state = queue
                            .cvar
                            .wait(state)
                            .expect("expansion queue lock poisoned");
                        continue;
                    }
                    state.bg_running = false;
                    let sent = send_all_done_if_finished(&mut state, &tx, generation);
                    queue.cvar.notify_all();
                    break (None, sent);
                }
            };
            let Some(path) = next else {
                if sent_done && let Some(notify) = &ui_notify {
                    notify();
                }
                break;
            };
            let result = expand_fn(&path);
            finish_expanded(&queue, &tx, ui_notify.as_ref(), generation, path, result);
        }
    })
}

fn spawn_priority_worker(
    queue: Arc<SharedExpansionQueue>,
    tx: Sender<ContainerExpandEvent>,
    expand_fn: ExpandFn,
    ui_notify: Option<Arc<dyn Fn() + Send + Sync>>,
    generation: u64,
) {
    let shared = Arc::clone(&queue);
    if let Err(error) = spawn_expansion("priority-expansion", move || {
        loop {
            let (next, sent_done) = {
                let mut state = queue.state.lock().expect("expansion queue lock poisoned");
                loop {
                    if state.closed {
                        state.priority_running = false;
                        queue.cvar.notify_all();
                        return;
                    }
                    if let Some(path) = state.priority_target.take() {
                        if !state.in_flight.contains(&path) && !state.completed.contains(&path) {
                            state.bg_queue.retain(|p| p != &path);
                            state.in_flight.insert(path.clone());
                            break (Some(path), false);
                        }
                        queue.cvar.notify_all();
                        continue;
                    }
                    if !state.bg_running && state.bg_queue.is_empty() && state.in_flight.is_empty()
                    {
                        state.priority_running = false;
                        let sent = send_all_done_if_finished(&mut state, &tx, generation);
                        queue.cvar.notify_all();
                        break (None, sent);
                    }
                    state = queue
                        .cvar
                        .wait(state)
                        .expect("expansion queue lock poisoned");
                }
            };
            let Some(path) = next else {
                if sent_done && let Some(notify) = &ui_notify {
                    notify();
                }
                break;
            };
            let result = expand_fn(&path);
            finish_expanded(&queue, &tx, ui_notify.as_ref(), generation, path, result);
        }
    }) {
        let mut state = shared.state.lock().expect("expansion queue lock poisoned");
        state.priority_running = false;
        state.priority_target = None;
        shared.cvar.notify_all();
        eprintln!("優先展開を開始できないため背景展開を続けます: {error}");
    }
}

struct CurrentEdit {
    source: Option<FileSource>,
    unsaved: bool,
}

pub struct Document {
    event_sender: Sender<DocumentEvent>,
    decoder: Arc<DecoderChain>,
    current_image: Option<DecodedImage>,
    file_list: FileList,
    prefetch_coord: PrefetchCoordinator,
    archive_manager: Arc<ArchiveManager>,
    archive_temp_dirs: Vec<types::ExtractedDirectory>,
    zip_buffers: Arc<RwLock<HashMap<PathBuf, ZipBuffer>>>,
    current_edit: Option<CurrentEdit>,
    kept_edits: KeptEdits,
    persistent_filter: PersistentFilter,
    expansion: ExpansionJob,
    container_states: HashMap<PathBuf, ContainerState>,
    last_navigation_direction: NavigationDirection,
    pending_bookmark: Option<BookmarkSelection>,
    pending_navigation_intent: Option<(PathBuf, NavigationDirection)>,
    ui_notify: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    test_expander: Option<ExpandFn>,
}

impl Document {
    pub fn new(
        event_sender: Sender<DocumentEvent>,
        decoder: Arc<DecoderChain>,
        registry: Arc<ExtensionRegistry>,
        archive_manager: ArchiveManager,
        default_sort: SortOrder,
    ) -> Self {
        let mut file_list = FileList::new(registry);
        file_list.set_sort_order(default_sort);
        Self {
            event_sender,
            decoder,
            current_image: None,
            file_list,
            prefetch_coord: PrefetchCoordinator::new(),
            archive_manager: Arc::new(archive_manager),
            archive_temp_dirs: Vec::new(),
            zip_buffers: Arc::new(RwLock::new(HashMap::new())),
            current_edit: None,
            kept_edits: KeptEdits::new(usize::MAX),
            persistent_filter: PersistentFilter::new(),
            expansion: ExpansionJob::default(),
            container_states: HashMap::new(),
            last_navigation_direction: NavigationDirection::Forward,
            pending_bookmark: None,
            pending_navigation_intent: None,
            ui_notify: None,
            #[cfg(test)]
            test_expander: None,
        }
    }

    pub fn start_prefetch(
        &mut self,
        notify: Arc<dyn Fn() + Send + Sync>,
        cache_budget: usize,
        base_image_size: usize,
    ) -> Result<()> {
        self.ui_notify = Some(Arc::clone(&notify));
        let engine = PrefetchEngine::new(
            Box::new(move || notify()),
            Arc::clone(&self.decoder),
            Arc::clone(&self.archive_manager),
            Arc::clone(&self.zip_buffers),
        )?;
        self.prefetch_coord
            .start(engine, cache_budget, base_image_size);
        Ok(())
    }

    pub fn process_prefetch_responses(&mut self) {
        if let Some(image) = self
            .prefetch_coord
            .process_responses(self.file_list.current_index(), self.current_image.is_some())
        {
            self.set_current_image(Some(image));
        }
    }

    fn schedule_prefetch(&mut self) {
        let Some(center) = self.file_list.current_index() else {
            return;
        };
        self.prefetch_coord
            .reschedule(center, self.file_list.files(), &self.persistent_filter);
    }

    pub fn file_saved(&mut self, path: &Path) {
        self.forget_saved_at(path);
        self.invalidate_cache();
        self.schedule_prefetch();
    }

    fn forget_saved_at(&mut self, path: &Path) {
        let canonical = Self::canonicalize(path);
        self.kept_edits
            .forget_saved_at(canonical.as_deref().unwrap_or(path));
    }

    fn invalidate_cache(&mut self) {
        self.prefetch_coord.invalidate();
        self.file_list.clear_failed();
    }

    pub fn open(&mut self, path: &Path) -> Result<()> {
        let path = Self::canonicalize(path)?;

        if crate::bookmark::is_bookmark_file(&path) {
            return self.open_bookmark(&path);
        }

        if Self::is_pdf(&path) {
            return self.open_pdf(&path);
        }

        if self.archive_manager.is_archive(&path) {
            return self.open_archive(&path);
        }

        let Some(folder) = path.parent() else {
            return self.open_single(&path);
        };
        let mut prepared = PreparedOpen::new(false);
        prepared.files = self.file_list.collect_folder_entries(folder)?;
        self.commit_open(
            prepared,
            "画像ファイルが存在しない",
            "読み込みに失敗",
            |file_list| {
                if !file_list.set_current_by_path(&path) && file_list.len() > 0 {
                    file_list.navigate(Navigation::To(0));
                }
            },
        )
    }

    pub fn open_single(&mut self, path: &Path) -> Result<()> {
        let path = Self::canonicalize(path)?;
        let info = crate::file_info::FileInfo::from_path(&path)?;
        let mut prepared = PreparedOpen::new(false);
        prepared.files.push(info);
        self.commit_open(
            prepared,
            "画像ファイルが存在しない",
            "読み込みに失敗",
            |file_list| {
                file_list.navigate(Navigation::To(0));
            },
        )
    }

    fn open_bookmark(&mut self, bookmark_path: &Path) -> Result<()> {
        let is_archive = |p: &Path| self.archive_manager.is_archive(p);
        let data = crate::bookmark::load_bookmark_from_path(bookmark_path, &is_archive)?;
        self.load_bookmark_data(data)
    }

    fn open_archive(&mut self, archive_path: &Path) -> Result<()> {
        self.open_containers(&[archive_path.to_path_buf()])
    }

    fn open_pdf(&mut self, pdf_path: &Path) -> Result<()> {
        self.open_containers(&[pdf_path.to_path_buf()])
    }

    fn reset_document_state(&mut self) {
        self.expansion.cancel_and_advance();
        self.cleanup_archive_temp();
        self.invalidate_cache();
        self.file_list.clear();
        self.container_states.clear();
        self.pending_bookmark = None;
        self.pending_navigation_intent = None;
        self.set_current_image(None);
        self.current_edit = None;
        self.kept_edits.clear();
        let _ = self.event_sender.send(DocumentEvent::FileListChanged);
    }

    fn set_current_image(&mut self, image: Option<DecodedImage>) {
        self.current_image = image;
        let _ = self.event_sender.send(DocumentEvent::ImageReady);
    }

    pub fn open_containers(&mut self, paths: &[PathBuf]) -> Result<()> {
        let mut prepared = PreparedOpen::new(true);
        self.prepare_containers(paths, &[], false, &mut prepared);
        self.commit_open(
            prepared,
            "コンテナ内に画像ファイルが存在しない",
            "全てのコンテナの読み込みに失敗",
            |file_list| {
                if file_list.len() > 0 {
                    file_list.navigate(Navigation::To(0));
                }
            },
        )
    }

    pub fn open_multiple(&mut self, paths: &[PathBuf]) -> Result<()> {
        let mut prepared = PreparedOpen::new(true);
        let mut canonical_inputs: Vec<PathBuf> = Vec::new();
        for raw in paths {
            if let Ok(meta) = std::fs::symlink_metadata(raw)
                && utils::is_reparse_point(&meta)
            {
                continue;
            }
            let canon = match Self::canonicalize(raw) {
                Err(e) if crate::bookmark::is_bookmark_file(raw) => {
                    prepared
                        .bookmark_errors
                        .push((raw.clone(), format!("{e:#}")));
                    continue;
                }
                other => other?,
            };
            if !canonical_inputs.contains(&canon) {
                canonical_inputs.push(canon);
            }
        }

        let mut filtered_inputs: Vec<PathBuf> = Vec::new();
        for path in &canonical_inputs {
            let is_descendant = canonical_inputs
                .iter()
                .any(|other| other != path && path.starts_with(other));
            if !is_descendant {
                filtered_inputs.push(path.clone());
            }
        }

        sort_paths_natural(&mut filtered_inputs);

        let mut toplevel_containers: Vec<PathBuf> = Vec::new();
        let mut folder_containers: Vec<PathBuf> = Vec::new();
        let mut bookmarks: Vec<PathBuf> = Vec::new();
        for path in &filtered_inputs {
            if path.is_dir() {
                for entry_path in collect_folder_files_recursive(path) {
                    if crate::bookmark::is_bookmark_file(&entry_path) {
                        bookmarks.push(entry_path);
                    } else if self.is_container(&entry_path) {
                        folder_containers.push(entry_path);
                    } else if let Some(name) = entry_path.file_name().and_then(|n| n.to_str())
                        && self.file_list.registry().is_image_extension(name)
                        && let Ok(info) = crate::file_info::FileInfo::from_path(&entry_path)
                    {
                        prepared.files.push(info);
                    }
                }
            } else if crate::bookmark::is_bookmark_file(path) {
                bookmarks.push(path.clone());
            } else if self.is_container(path) {
                toplevel_containers.push(path.clone());
            } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && self.file_list.registry().is_image_extension(name)
                && let Ok(info) = crate::file_info::FileInfo::from_path(path)
            {
                prepared.files.push(info);
            }
        }

        let mut loaded_bookmarks: Vec<crate::bookmark::BookmarkData> = Vec::new();
        for bm_path in &bookmarks {
            let is_archive = |p: &Path| self.archive_manager.is_archive(p);
            let data = match crate::bookmark::load_bookmark_from_path(bm_path, &is_archive) {
                Ok(data) => data,
                Err(e) => {
                    prepared
                        .bookmark_errors
                        .push((bm_path.clone(), format!("{e:#}")));
                    continue;
                }
            };
            for source in &data.entries {
                match source {
                    FileSource::File(path) => {
                        if path.exists()
                            && let Ok(info) = crate::file_info::FileInfo::from_path(path)
                        {
                            prepared.files.push(info);
                        }
                    }
                    FileSource::ArchiveEntry { archive: path, .. }
                    | FileSource::PdfPage { pdf_path: path, .. }
                    | FileSource::PendingContainer {
                        container_path: path,
                    } => {
                        if path.exists()
                            && !toplevel_containers.contains(path)
                            && !folder_containers.contains(path)
                        {
                            toplevel_containers.push(path.clone());
                        }
                    }
                }
            }
            loaded_bookmarks.push(data);
        }

        let single_selection = (bookmarks.len() == 1 && loaded_bookmarks.len() == 1)
            .then(|| BookmarkSelection::from_data(&loaded_bookmarks[0]));
        let preferred = single_selection
            .as_ref()
            .map(BookmarkSelection::preferred_containers)
            .unwrap_or_default();
        let skip_sync = single_selection
            .as_ref()
            .is_some_and(BookmarkSelection::has_existing_file_target);

        sort_paths_natural(&mut toplevel_containers);
        let mut containers: Vec<PathBuf> = toplevel_containers;
        containers.extend(folder_containers);

        self.prepare_containers(&containers, &preferred, skip_sync, &mut prepared);
        self.commit_open(
            prepared,
            "画像ファイルが存在しない",
            "読み込みに失敗",
            |file_list| {
                if let Some(selection) = &single_selection {
                    selection.select_in(file_list);
                } else if file_list.len() > 0 {
                    file_list.navigate(Navigation::To(0));
                }
            },
        )?;
        if self.pending_navigation_intent.is_some() {
            self.pending_bookmark = single_selection;
        }
        Ok(())
    }

    fn commit_open(
        &mut self,
        prepared: PreparedOpen,
        empty_message: &str,
        all_failed_message: &str,
        select_initial: impl FnOnce(&mut FileList),
    ) -> Result<()> {
        let openable = prepared.has_openable_image();
        if !openable {
            let errors = prepared
                .errors
                .iter()
                .chain(&prepared.bookmark_errors)
                .map(|(_, detail)| detail.as_str())
                .collect::<Vec<_>>();
            if errors.is_empty() {
                anyhow::bail!("{empty_message}");
            }
            anyhow::bail!("{all_failed_message}:\n{}", errors.join("\n"));
        }

        self.reset_document_state();

        self.zip_buffers
            .write()
            .expect("zip_buffers lock poisoned")
            .extend(prepared.zip_buffers);
        self.archive_temp_dirs.extend(prepared.archive_temp_dirs);
        self.container_states = prepared.container_states;
        for info in prepared.files {
            self.file_list.push(info);
        }
        if prepared.sort_files {
            self.file_list.sort_current();
        }
        select_initial(&mut self.file_list);

        for (kind, action, errors) in [
            (
                "ブックマーク",
                "ブックマークの所在と内容を確認してください",
                prepared.bookmark_errors,
            ),
            ("コンテナ", PARTIAL_OPEN_ACTION, prepared.errors),
        ] {
            if !errors.is_empty() {
                let notice = ErrorNotice::new(kind, action).with_targets(errors);
                let _ = self.event_sender.send(DocumentEvent::Error(notice));
            }
        }

        let _ = self.event_sender.send(DocumentEvent::FileListChanged);
        self.sync_background_expansion(None);
        self.load_current();
        Ok(())
    }

    fn prepare_containers(
        &self,
        paths: &[PathBuf],
        preferred: &[PathBuf],
        skip_sync_if_openable: bool,
        prepared: &mut PreparedOpen,
    ) {
        if paths.is_empty() {
            return;
        }

        let mut tried: HashSet<PathBuf> = HashSet::new();
        let mut expanded_any = false;

        if skip_sync_if_openable && prepared.has_openable_image() {
            for path in paths {
                prepared.push_pending_container(path.clone());
            }
            return;
        }

        for path in preferred {
            if !paths.contains(path) || !tried.insert(path.clone()) {
                continue;
            }
            let result = process_single_container(path, &self.archive_manager, Self::is_pdf);
            if prepared.integrate_container(result) {
                expanded_any = true;
                break;
            }
        }

        if !expanded_any {
            for path in paths {
                if !tried.insert(path.clone()) {
                    continue;
                }
                let result = process_single_container(path, &self.archive_manager, Self::is_pdf);
                let ok = prepared.integrate_container(result);
                if ok || prepared.has_openable_image() {
                    break;
                }
            }
        }

        for path in paths {
            if !tried.contains(path) {
                prepared.push_pending_container(path.clone());
            }
        }
    }

    fn build_container_entries(result: &ContainerResult) -> Vec<crate::file_info::FileInfo> {
        let mut entries = Vec::new();
        match result {
            ContainerResult::Error { .. } | ContainerResult::StartFailed { .. } => {}
            ContainerResult::Pdf { path, page_count } => {
                let metadata = std::fs::metadata(path).ok();
                let pdf_file_size = metadata.as_ref().map_or(0, std::fs::Metadata::len);
                let modified = metadata
                    .and_then(|m| m.modified().ok())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                for i in 0..*page_count {
                    entries.push(crate::file_info::FileInfo {
                        source: FileSource::PdfPage {
                            pdf_path: path.clone(),
                            page_index: i,
                        },
                        file_name: format!("Page {:03}", i + 1),
                        file_size: pdf_file_size,
                        modified,
                        marked: false,
                        load_failed: false,
                    });
                }
            }
            ContainerResult::Zip {
                path,
                entries: archive_entries,
                ..
            } => {
                for entry in archive_entries {
                    entries.push(crate::file_info::FileInfo {
                        source: FileSource::ArchiveEntry {
                            archive: path.clone(),
                            entry: entry.entry_name.clone(),
                            on_demand: true,
                            temp_path: None,
                            entry_index: Some(entry.entry_index),
                        },
                        file_name: entry.file_name.clone(),
                        file_size: entry.file_size,
                        modified: entry.modified,
                        marked: false,
                        load_failed: false,
                    });
                }
            }
            ContainerResult::TempExtracted {
                path,
                entries: temp_entries,
                ..
            } => {
                for (temp_path, entry_name, modified) in temp_entries {
                    if let Ok(mut info) = crate::file_info::FileInfo::from_path(temp_path) {
                        info.source = FileSource::ArchiveEntry {
                            archive: path.clone(),
                            entry: entry_name.clone(),
                            on_demand: false,
                            temp_path: Some(temp_path.clone()),
                            entry_index: None,
                        };
                        info.modified = *modified;
                        info.file_name = crate::archive::extract_filename(entry_name).to_string();
                        entries.push(info);
                    }
                }
            }
        }
        entries
    }

    fn make_expand_fn(&self) -> ExpandFn {
        #[cfg(test)]
        if let Some(expander) = &self.test_expander {
            return Arc::clone(expander);
        }
        let archive_manager = Arc::clone(&self.archive_manager);
        Arc::new(move |path: &Path| process_single_container(path, &archive_manager, Self::is_pdf))
    }

    fn sync_background_expansion(&mut self, priority: Option<PathBuf>) {
        let current_idx = self.file_list.current_index().unwrap_or(0);
        let mut pending_paths: Vec<(usize, PathBuf)> = Vec::new();
        for (i, file) in self.file_list.files().iter().enumerate() {
            if let FileSource::PendingContainer { container_path } = &file.source {
                if matches!(
                    self.container_states.get(container_path),
                    Some(ContainerState::Expanded)
                ) {
                    continue;
                }
                pending_paths.push((i, container_path.clone()));
            }
        }

        let pending_set: HashSet<&PathBuf> = pending_paths.iter().map(|(_, p)| p).collect();
        self.container_states
            .retain(|path, state| *state == ContainerState::Expanded || pending_set.contains(path));

        pending_paths.sort_by_key(|(idx, _)| (*idx as isize - current_idx as isize).unsigned_abs());
        let paths: Vec<PathBuf> = pending_paths.into_iter().map(|(_, p)| p).collect();

        for path in &paths {
            self.container_states
                .insert(path.clone(), ContainerState::InFlight);
        }

        let priority = priority
            .filter(|p| !matches!(self.container_states.get(p), Some(ContainerState::Expanded)));

        let expand_fn = self.make_expand_fn();
        self.expansion
            .sync_schedule(paths, priority, expand_fn, self.ui_notify.clone());
    }

    pub fn process_expand_results(&mut self) {
        let mut applied = false;
        let mut intent_resolved = false;

        while let Some((container_path, result)) = self.expansion.poll() {
            let Some(idx) = self.find_pending_index(&container_path) else {
                continue;
            };

            let (direction, was_intent) = match &self.pending_navigation_intent {
                Some((p, d)) if *p == container_path => (*d, true),
                _ => (NavigationDirection::Forward, false),
            };

            let _ = self.apply_container_result(idx, &container_path, result, direction);
            applied = true;
            if was_intent {
                self.pending_navigation_intent = None;
                intent_resolved = true;
            }
        }

        if applied {
            self.invalidate_cache();
            if intent_resolved && self.file_list.current_index().is_some() {
                if let Some(selection) = self.pending_bookmark.take() {
                    selection.select_in(&mut self.file_list);
                    if self
                        .current_source()
                        .is_some_and(FileSource::is_pending_container)
                    {
                        self.pending_bookmark = Some(selection);
                    }
                }
                self.load_current();
            } else {
                self.schedule_prefetch();
            }
            let _ = self.event_sender.send(DocumentEvent::FileListChanged);
            self.send_navigation_changed();
        }
    }

    fn find_pending_index(&self, container_path: &Path) -> Option<usize> {
        self.file_list.files().iter().position(|f| match &f.source {
            FileSource::PendingContainer { container_path: cp } => cp == container_path,
            _ => false,
        })
    }

    pub fn expand_progress(&self) -> Option<(usize, usize)> {
        let total = self.container_states.len();
        if total == 0 {
            return None;
        }
        let done = self
            .container_states
            .values()
            .filter(|s| **s == ContainerState::Expanded)
            .count();
        if done >= total {
            None
        } else {
            Some((done, total))
        }
    }

    fn apply_container_result(
        &mut self,
        index: usize,
        container_path: &Path,
        result: ContainerResult,
        direction: NavigationDirection,
    ) -> Result<()> {
        match result {
            ContainerResult::Error {
                ref path,
                ref error,
            }
            | ContainerResult::StartFailed {
                ref path,
                ref error,
            } => {
                let msg = format!("{}: {error}", path.display());
                self.file_list.remove_at(index);
                self.container_states
                    .insert(container_path.to_path_buf(), ContainerState::Expanded);
                let notice = if matches!(result, ContainerResult::StartFailed { .. }) {
                    ErrorNotice::new(
                        "展開を開始できなかったコンテナ",
                        "ぐらびゅを再起動し、該当するコンテナを開き直してください",
                    )
                } else {
                    ErrorNotice::new("コンテナ", PARTIAL_OPEN_ACTION)
                };
                let _ = self.event_sender.send(DocumentEvent::Error(
                    notice.with_targets(vec![(path.clone(), msg.clone())]),
                ));
                anyhow::bail!("コンテナ展開失敗: {msg}");
            }
            result => {
                let entries = Self::build_container_entries(&result);

                if !entries.is_empty() {
                    if let ContainerResult::Zip { path, buffer, .. } = result {
                        self.zip_buffers
                            .write()
                            .expect("zip_buffers lock poisoned")
                            .insert(path, buffer);
                    } else if let ContainerResult::TempExtracted { temp_dir, .. } = result {
                        self.archive_temp_dirs.push(temp_dir);
                    }
                }

                self.file_list
                    .expand_container_at(index, entries, direction);
                self.container_states
                    .insert(container_path.to_path_buf(), ContainerState::Expanded);

                Ok(())
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_background_expansion_for_test(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while self.file_list.has_pending() || self.expansion.active.is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "背景展開の完了待ちがタイムアウトしました"
            );
            self.process_expand_results();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    pub(crate) fn bookmark_snapshot(&self) -> BookmarkSnapshot {
        BookmarkSnapshot {
            entries: self
                .file_list
                .files()
                .iter()
                .map(|file| file.source.clone())
                .collect(),
            index: self.file_list.current_index(),
        }
    }

    fn is_pdf(path: &Path) -> bool {
        ExtensionRegistry::is_pdf_path(path)
    }

    fn cleanup_archive_temp(&mut self) {
        self.archive_temp_dirs.clear();
        self.zip_buffers
            .write()
            .expect("zip_buffers lock poisoned")
            .clear();
    }

    pub fn open_folder(&mut self, folder: &Path) -> Result<()> {
        std::fs::read_dir(folder)?;
        self.open_multiple(&[folder.to_path_buf()])
    }

    pub fn navigate(&mut self, navigation: Navigation) -> bool {
        let previous = self.file_list.current_index();
        if !self.file_list.navigate(navigation) {
            return false;
        }
        let image_changed =
            previous.map(|index| &self.file_list.files()[index].source) != self.current_source();
        self.pending_bookmark = None;
        self.last_navigation_direction = navigation.direction();
        self.load_current();
        image_changed
    }

    fn load_current(&mut self) {
        self.keep_current_edit();
        let Some(index) = self.file_list.current_index() else {
            self.set_current_image(None);
            return;
        };

        if self.file_list.is_pending_at(index)
            && let Some(container_path) = self.file_list.pending_container_path_at(index)
        {
            self.set_current_image(None);

            self.pending_navigation_intent =
                Some((container_path.clone(), self.last_navigation_direction));
            self.sync_background_expansion(Some(container_path));

            self.send_navigation_changed();
            return;
        }

        self.pending_navigation_intent = None;

        let restored = self
            .file_list
            .current()
            .and_then(|file| self.kept_edits.take(&file.source));
        self.kept_edits.trim_saved();
        if let Some(edit) = restored {
            self.set_current_image(Some(edit.image));
            self.current_edit = Some(CurrentEdit {
                source: Some(edit.source),
                unsaved: edit.unsaved,
            });
            self.send_navigation_changed();
            self.schedule_prefetch();
            return;
        }

        if let Some(image) = self.prefetch_coord.take(index) {
            self.set_current_image(Some(image));
            self.send_navigation_changed();
            self.schedule_prefetch();
            return;
        }

        let current = self.file_list.current().expect("current_index was Some");
        let source = current.source.clone();

        let decode_result = crate::image::decode_source(
            &source,
            &self.decoder,
            &self.archive_manager,
            &self.zip_buffers,
            true,
        );

        match decode_result {
            Ok(image) => {
                let image = self.persistent_filter.apply(&image).unwrap_or(image);
                self.set_current_image(Some(image));
            }
            Err(e) => {
                self.set_current_image(None);
                self.file_list.mark_failed(index);
                let msg = format!("{}: {}", source.display_path(), e);
                let _ = self.event_sender.send(DocumentEvent::ImageError(
                    ErrorNotice::new("画像を読み込めませんでした", DECODE_FAILED_ACTION)
                        .with_detail(msg),
                ));
            }
        }

        self.send_navigation_changed();
        self.schedule_prefetch();
    }

    fn keep_current_edit(&mut self) {
        if let Some(CurrentEdit {
            source: Some(source),
            unsaved,
        }) = self.current_edit.take()
            && let Some(image) = self.current_image.take()
        {
            self.kept_edits.keep(KeptEdit {
                source,
                image,
                unsaved,
            });
        }
    }

    fn send_navigation_changed(&self) {
        if let Some(index) = self.file_list.current_index() {
            let _ = self
                .event_sender
                .send(DocumentEvent::NavigationChanged { index });
        }
    }

    fn canonicalize(path: &Path) -> Result<PathBuf> {
        match std::fs::canonicalize(path) {
            Ok(canonical) => Ok(crate::util::strip_extended_length_prefix(&canonical)),
            Err(e) => {
                if path.exists() {
                    Ok(path.to_path_buf())
                } else {
                    Err(e).with_context(|| format!("パス解決失敗: {}", path.display()))
                }
            }
        }
    }

    fn read_file_data(&self, info: &crate::file_info::FileInfo) -> Result<Vec<u8>> {
        info.source
            .read_bytes(&self.archive_manager, &self.zip_buffers)
    }

    #[cfg(test)]
    pub fn read_file_data_current(&self) -> Result<Vec<u8>> {
        let current = self
            .file_list
            .current()
            .ok_or_else(|| anyhow::anyhow!("ファイルが選択されていない"))?;
        self.read_file_data(current)
    }

    pub fn copy_marked_source(&self, source: &FileSource, directory: &Path) -> Result<()> {
        use std::io::Write as _;
        crate::shell::file_operations::save_unique(directory, &source.default_save_name(), |file| {
            match source {
                FileSource::File(path)
                | FileSource::ArchiveEntry {
                    on_demand: false,
                    temp_path: Some(path),
                    ..
                } => crate::shell::file_operations::copy_contents(path, file),
                _ => {
                    Ok(file
                        .write_all(&source.read_bytes(&self.archive_manager, &self.zip_buffers)?)?)
                }
            }
        })
    }

    pub fn copy_source_to(&self, source: &FileSource, destination: &Path) -> Result<()> {
        match source {
            FileSource::File(path)
            | FileSource::ArchiveEntry {
                on_demand: false,
                temp_path: Some(path),
                ..
            } => crate::shell::file_operations::copy_atomic(path, destination),
            _ => crate::shell::file_operations::write_atomic(
                destination,
                &source.read_bytes(&self.archive_manager, &self.zip_buffers)?,
            ),
        }
    }

    pub fn current_image(&self) -> Option<&DecodedImage> {
        self.current_image.as_ref()
    }

    pub fn current_path(&self) -> Option<&Path> {
        self.file_list.current().and_then(|f| f.source.file_path())
    }

    pub fn file_list(&self) -> &FileList {
        &self.file_list
    }

    #[cfg(test)]
    pub(crate) fn append_test_file(&mut self, info: crate::file_info::FileInfo) {
        self.file_list.push(info);
    }

    pub fn is_container(&self, path: &Path) -> bool {
        self.archive_manager.is_archive(path)
            || Self::is_pdf(path)
            || crate::bookmark::is_bookmark_file(path)
    }

    pub fn is_archive_path(&self, path: &Path) -> bool {
        self.archive_manager.is_archive(path)
    }

    pub fn current_source(&self) -> Option<&FileSource> {
        self.file_list.current().map(|f| &f.source)
    }

    pub fn mark_current(&mut self) {
        if let Some(index) = self.file_list.current_index() {
            self.file_list.mark_at(index);
        }
    }

    pub fn unmark_current(&mut self) {
        if let Some(index) = self.file_list.current_index() {
            self.file_list.unmark_at(index);
        }
    }

    pub fn invert_all_marks(&mut self) {
        self.file_list.invert_all_marks();
    }

    pub fn invert_marks_to_here(&mut self) {
        self.file_list.invert_marks_to_here();
    }

    pub fn shuffle_all(&mut self) {
        self.file_list.shuffle_all();
        self.after_list_change();
    }

    pub fn shuffle_groups(&mut self) {
        self.file_list.shuffle_groups();
        self.after_list_change();
    }

    pub fn remove_current_from_list(&mut self) {
        if let Some(index) = self.file_list.current_index() {
            self.file_list.remove_at(index);
            self.after_list_removal();
        }
    }

    pub fn remove_indices_from_list(&mut self, indices: &[usize]) {
        for &index in indices.iter().rev() {
            self.file_list.remove_at(index);
        }
        self.after_list_removal();
    }

    pub fn remove_moved_from_list(
        &mut self,
        indices: &[usize],
        destinations: impl IntoIterator<Item = PathBuf>,
    ) {
        self.keep_current_edit();
        for path in destinations {
            self.forget_saved_at(&path);
        }
        self.remove_indices_from_list(indices);
    }

    pub fn remove_marked_from_list(&mut self) {
        if self.file_list.marked_count() == 0 {
            return;
        }
        self.file_list.remove_marked();
        self.after_list_removal();
    }

    fn after_list_removal(&mut self) {
        let files = self.file_list.files();
        let listed = |source: &FileSource| files.iter().any(|file| file.source == *source);
        self.kept_edits.retain_sources(listed);
        self.current_edit = self
            .current_edit
            .take()
            .filter(|edit| edit.source.as_ref().is_some_and(listed));
        self.after_list_change();
    }

    pub fn after_list_change(&mut self) {
        self.pending_bookmark = None;
        self.invalidate_cache();
        self.sync_background_expansion(None);
        let _ = self.event_sender.send(DocumentEvent::FileListChanged);
        if self.file_list.len() > 0 {
            self.load_current();
        } else {
            self.set_current_image(None);
            self.current_edit = None;
        }
    }

    pub fn reload(&mut self) {
        self.current_edit = None;
        let _ = self.event_sender.send(DocumentEvent::UnsavedEditsChanged);
        self.invalidate_cache();
        self.load_current();
    }

    pub fn close_all(&mut self) {
        self.reset_document_state();
    }

    pub fn load_bookmark_data(&mut self, data: crate::bookmark::BookmarkData) -> Result<()> {
        let selection = BookmarkSelection::from_data(&data);
        let mut container_paths = Vec::new();
        let mut has_containers = false;
        let mut files = Vec::new();

        for source in &data.entries {
            match source {
                FileSource::File(path) => {
                    let Ok(info) = crate::file_info::FileInfo::from_path(path) else {
                        continue;
                    };
                    files.push(info);
                }
                FileSource::PdfPage { pdf_path: path, .. }
                | FileSource::ArchiveEntry { archive: path, .. }
                | FileSource::PendingContainer {
                    container_path: path,
                } => {
                    has_containers = true;
                    if !container_paths.contains(path) && path.exists() {
                        container_paths.push(path.clone());
                    }
                }
            }
        }

        if has_containers && container_paths.is_empty() && files.is_empty() {
            anyhow::bail!("ブックマーク内のコンテナが見つからない");
        }

        let mut prepared = PreparedOpen::new(has_containers);
        prepared.files = files;
        if has_containers {
            let preferred = selection.preferred_containers();
            let skip_sync = selection.has_existing_file_target();
            self.prepare_containers(&container_paths, &preferred, skip_sync, &mut prepared);
        }

        self.commit_open(
            prepared,
            "画像ファイルが存在しない",
            "読み込みに失敗",
            |file_list| {
                selection.select_in(file_list);
            },
        )?;
        if self.pending_navigation_intent.is_some() {
            self.pending_bookmark = Some(selection);
        }
        Ok(())
    }

    pub fn current_metadata(&self) -> Result<crate::image::ImageMetadata> {
        let current = self
            .file_list
            .current()
            .ok_or_else(|| anyhow::anyhow!("ファイルが選択されていない"))?;

        if matches!(current.source, FileSource::PdfPage { .. }) {
            return if self.current_image.is_some() {
                Ok(crate::image::ImageMetadata {
                    format: "PDF".to_string(),
                    comments: Vec::new(),
                    exif: Vec::new(),
                })
            } else {
                anyhow::bail!("PDFページが未レンダリング")
            };
        }

        let data = self.read_file_data(current)?;
        self.decoder
            .metadata(&data, &current.source.filename_hint())
    }

    #[cfg(test)]
    pub fn is_cached(&self, index: usize) -> bool {
        self.prefetch_coord.contains(index)
            || (self.file_list.current_index() == Some(index) && self.current_image.is_some())
    }

    pub fn is_edited(&self) -> bool {
        self.current_edit.is_some()
    }

    pub fn has_unsaved_edit(&self) -> bool {
        self.current_edit.as_ref().is_some_and(|edit| edit.unsaved)
    }

    pub fn has_any_unsaved_edit(&self) -> bool {
        self.has_unsaved_edit() || self.kept_edits.unsaved().next().is_some()
    }

    fn unsaved_sources(&self) -> impl Iterator<Item = &FileSource> {
        self.current_edit
            .iter()
            .filter(|edit| edit.unsaved)
            .filter_map(|edit| edit.source.as_ref())
            .chain(self.kept_edits.unsaved().map(|edit| &edit.source))
    }

    pub fn is_unsaved(&self, source: &FileSource) -> bool {
        self.unsaved_sources().any(|unsaved| unsaved == source)
    }

    pub fn unsaved_edit_names(
        &self,
        affected: impl Fn(usize, &crate::file_info::FileInfo) -> bool,
    ) -> Vec<String> {
        self.unsaved_sources()
            .filter_map(|source| {
                self.file_list
                    .files()
                    .iter()
                    .enumerate()
                    .find(|(index, file)| file.source == *source && affected(*index, file))
                    .map(|(_, file)| file.file_name.clone())
            })
            .collect()
    }

    pub fn mark_current_edit_saved(&mut self) {
        if let Some(edit) = &mut self.current_edit {
            edit.unsaved = false;
            let _ = self.event_sender.send(DocumentEvent::UnsavedEditsChanged);
        }
    }

    pub fn set_edit_memory_limit(&mut self, limit: usize) {
        self.kept_edits.set_limit(limit);
    }

    pub fn navigation_requires_discard(&self, navigation: Navigation) -> bool {
        if !self.has_unsaved_edit() {
            return false;
        }
        let Some(target) = self.file_list.navigation_target(navigation) else {
            return false;
        };
        let destination = &self.file_list.files()[target].source;
        self.current_source() != Some(destination)
            && self.current_image.as_ref().is_some_and(|image| {
                !self
                    .kept_edits
                    .has_room_for(image.memory_size(), destination)
            })
    }

    /// `navigate`の後も同じ画像を表示している時は、その編集を捨てずに残す。 (pyfltr: allow-comment)
    pub fn navigate_discarding_edit(&mut self, navigation: Navigation) -> bool {
        let left = self.current_source().cloned();
        let moved = self.navigate(navigation);
        if self.current_source() != left.as_ref()
            && let Some(left) = left
        {
            self.kept_edits.take(&left);
            let _ = self.event_sender.send(DocumentEvent::UnsavedEditsChanged);
        }
        moved
    }

    pub fn persistent_filter(&self) -> &PersistentFilter {
        &self.persistent_filter
    }

    pub fn add_persistent_filter(&mut self, operation: FilterOperation) {
        self.persistent_filter.add_operation(operation);
        self.on_persistent_filter_changed();
    }

    pub fn remove_persistent_filter(&mut self, kind: FilterKind) -> bool {
        if !self.persistent_filter.remove_operation_type(kind) {
            return false;
        }
        self.on_persistent_filter_changed();
        true
    }

    pub fn toggle_persistent_filter(&mut self) {
        self.persistent_filter.toggle_enabled();
        self.on_persistent_filter_changed();
    }

    fn on_persistent_filter_changed(&mut self) {
        self.invalidate_cache();
        self.load_current();
    }

    pub fn apply_edit(&mut self, new_image: DecodedImage) {
        self.set_current_image(Some(new_image));
        self.current_edit = Some(CurrentEdit {
            source: self.current_source().cloned(),
            unsaved: true,
        });
        let _ = self.event_sender.send(DocumentEvent::UnsavedEditsChanged);
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        self.expansion.cancel_and_advance();
        self.cleanup_archive_temp();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{create_1x1_white_png, setup_test_dir};
    use std::io::Write;

    use crate::test_helpers::test_document;

    #[test]
    fn bookmark_reopens_the_selected_occurrence_of_a_repeated_path() {
        let dir = setup_test_dir("bookmark_duplicate", 3);
        let [a, b, c] = [0, 1, 2]
            .map(|i| Document::canonicalize(&dir.join(format!("image_{i:03}.png"))).unwrap());
        let bookmark = dir.join("duplicate.gvbm");
        crate::bookmark::save_bookmark(&bookmark, &[FileSource::File(b.clone())], Some(0)).unwrap();
        let (mut doc, _rx) = test_document();
        doc.open_multiple(&[a.clone(), b.clone(), c.clone(), bookmark.clone()])
            .unwrap();
        doc.navigate(Navigation::To(2));
        let saved = doc.bookmark_snapshot();
        assert_eq!(saved.entries[1], saved.entries[2]);
        crate::bookmark::save_bookmark(&bookmark, &saved.entries, saved.index).unwrap();
        for remove_first in [false, true] {
            if remove_first {
                std::fs::remove_file(&a).unwrap();
            }
            doc.open(&bookmark).unwrap();
            assert_eq!(doc.current_source().unwrap().file_path(), Some(b.as_path()));
            doc.navigate(Navigation::Relative(1));
            assert_eq!(doc.current_source().unwrap().file_path(), Some(c.as_path()));
        }
    }

    #[test]
    fn legacy_bookmark_with_an_archive_starts_at_its_first_image() {
        let dir = setup_test_dir("bookmark_archive", 0);
        let archive = dir.join("pages.zip");
        let png = create_1x1_white_png();
        crate::test_helpers::create_test_zip(&archive, &[("a.png", &png), ("b.png", &png)]);
        let (mut doc, _rx) = test_document();
        doc.load_bookmark_data(crate::bookmark::BookmarkData {
            entries: vec![FileSource::PendingContainer {
                container_path: archive,
            }],
            index: 0,
        })
        .unwrap();
        assert!(
            matches!(doc.current_source(), Some(FileSource::ArchiveEntry { entry, .. }) if entry == "a.png")
        );
    }

    #[test]
    fn bookmark_reopens_saved_image_or_next_survivor() {
        for mixed in [false, true] {
            for (removed, expected) in [(&[0][..], 1), (&[0, 1], 2), (&[2], 1), (&[1, 2, 3], 0)] {
                let dir = setup_test_dir("bookmark_removed", 4);
                let paths = [0, 1, 2, 3].map(|i| dir.join(format!("image_{i:03}.png")));
                let mut entries = paths.clone().map(FileSource::File).to_vec();
                if mixed {
                    let archive = dir.join("a.zip");
                    crate::test_helpers::create_test_zip(
                        &archive,
                        &[("a.png", &create_1x1_white_png())],
                    );
                    let (mut doc, _rx) = test_document();
                    doc.open_containers(&[archive]).unwrap();
                    entries.splice(0..0, doc.bookmark_snapshot().entries);
                }
                let bookmark = dir.join("saved.gvbm");
                crate::bookmark::save_bookmark(&bookmark, &entries, Some(1 + usize::from(mixed)))
                    .unwrap();
                for &index in removed {
                    std::fs::remove_file(&paths[index]).unwrap();
                }
                let (mut doc, _rx) = test_document();
                doc.open(&bookmark).unwrap();
                assert_eq!(
                    doc.current_source(),
                    Some(&FileSource::File(paths[expected].clone()))
                );
            }
        }
    }

    #[test]
    fn mixed_bookmark_restores_selected_file_and_includes_pdf_in_multiple_open() {
        let dir = setup_test_dir("mixed_bookmark", 2);
        let image = dir.join("image_000.png");
        let pdf = dir.join("pages.pdf");
        let bookmark = dir.join("mixed.gvbm");
        std::fs::write(
            &pdf,
            crate::test_helpers::pdf_with_page_sizes(&["3 1.5", "1.5 3"]),
        )
        .unwrap();
        let (mut doc, _events) = test_document();
        doc.open_multiple(&[image, pdf]).unwrap();
        let index = doc
            .file_list
            .files()
            .iter()
            .position(|f| f.source.file_path().is_some())
            .unwrap();
        doc.navigate(Navigation::To(index));
        let saved = doc.bookmark_snapshot();
        crate::bookmark::save_bookmark(&bookmark, &saved.entries, saved.index).unwrap();

        doc.open(&bookmark).unwrap();
        assert_eq!(doc.current_source(), Some(&saved.entries[index]));
        assert_eq!(doc.current_image().unwrap().width, 1);
        doc.wait_background_expansion_for_test();
        assert_eq!(doc.file_list.len(), 3);

        doc.open_multiple(&[bookmark, dir.join("image_001.png")])
            .unwrap();
        assert_eq!(doc.current_source(), Some(&saved.entries[index]));
        doc.wait_background_expansion_for_test();
        assert_eq!(doc.file_list.len(), 4);
        for source in &saved.entries {
            assert!(doc.file_list.files().iter().any(|f| f.source == *source));
        }
    }

    #[test]
    fn empty_pending_zip_releases_buffer() {
        let dir = setup_test_dir("empty_pending_zip", 0);
        let paths = ["pictures.zip", "text.zip"].map(|name| dir.join(name));
        crate::test_helpers::create_test_zip(&paths[0], &[("a.png", &create_1x1_white_png())]);
        crate::test_helpers::create_test_zip(&paths[1], &[("b.txt", b"text")]);
        let (mut doc, _events) = test_document();
        doc.open_containers(&paths).unwrap();
        doc.wait_background_expansion_for_test();
        let buffers = doc.zip_buffers.read().expect("zip_buffers lock poisoned");
        assert!(buffers.contains_key(&paths[0]));
        assert!(!buffers.contains_key(&paths[1]));
    }

    #[test]
    fn bookmark_snapshot_keeps_pending_unexpanded_and_preserves_displayed_edit() {
        use crate::test_helpers::{create_test_zip, png_bytes, solid_image};

        let dir = setup_test_dir("bookmark_pending", 0);
        let paths = ["a.zip", "b.zip"].map(|name| dir.join(name));
        let white = create_1x1_white_png();
        let black = [0, 0, 0, 255];
        create_test_zip(&paths[0], &[("a.png", &white)]);
        create_test_zip(
            &paths[1],
            &[("1.png", &white), ("2.png", &png_bytes(black))],
        );
        let (mut doc, _events) = test_document();
        let (_release_tx, release_rx) = crossbeam_channel::unbounded::<()>();
        doc.test_expander = Some(Arc::new(move |path: &Path| {
            let _ = release_rx.recv();
            ContainerResult::Error {
                path: path.to_path_buf(),
                error: "blocked".into(),
            }
        }));

        doc.open_containers(&paths).unwrap();
        doc.apply_edit(solid_image(2, 1, black));
        let snapshot = doc.bookmark_snapshot();
        assert!(doc.file_list.has_pending());
        assert!(
            snapshot
                .entries
                .iter()
                .any(FileSource::is_pending_container)
        );
        assert_eq!(doc.current_image().unwrap().width, 2);
        assert!(doc.has_unsaved_edit());
    }

    #[test]
    fn bookmark_with_many_archives_opens_target_only_and_saves_without_expanding() {
        let dir = setup_test_dir("bookmark_many_archives", 0);
        let white = create_1x1_white_png();
        let mut archives = Vec::new();
        let mut entries = Vec::new();
        for i in 0..5 {
            let zip_path = dir.join(format!("arc_{i:02}.zip"));
            let entry_name = format!("img_{i:02}.png");
            crate::test_helpers::create_test_zip(&zip_path, &[(entry_name.as_str(), &white)]);
            entries.push(FileSource::ArchiveEntry {
                archive: zip_path.clone(),
                entry: entry_name,
                on_demand: false,
                temp_path: None,
                entry_index: None,
            });
            archives.push(zip_path);
        }
        let bm_path = dir.join("many.gvbm");
        crate::bookmark::save_bookmark(&bm_path, &entries, Some(3)).unwrap();

        let (mut doc, _events) = test_document();
        let (_release_tx, release_rx) = crossbeam_channel::unbounded::<()>();
        doc.test_expander = Some(Arc::new(move |path: &Path| {
            let _ = release_rx.recv();
            ContainerResult::Error {
                path: path.to_path_buf(),
                error: "blocked".into(),
            }
        }));
        doc.open(&bm_path).unwrap();
        assert!(
            matches!(doc.current_source(), Some(FileSource::ArchiveEntry { entry, .. }) if entry == "img_03.png")
        );
        assert!(doc.file_list.has_pending());

        let snapshot = doc.bookmark_snapshot();
        let resaved = dir.join("resaved.gvbm");
        crate::bookmark::save_bookmark(&resaved, &snapshot.entries, snapshot.index).unwrap();
        assert!(doc.file_list.has_pending());

        let (mut doc2, _events2) = test_document();
        doc2.open(&resaved).unwrap();
        assert!(
            matches!(doc2.current_source(), Some(FileSource::ArchiveEntry { entry, .. }) if entry == "img_03.png")
        );
        doc2.wait_background_expansion_for_test();
        assert_eq!(doc2.file_list.len(), 5);
    }

    #[test]
    fn open_failure_preserves_existing_state_across_all_entrances() {
        let dir = setup_test_dir("open_failure_preserve", 2);
        let good = dir.join("image_001.png");
        let empty_dir = dir.join("empty");
        std::fs::create_dir(&empty_dir).unwrap();
        let broken1 = dir.join("broken1.zip");
        let broken2 = dir.join("broken2.zip");
        std::fs::write(&broken1, b"not a zip").unwrap();
        std::fs::write(&broken2, b"also not a zip").unwrap();
        let broken_bm = dir.join("broken.gvbm");
        crate::bookmark::save_bookmark(
            &broken_bm,
            &[
                FileSource::PendingContainer {
                    container_path: broken1.clone(),
                },
                FileSource::PendingContainer {
                    container_path: broken2.clone(),
                },
            ],
            Some(0),
        )
        .unwrap();

        let (mut doc, _events) = test_document();
        doc.open(&good).unwrap();
        doc.apply_edit(crate::image::DecodedImage {
            data: vec![1, 2, 3, 255],
            width: 1,
            height: 1,
        });
        let expected_len = doc.file_list.len();
        let expected_path = doc.current_path().map(Path::to_path_buf);

        assert!(doc.open(&broken1).is_err());
        assert!(
            doc.open_containers(&[broken1.clone(), broken2.clone()])
                .is_err()
        );
        assert!(doc.open_folder(&empty_dir).is_err());
        assert!(doc.open_folder(&dir.join("nonexistent")).is_err());
        assert!(doc.open(&broken_bm).is_err());
        assert!(doc.open_multiple(&[broken1, broken2]).is_err());

        assert_eq!(doc.file_list.len(), expected_len);
        assert_eq!(doc.current_path().map(Path::to_path_buf), expected_path);
        assert_eq!(doc.current_image().unwrap().data, vec![1, 2, 3, 255]);
        assert!(doc.has_unsaved_edit());
    }

    #[test]
    fn open_containers_skips_broken_first_and_opens_next() {
        let dir = setup_test_dir("open_skip_broken", 0);
        let broken = dir.join("a_broken.zip");
        std::fs::write(&broken, b"broken").unwrap();
        let good = dir.join("b_good.zip");
        crate::test_helpers::create_test_zip(&good, &[("ok.png", &create_1x1_white_png())]);

        let (mut doc, events) = test_document();
        doc.open_containers(&[broken, good]).unwrap();
        assert_eq!(doc.file_list.len(), 1);
        assert!(doc.current_image().is_some());
        assert!(
            events
                .try_iter()
                .any(|e| matches!(e, DocumentEvent::Error(_)))
        );
    }

    #[test]
    fn open_multiple_with_single_bookmark_restores_saved_position() {
        let dir = setup_test_dir("open_multiple_bookmark", 3);
        let paths = [0, 1, 2]
            .map(|i| Document::canonicalize(&dir.join(format!("image_{i:03}.png"))).unwrap());
        let bm = dir.join("saved.gvbm");
        crate::bookmark::save_bookmark(
            &bm,
            &[
                FileSource::File(paths[0].clone()),
                FileSource::File(paths[1].clone()),
            ],
            Some(1),
        )
        .unwrap();

        let (mut doc, _events) = test_document();
        doc.open_multiple(&[bm, paths[2].clone()]).unwrap();
        assert_eq!(
            doc.current_source().and_then(FileSource::file_path),
            Some(paths[1].as_path())
        );
    }

    #[test]
    fn bookmark_pointing_to_regular_image_does_not_expand_archives_synchronously() {
        let dir = setup_test_dir("bookmark_file_target_no_sync_archive", 2);
        let img0 = Document::canonicalize(&dir.join("image_000.png")).unwrap();
        let img1 = Document::canonicalize(&dir.join("image_001.png")).unwrap();
        let arc = dir.join("z_arc.zip");
        crate::test_helpers::create_test_zip(&arc, &[("inside.png", &create_1x1_white_png())]);
        let bm = dir.join("mixed.gvbm");
        crate::bookmark::save_bookmark(
            &bm,
            &[
                FileSource::File(img0.clone()),
                FileSource::PendingContainer {
                    container_path: arc.clone(),
                },
            ],
            Some(0),
        )
        .unwrap();

        for multiple in [false, true] {
            let (mut doc, _events) = test_document();
            let (_release_tx, release_rx) = crossbeam_channel::unbounded::<()>();
            doc.test_expander = Some(Arc::new(move |path: &Path| {
                let _ = release_rx.recv();
                ContainerResult::Error {
                    path: path.to_path_buf(),
                    error: "blocked".into(),
                }
            }));
            if multiple {
                doc.open_multiple(&[bm.clone(), img1.clone()]).unwrap();
            } else {
                doc.open(&bm).unwrap();
            }
            assert_eq!(
                doc.current_source().and_then(FileSource::file_path),
                Some(img0.as_path())
            );
            assert!(doc.current_image().is_some());
            assert!(doc.file_list.has_pending());
        }

        std::fs::remove_file(&img0).unwrap();
        let (mut doc, _events) = test_document();
        doc.open(&bm).unwrap();
        assert!(matches!(
            doc.current_source(),
            Some(FileSource::ArchiveEntry { entry, .. }) if entry == "inside.png"
        ));
    }

    #[test]
    fn multiple_open_reports_unreadable_bookmarks_and_keeps_the_image() {
        let dir = setup_test_dir("broken_bookmarks", 1);
        let broken = dir.join("broken.gvbm");
        std::fs::write(&broken, [0xff]).unwrap();
        let (mut doc, events) = test_document();
        doc.open_multiple(&[broken, dir.join("missing.gvbm"), dir.join("image_000.png")])
            .unwrap();
        assert!(doc.current_image().is_some());
        assert!(events.try_iter().any(|event|matches!(event,DocumentEvent::Error(notice) if notice.detail.as_deref().is_some_and(|text| text.contains("broken.gvbm") && text.contains("UTF-8") && text.contains("missing.gvbm")))));
    }

    #[test]
    fn failed_expansion_start_releases_pending_rows() {
        let dir = setup_test_dir("expansion_failure", 0);
        let paths = ["a.zip", "b.zip"].map(|name| dir.join(name));
        for path in &paths {
            crate::test_helpers::create_test_zip(path, &[("a.png", &create_1x1_white_png())]);
        }
        let (mut doc, events) = test_document();
        FAILED_WORKER.set("bg-expansion");
        doc.open_containers(&paths).unwrap();
        doc.navigate(Navigation::To(1));
        doc.wait_background_expansion_for_test();
        assert!(doc.current_image().is_some());
        assert_eq!(doc.file_list.len(), 1);
        assert!(events.try_iter().any(|event|matches!(event,DocumentEvent::Error(notice) if notice.detail.as_deref().is_some_and(|text|text.contains("b.zip") && text.contains("thread creation failed")))));
    }

    #[test]
    fn bookmark_falls_back_to_next_pending_container_when_saved_entry_missing() {
        let dir = setup_test_dir("bookmark_missing_entry_next_pending", 0);
        let white = create_1x1_white_png();
        let arc1 = dir.join("a_first.zip");
        let arc2 = dir.join("b_second.zip");
        crate::test_helpers::create_test_zip(&arc1, &[("other.png", &white)]);
        crate::test_helpers::create_test_zip(
            &arc2,
            &[
                ("a.png", &white),
                (
                    "target2.png",
                    &crate::test_helpers::png_bytes([0, 0, 0, 255]),
                ),
            ],
        );
        let bm = dir.join("fallback.gvbm");
        crate::bookmark::save_bookmark(
            &bm,
            &[
                FileSource::ArchiveEntry {
                    archive: arc1.clone(),
                    entry: "deleted.png".to_string(),
                    on_demand: false,
                    temp_path: None,
                    entry_index: None,
                },
                FileSource::ArchiveEntry {
                    archive: arc2.clone(),
                    entry: "target2.png".to_string(),
                    on_demand: false,
                    temp_path: None,
                    entry_index: None,
                },
            ],
            Some(0),
        )
        .unwrap();

        let pdf = dir.join("two.pdf");
        std::fs::write(
            &pdf,
            crate::test_helpers::pdf_with_page_sizes(&["3 1.5", "1.5 3"]),
        )
        .unwrap();
        let extra = dir.join("extra.png");
        std::fs::write(&extra, &white).unwrap();
        for page in [false, true] {
            if page {
                let data = crate::bookmark::load_bookmark_from_path(&bm, &|_| true).unwrap();
                crate::bookmark::save_bookmark(
                    &bm,
                    &[
                        data.entries[0].clone(),
                        FileSource::PdfPage {
                            pdf_path: pdf.clone(),
                            page_index: 1,
                        },
                    ],
                    Some(0),
                )
                .unwrap();
            }
            for multiple in [false, true] {
                let (mut doc, _events) = test_document();
                if multiple {
                    doc.open_multiple(&[bm.clone(), extra.clone()]).unwrap();
                } else {
                    doc.open(&bm).unwrap();
                }
                assert!(
                    matches!(doc.current_source(),Some(FileSource::PendingContainer{container_path}) if container_path==if page {&pdf} else {&arc2})
                );
                doc.wait_background_expansion_for_test();
                let image = doc.current_image().unwrap();
                if page {
                    assert_eq!((image.width, image.height), (3, 6));
                } else {
                    assert_eq!(image.data, [0, 0, 0, 255]);
                }
            }
        }
    }

    #[test]
    fn bg_and_priority_workers_never_lose_expanded_result_before_all_done() {
        use std::time::Duration;

        let dir = setup_test_dir("expansion_all_done_order", 0);
        let paths = ["a.zip", "b.zip", "c.zip"].map(|name| dir.join(name));
        let white = create_1x1_white_png();
        for (i, path) in paths.iter().enumerate() {
            crate::test_helpers::create_test_zip(path, &[(format!("{i}.png").as_str(), &white)]);
        }

        for bg_finishes_first in [true, false] {
            let (b_started_tx, b_started_rx) = crossbeam_channel::unbounded();
            let (b_release_tx, b_release_rx) = crossbeam_channel::unbounded();
            let (c_started_tx, c_started_rx) = crossbeam_channel::unbounded();
            let (c_release_tx, c_release_rx) = crossbeam_channel::unbounded();

            let (mut doc, _events) = test_document();
            let archive_manager = Arc::clone(&doc.archive_manager);
            let b_path = paths[1].clone();
            let c_path = paths[2].clone();
            doc.test_expander = Some(Arc::new(move |path: &Path| {
                if path == b_path {
                    let _ = b_started_tx.send(());
                    let _ = b_release_rx.recv_timeout(Duration::from_secs(5));
                } else if path == c_path {
                    let _ = c_started_tx.send(());
                    let _ = c_release_rx.recv_timeout(Duration::from_secs(5));
                }
                process_single_container(path, &archive_manager, Document::is_pdf)
            }));

            doc.open_containers(&paths).unwrap();
            b_started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            doc.navigate(Navigation::To(2));
            c_started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

            if bg_finishes_first {
                b_release_tx.send(()).unwrap();
                c_release_tx.send(()).unwrap();
            } else {
                c_release_tx.send(()).unwrap();
                b_release_tx.send(()).unwrap();
            }

            doc.wait_background_expansion_for_test();
            assert_eq!(
                doc.file_list.len(),
                3,
                "bg_finishes_first={bg_finishes_first}"
            );
            assert!(!doc.file_list.has_pending());
            assert!(doc.current_image().is_some());
        }
    }

    #[test]
    fn navigating_to_in_flight_container_reuses_single_expansion_and_displays_image() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let dir = setup_test_dir("expansion_in_flight_reuse", 0);
        let paths = ["a.zip", "b.zip", "c.zip"].map(|name| dir.join(name));
        let white = create_1x1_white_png();
        for (i, path) in paths.iter().enumerate() {
            crate::test_helpers::create_test_zip(path, &[(format!("{i}.png").as_str(), &white)]);
        }

        let (started_tx, started_rx) = crossbeam_channel::unbounded();
        let (release_tx, release_rx) = crossbeam_channel::unbounded();
        let call_counts: Arc<Mutex<HashMap<PathBuf, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        let max_bg_parallel = Arc::new(AtomicUsize::new(0));
        let cur_bg_parallel = Arc::new(AtomicUsize::new(0));

        let (mut doc, _events) = test_document();
        let archive_manager = Arc::clone(&doc.archive_manager);
        let counts_clone = Arc::clone(&call_counts);
        let cur_clone = Arc::clone(&cur_bg_parallel);
        let max_clone = Arc::clone(&max_bg_parallel);
        let b_path = paths[1].clone();
        doc.test_expander = Some(Arc::new(move |path: &Path| {
            {
                let mut counts = counts_clone.lock().expect("counts lock poisoned");
                *counts.entry(path.to_path_buf()).or_insert(0) += 1;
            }
            if std::thread::current().name() == Some("bg-expansion") {
                let prev = cur_clone.fetch_add(1, Ordering::SeqCst);
                max_clone.fetch_max(prev + 1, Ordering::SeqCst);
            }
            if path == b_path {
                let _ = started_tx.send(path.to_path_buf());
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            }
            let result = process_single_container(path, &archive_manager, Document::is_pdf);
            if std::thread::current().name() == Some("bg-expansion") {
                cur_clone.fetch_sub(1, Ordering::SeqCst);
            }
            result
        }));

        doc.open_containers(&paths).unwrap();
        let gen_before = doc.expansion.generation;
        assert_eq!(
            started_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            paths[1]
        );

        doc.navigate(Navigation::To(1));
        assert_eq!(doc.expansion.generation, gen_before);
        assert!(doc.current_image().is_none());

        release_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while doc.current_image().is_none() {
            assert!(std::time::Instant::now() < deadline, "timed out");
            doc.process_expand_results();
            std::thread::sleep(Duration::from_millis(10));
        }

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while doc.file_list.has_pending() {
            assert!(std::time::Instant::now() < deadline, "timed out");
            doc.process_expand_results();
            std::thread::sleep(Duration::from_millis(10));
        }

        let counts = call_counts.lock().expect("counts lock poisoned");
        assert_eq!(counts.get(&paths[1]), Some(&1));
        assert_eq!(counts.get(&paths[2]), Some(&1));
        assert_eq!(max_bg_parallel.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn navigating_to_pending_container_expands_without_waiting_for_bg_worker() {
        use std::time::Duration;

        let dir = setup_test_dir("expansion_priority_slot", 0);
        let paths = ["a.zip", "b.zip", "c.zip"].map(|name| dir.join(name));
        let white = create_1x1_white_png();
        for (i, path) in paths.iter().enumerate() {
            crate::test_helpers::create_test_zip(path, &[(format!("{i}.png").as_str(), &white)]);
        }

        let (b_started_tx, b_started_rx) = crossbeam_channel::unbounded();
        let (b_release_tx, b_release_rx) = crossbeam_channel::unbounded();
        let call_counts: Arc<Mutex<HashMap<PathBuf, usize>>> = Arc::new(Mutex::new(HashMap::new()));

        let (mut doc, _events) = test_document();
        let archive_manager = Arc::clone(&doc.archive_manager);
        let counts_clone = Arc::clone(&call_counts);
        let b_path = paths[1].clone();
        doc.test_expander = Some(Arc::new(move |path: &Path| {
            {
                let mut counts = counts_clone.lock().expect("counts lock poisoned");
                *counts.entry(path.to_path_buf()).or_insert(0) += 1;
            }
            if path == b_path {
                let _ = b_started_tx.send(());
                let _ = b_release_rx.recv_timeout(Duration::from_secs(5));
            }
            process_single_container(path, &archive_manager, Document::is_pdf)
        }));

        doc.open_containers(&paths).unwrap();
        b_started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        FAILED_WORKER.set("priority-expansion");
        doc.navigate(Navigation::To(2));
        assert_eq!(FAILED_WORKER.get(), "");
        doc.navigate(Navigation::To(0));
        doc.navigate(Navigation::To(2));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while doc.current_image().is_none() {
            assert!(std::time::Instant::now() < deadline, "priority timed out");
            doc.process_expand_results();
            std::thread::sleep(Duration::from_millis(10));
        }

        b_release_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while doc.file_list.has_pending() {
            assert!(std::time::Instant::now() < deadline, "bg timed out");
            doc.process_expand_results();
            std::thread::sleep(Duration::from_millis(10));
        }

        let counts = call_counts.lock().expect("counts lock poisoned");
        assert_eq!(counts.get(&paths[1]), Some(&1));
        assert_eq!(counts.get(&paths[2]), Some(&1));
    }

    #[test]
    fn busy_priority_worker_expands_latest_navigation_target_next() {
        use std::time::Duration;

        let dir = setup_test_dir("expansion_priority_latest", 0);
        let paths = ["a.zip", "b.zip", "c.zip", "d.zip", "e.zip"].map(|name| dir.join(name));
        let white = create_1x1_white_png();
        for (i, path) in paths.iter().enumerate() {
            crate::test_helpers::create_test_zip(path, &[(format!("{i}.png").as_str(), &white)]);
        }

        let (b_started_tx, b_started_rx) = crossbeam_channel::unbounded();
        let (b_release_tx, b_release_rx) = crossbeam_channel::unbounded();
        let (c_started_tx, c_started_rx) = crossbeam_channel::unbounded();
        let (c_release_tx, c_release_rx) = crossbeam_channel::unbounded();
        let priority_order: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));

        let (mut doc, _events) = test_document();
        let archive_manager = Arc::clone(&doc.archive_manager);
        let order_clone = Arc::clone(&priority_order);
        let b_path = paths[1].clone();
        let c_path = paths[2].clone();
        doc.test_expander = Some(Arc::new(move |path: &Path| {
            if std::thread::current().name() == Some("priority-expansion") {
                order_clone
                    .lock()
                    .expect("order lock poisoned")
                    .push(path.to_path_buf());
            }
            if path == b_path {
                let _ = b_started_tx.send(());
                let _ = b_release_rx.recv_timeout(Duration::from_secs(5));
            } else if path == c_path {
                let _ = c_started_tx.send(());
                let _ = c_release_rx.recv_timeout(Duration::from_secs(5));
            }
            process_single_container(path, &archive_manager, Document::is_pdf)
        }));

        doc.open_containers(&paths).unwrap();
        b_started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        doc.navigate(Navigation::To(2));
        c_started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        doc.navigate(Navigation::To(3));
        doc.navigate(Navigation::To(4));
        c_release_tx.send(()).unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while doc.current_image().is_none() {
            assert!(std::time::Instant::now() < deadline, "latest timed out");
            doc.process_expand_results();
            std::thread::sleep(Duration::from_millis(10));
        }

        b_release_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while doc.file_list.has_pending() {
            assert!(std::time::Instant::now() < deadline, "all timed out");
            doc.process_expand_results();
            std::thread::sleep(Duration::from_millis(10));
        }

        let order = priority_order.lock().expect("order lock poisoned");
        assert_eq!(order.as_slice(), &[paths[2].clone(), paths[4].clone()]);
    }

    #[test]
    fn list_removal_discards_removed_container_without_restarting_others() {
        use std::time::Duration;

        let dir = setup_test_dir("expansion_removal", 0);
        let paths = ["a.zip", "b.zip", "c.zip"].map(|name| dir.join(name));
        let white = create_1x1_white_png();
        for (i, path) in paths.iter().enumerate() {
            crate::test_helpers::create_test_zip(path, &[(format!("{i}.png").as_str(), &white)]);
        }

        let (b_started_tx, b_started_rx) = crossbeam_channel::unbounded();
        let (b_release_tx, b_release_rx) = crossbeam_channel::unbounded();
        let (mut doc, _events) = test_document();
        let archive_manager = Arc::clone(&doc.archive_manager);
        let b_path = paths[1].clone();
        doc.test_expander = Some(Arc::new(move |path: &Path| {
            if path == b_path {
                let _ = b_started_tx.send(());
                let _ = b_release_rx.recv_timeout(Duration::from_secs(5));
            }
            process_single_container(path, &archive_manager, Document::is_pdf)
        }));

        doc.open_containers(&paths).unwrap();
        let gen_before = doc.expansion.generation;
        b_started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        doc.remove_indices_from_list(&[1]);
        assert_eq!(doc.expansion.generation, gen_before);
        b_release_tx.send(()).unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while doc.file_list.has_pending() || doc.expansion.active.is_some() {
            assert!(std::time::Instant::now() < deadline, "timed out");
            doc.process_expand_results();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(doc.file_list.len(), 2);
        assert!(
            doc.file_list
                .files()
                .iter()
                .all(|f| f.source.archive_path() != Some(paths[1].as_path()))
        );
    }

    #[test]
    fn new_propagates_default_sort_to_file_list() {
        let (doc, _rx) = test_document();
        assert_eq!(doc.file_list().sort_order(), SortOrder::default());

        let (sender, _rx2) = crossbeam_channel::unbounded();
        let registry = Arc::new(ExtensionRegistry::new());
        let decoder = crate::test_helpers::test_decoder();
        let archive_manager = crate::test_helpers::test_archive_manager(&registry);
        let mut doc2 = Document::new(sender, decoder, registry, archive_manager, SortOrder::Date);
        let dir = setup_test_dir("date_sort", 2);
        for (name, seconds) in [
            ("image_000.png", 1_600_000_100),
            ("image_001.png", 1_600_000_000),
        ] {
            std::fs::OpenOptions::new()
                .write(true)
                .open(dir.join(name))
                .unwrap()
                .set_modified(
                    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds),
                )
                .unwrap();
        }
        doc2.open_folder(&dir).unwrap();
        let names: Vec<_> = doc2
            .file_list()
            .files()
            .iter()
            .map(|file| file.file_name.as_str())
            .collect();
        assert_eq!(names, ["image_001.png", "image_000.png"]);
        assert_eq!(
            doc2.file_list().current().unwrap().file_name,
            "image_001.png"
        );
    }

    fn write_test_pixel(path: &Path, rgba: [u8; 4]) {
        image::RgbaImage::from_pixel(1, 1, image::Rgba(rgba))
            .save(path)
            .unwrap();
    }

    #[test]
    fn navigate_relative_forward_backward() {
        let dir = setup_test_dir("navigate", 5);
        write_test_pixel(&dir.join("image_002.png"), [20, 255, 255, 255]);
        write_test_pixel(&dir.join("image_001.png"), [10, 255, 255, 255]);
        let (mut doc, events) = test_document();
        doc.open_folder(&dir).unwrap();
        events.try_iter().for_each(drop);

        assert_eq!(doc.file_list().current_index(), Some(0));
        doc.navigate(Navigation::Relative(2));
        assert_eq!(doc.file_list().current_index(), Some(2));
        assert!(
            events
                .try_iter()
                .any(|event| matches!(event, DocumentEvent::NavigationChanged { index: 2 }))
        );
        assert_eq!(doc.current_image().unwrap().data, [20, 255, 255, 255]);
        doc.navigate(Navigation::Relative(-1));
        assert_eq!(doc.file_list().current_index(), Some(1));
        assert!(
            events
                .try_iter()
                .any(|event| matches!(event, DocumentEvent::NavigationChanged { index: 1 }))
        );
        assert_eq!(doc.current_image().unwrap().data, [10, 255, 255, 255]);
    }

    #[test]
    fn navigate_first_last() {
        let dir = setup_test_dir("first_last", 5);
        write_test_pixel(&dir.join("image_004.png"), [40, 255, 255, 255]);
        let (mut doc, _rx) = test_document();
        doc.open_folder(&dir).unwrap();

        doc.navigate(Navigation::Last);
        assert_eq!(doc.file_list().current_index(), Some(4));
        assert_eq!(doc.current_image().unwrap().data, [40, 255, 255, 255]);
        doc.navigate(Navigation::To(0));
        assert_eq!(doc.file_list().current_index(), Some(0));
        assert_eq!(doc.current_image().unwrap().data, [255, 255, 255, 255]);
    }

    #[test]
    fn navigate_to_index() {
        let dir = setup_test_dir("to_index", 5);
        write_test_pixel(&dir.join("image_003.png"), [30, 255, 255, 255]);
        let (mut doc, events) = test_document();
        doc.open_folder(&dir).unwrap();
        events.try_iter().for_each(drop);

        doc.navigate(Navigation::To(3));
        assert_eq!(doc.file_list().current_index(), Some(3));
        assert!(
            events
                .try_iter()
                .any(|event| matches!(event, DocumentEvent::NavigationChanged { index: 3 }))
        );
        assert_eq!(doc.current_image().unwrap().data, [30, 255, 255, 255]);
    }

    #[test]
    fn mark_operations() {
        let dir = setup_test_dir("marks", 3);
        let (mut doc, _rx) = test_document();
        doc.open_folder(&dir).unwrap();

        assert_eq!(doc.file_list().marked_count(), 0);

        doc.mark_current();
        assert_eq!(doc.file_list().current_index(), Some(0));
        assert_eq!(doc.file_list().marked_indices(), [0]);

        doc.invert_all_marks();
        assert_eq!(doc.file_list().marked_indices(), [1, 2]);
    }

    #[test]
    fn pdf_shows_own_content_for_each_page() {
        let dir = setup_test_dir("pdf_detection", 0);
        for name in ["first.pdf", "second.PDF"] {
            let path = dir.join(name);
            let pdf = crate::test_helpers::pdf_with_page_sizes(&["3 1.5", "1.5 3"]);
            std::fs::write(&path, pdf).unwrap();
            let (mut doc, _rx) = test_document();
            doc.open(&path).unwrap();
            for size in [(6, 3), (3, 6)] {
                let page = doc.current_image().unwrap();
                assert_eq!((page.width, page.height), size, "{name}");
                doc.navigate(Navigation::Relative(1));
            }
        }
        assert!(!Document::is_pdf(Path::new("test.png")));
        assert!(!Document::is_pdf(Path::new("test.pdf.txt")));
    }

    #[test]
    fn orientation_is_applied_consistently_for_file_archive_and_prefetch() {
        use crate::test_helpers::{
            asymmetric_rgba, encode_with_exif, exif_with_orientation, expected_oriented,
        };
        let dir = crate::test_helpers::TempDir::new("document_orientation");
        std::fs::create_dir_all(&dir).unwrap();
        let src = asymmetric_rgba(3, 2);
        let orientations = [6u16, 5];
        let files: Vec<(String, Vec<u8>)> = orientations
            .iter()
            .enumerate()
            .map(|(i, &o)| {
                (
                    format!("image_{i}.png"),
                    encode_with_exif(
                        &src,
                        image::ImageFormat::Png,
                        Some(exif_with_orientation(o)),
                    ),
                )
            })
            .collect();
        let folder = dir.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        for (name, data) in &files {
            std::fs::write(folder.join(name), data).unwrap();
        }
        let zip_path = dir.join("images.zip");
        {
            let mut writer = ::zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
            let opts = ::zip::write::SimpleFileOptions::default()
                .compression_method(::zip::CompressionMethod::Stored);
            for (name, data) in &files {
                writer.start_file(name.as_str(), opts).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        let expected: Vec<Vec<u8>> = orientations
            .iter()
            .map(|&o| expected_oriented(&src, o).into_raw())
            .collect();
        let current = |doc: &Document| {
            let img = doc.current_image().expect("image loaded");
            assert_eq!((img.width, img.height), (2, 3));
            img.data.clone()
        };

        let (mut doc, _rx) = test_document();
        let (tx, ready) = std::sync::mpsc::channel();
        doc.start_prefetch(
            Arc::new(move || {
                let _ = tx.send(());
            }),
            64 * 1024 * 1024,
            1024,
        )
        .unwrap();
        doc.open_folder(&folder).unwrap();
        assert_eq!(current(&doc), expected[0], "file");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !doc.prefetch_coord.contains(1) {
            ready
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .expect("prefetch timed out");
            doc.process_prefetch_responses();
        }
        doc.navigate(Navigation::Relative(1));
        assert_eq!(current(&doc), expected[1], "prefetched");
        doc.navigate(Navigation::Relative(-1));
        assert_eq!(current(&doc), expected[0], "back");
        doc.reload();
        assert_eq!(current(&doc), expected[0], "reload");

        let (mut zip_doc, _rx) = test_document();
        zip_doc.open(&zip_path).unwrap();
        assert_eq!(current(&zip_doc), expected[0], "archive");
        zip_doc.navigate(Navigation::Relative(1));
        assert_eq!(current(&zip_doc), expected[1], "archive next");

        drop(doc);
        drop(zip_doc);
    }
    #[test]
    fn extracted_archives_show_own_content_for_each_image() {
        use crate::test_helpers::png_bytes;

        let dir = setup_test_dir("extracted_archives", 0);
        let colors = [[200, 10, 20, 255], [10, 200, 20, 255]];
        let images = colors.map(png_bytes);
        let entries: [(&str, &[u8]); 3] = [
            ("1.png", &images[0]),
            ("memo.txt", b"memo"),
            ("2.png", &images[1]),
        ];
        type Create = fn(&Path, &[(&str, &[u8])]);
        let archives = [
            ("images.7z", crate::test_helpers::create_test_7z as Create),
            #[cfg(not(gv_no_rar))]
            ("images.rar", crate::test_helpers::create_test_rar as Create),
        ];
        for (name, create) in archives {
            let path = dir.join(name);
            create(&path, &entries);
            let (mut doc, _rx) = test_document();
            doc.open(&path).unwrap();
            assert_eq!(doc.file_list().len(), 2, "{name}");
            for color in colors {
                assert_eq!(
                    doc.current_image().map(|image| image.data.clone()),
                    Some(color.to_vec()),
                    "{name}"
                );
                doc.navigate(Navigation::Relative(1));
            }
        }
    }

    #[test]
    fn open_multiple_with_missing_path_keeps_current_list() {
        let dir = setup_test_dir("open_multiple_missing", 2);
        let image = dir.join("image_001.png");
        let (mut doc, _rx) = test_document();
        doc.open(&image).unwrap();
        doc.apply_edit(crate::image::DecodedImage {
            data: vec![0, 0, 0, 255],
            width: 1,
            height: 1,
        });
        let len = doc.file_list().len();
        let current = doc.current_path().map(Path::to_path_buf);
        assert_eq!(len, 2);

        let result = doc.open_multiple(&[dir.join("image_000.png"), dir.join("missing.png")]);

        assert!(result.is_err());
        assert_eq!(doc.file_list().len(), len);
        assert_eq!(doc.current_path().map(Path::to_path_buf), current);
        assert!(doc.current_image().is_some());
        assert!(doc.has_unsaved_edit());
    }
    #[test]
    fn unsaved_state_changes_are_notified() {
        let dir = setup_test_dir("unsaved_notified", 2);
        let (mut doc, events) = test_document();
        doc.open_folder(&dir).unwrap();
        let edit = |doc: &mut Document| {
            doc.apply_edit(crate::image::DecodedImage {
                data: vec![0, 0, 0, 255],
                width: 1,
                height: 1,
            });
        };
        let notified = || {
            events
                .try_iter()
                .filter(|event| matches!(event, DocumentEvent::UnsavedEditsChanged))
                .count()
                > 0
        };
        assert!(!notified());
        edit(&mut doc);
        assert!(notified());
        doc.mark_current_edit_saved();
        assert!(notified());
        edit(&mut doc);
        assert!(notified());
        doc.reload();
        assert!(notified());
        edit(&mut doc);
        assert!(notified());
        doc.navigate_discarding_edit(Navigation::To(1));
        assert!(notified());
        assert!(!doc.has_any_unsaved_edit());
    }

    #[test]
    fn new_list_entrances_cancel_old_expansion_and_edit() {
        let dir = setup_test_dir("reset_entrances", 2);
        let image = dir.join("image_000.png");
        let archive = dir.join("images.zip");
        let mut writer = ::zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        writer
            .start_file("inside.png", ::zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&create_1x1_white_png()).unwrap();
        writer.finish().unwrap();
        for entrance in 0..7 {
            let (mut doc, _rx) = test_document();
            doc.open_single(&image).unwrap();
            doc.apply_edit(crate::image::DecodedImage {
                data: vec![0, 0, 0, 255],
                width: 1,
                height: 1,
            });
            let old = dir.join("old.zip");
            let other_old = dir.join("other_old.zip");
            let (sender, receiver) = crossbeam_channel::unbounded();
            let queue = Arc::new(SharedExpansionQueue::new(
                vec![old.clone(), other_old.clone()],
                None,
            ));
            doc.expansion.active = Some(ActiveExpansion {
                rx: receiver,
                tx: sender.clone(),
                queue: Arc::clone(&queue),
                expand_fn: doc.make_expand_fn(),
                ui_notify: None,
            });
            doc.container_states
                .insert(old.clone(), ContainerState::InFlight);
            doc.container_states
                .insert(other_old.clone(), ContainerState::InFlight);
            doc.pending_navigation_intent = Some((old.clone(), NavigationDirection::Forward));
            let generation = doc.expansion.generation;
            assert_eq!(doc.expand_progress(), Some((0, 2)));
            match entrance {
                0 => doc.open(&image).unwrap(),
                1 => doc.open_single(&image).unwrap(),
                2 => doc.close_all(),
                3 => doc
                    .load_bookmark_data(crate::bookmark::BookmarkData {
                        entries: vec![FileSource::File(image.clone())],
                        index: 0,
                    })
                    .unwrap(),
                4 => doc
                    .open_multiple(&[image.clone(), dir.join("image_001.png")])
                    .unwrap(),
                5 => doc.open_containers(std::slice::from_ref(&archive)).unwrap(),
                _ => doc.open_folder(&dir).unwrap(),
            }
            assert!(queue.state.lock().expect("queue lock poisoned").closed);
            assert!(doc.expansion.generation > generation);
            assert!(!doc.container_states.contains_key(&old));
            assert!(!doc.container_states.contains_key(&other_old));
            if entrance <= 3 {
                assert!(doc.expand_progress().is_none());
                assert!(doc.expansion.active.is_none());
            }
            assert!(doc.pending_navigation_intent.is_none());
            assert!(!doc.has_unsaved_edit());
            assert!(
                sender
                    .send(ContainerExpandEvent::AllDone { generation })
                    .is_err()
            );
        }
    }

    #[test]
    fn successful_move_removes_only_target_rows_and_marks() {
        let dir = setup_test_dir("moved_rows", 3);
        let (mut doc, _rx) = test_document();
        doc.open_folder(&dir).unwrap();
        doc.file_list.mark_at(0);
        doc.file_list.mark_at(2);
        std::fs::rename(dir.join("image_000.png"), dir.join("moved.png")).unwrap();
        doc.remove_indices_from_list(&[0]);
        assert_eq!(doc.file_list().len(), 2);
        assert_eq!(doc.file_list().marked_indices(), [1]);
        assert_eq!(doc.file_list().files()[0].file_name, "image_001.png");
        assert_eq!(doc.file_list().files()[1].file_name, "image_002.png");
        doc.navigate(Navigation::To(1));
        std::fs::rename(dir.join("image_002.png"), dir.join("moved2.png")).unwrap();
        doc.remove_current_from_list();
        assert_eq!(doc.file_list().len(), 1);
        assert!(doc.file_list().marked_indices().is_empty());
        assert_eq!(doc.file_list().files()[0].file_name, "image_001.png");
    }

    #[test]
    fn container_metadata_uses_original_timestamps() {
        let dir = setup_test_dir("metadata", 1);
        let path = dir.join("original.pdf");
        std::fs::write(&path, crate::test_helpers::minimal_pdf()).unwrap();
        let expected =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(expected)
            .unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            expected,
            "fixture"
        );
        let (mut doc, _rx) = test_document();
        doc.open(&path).unwrap();
        assert_eq!(doc.file_list().current().unwrap().modified, expected);
        let image = dir.join("image_000.png");
        let extracted = Document::build_container_entries(&ContainerResult::TempExtracted {
            path: path.clone(),
            temp_dir: types::ExtractedDirectory(dir.join("extracted")),
            entries: vec![(image, "inside.png".into(), expected)],
        });
        assert_eq!(extracted[0].modified, expected);
    }

    #[test]
    fn zip_header_timestamp_reaches_list_metadata() {
        let dir = setup_test_dir("zip_header_timestamp", 0);
        let path = dir.join("timestamp.zip");
        let time = ::zip::DateTime::from_date_and_time(2020, 9, 13, 12, 26, 40).unwrap();
        let mut writer = ::zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        writer
            .start_file(
                "inside.png",
                ::zip::write::SimpleFileOptions::default().last_modified_time(time),
            )
            .unwrap();
        writer.write_all(&create_1x1_white_png()).unwrap();
        writer.finish().unwrap();
        let expected =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let registry = Arc::new(ExtensionRegistry::new());
        let manager = ArchiveManager::new(registry);
        let entries = manager
            .list_images_from_buffer(&std::fs::read(&path).unwrap(), &path)
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].modified, expected);
        let (mut doc, _rx) = test_document();
        doc.open(&path).unwrap();
        assert!(doc.current_image().is_some());
        assert_eq!(doc.file_list().len(), 1);
        assert_eq!(doc.file_list().current().unwrap().modified, expected);
    }

    #[test]
    fn changed_filter_discards_old_worker_result_before_displaying_new_generation() {
        use crate::persistent_filter::FilterOperation;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        struct GatedDecoder {
            started: Sender<usize>,
            release: Receiver<()>,
            worker_calls: AtomicUsize,
        }
        impl crate::image::ImageDecoder for GatedDecoder {
            fn can_decode(&self, _data: &[u8], _hint: &str) -> bool {
                true
            }
            fn decode(&self, _data: &[u8], _hint: &str) -> Result<DecodedImage> {
                if std::thread::current().name() == Some("prefetch-worker") {
                    let call = self.worker_calls.fetch_add(1, Ordering::Relaxed);
                    self.started.send(call)?;
                    self.release.recv_timeout(Duration::from_secs(5))?;
                }
                Ok(DecodedImage {
                    data: vec![10, 20, 30, 255],
                    width: 1,
                    height: 1,
                })
            }
            fn metadata(&self, _data: &[u8], _hint: &str) -> Result<crate::image::ImageMetadata> {
                anyhow::bail!("試験ではメタデータを取得しない")
            }
        }

        let dir = setup_test_dir("filtered_worker_generation", 2);
        let (started_tx, started_rx) = crossbeam_channel::unbounded();
        let (release_tx, release_rx) = crossbeam_channel::unbounded();
        let (notified_tx, notified_rx) = crossbeam_channel::unbounded();
        let (event_tx, event_rx) = crossbeam_channel::unbounded();
        let decoder = Arc::new(DecoderChain::new(vec![Box::new(GatedDecoder {
            started: started_tx,
            release: release_rx,
            worker_calls: AtomicUsize::new(0),
        })]));
        let registry = Arc::new(ExtensionRegistry::new());
        let manager = ArchiveManager::new(Arc::clone(&registry));
        let mut doc = Document::new(event_tx, decoder, registry, manager, SortOrder::default());
        doc.start_prefetch(
            Arc::new(move || {
                notified_tx.send(()).expect("試験の通知受信口");
            }),
            1024,
            4,
        )
        .unwrap();
        doc.persistent_filter.toggle_enabled();
        doc.persistent_filter
            .add_operation(FilterOperation::InvertColors);
        doc.open_folder(&dir).unwrap();
        assert_eq!(doc.current_image().unwrap().data, vec![245, 235, 225, 255]);
        assert_eq!(started_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 0);
        let old_generation = doc.prefetch_coord.generation().unwrap();

        doc.toggle_persistent_filter();
        assert!(doc.prefetch_coord.generation().unwrap() > old_generation);
        assert_eq!(doc.current_image().unwrap().data, vec![10, 20, 30, 255]);

        assert!(doc.file_list.navigate(Navigation::To(1)));
        doc.current_image = None;
        for _ in event_rx.try_iter() {}
        release_tx.send(()).unwrap();
        notified_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(started_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        doc.process_prefetch_responses();
        assert!(
            doc.current_image().is_none(),
            "旧フィルタの画像を表示しない"
        );
        assert!(
            !event_rx
                .try_iter()
                .any(|event| matches!(event, DocumentEvent::ImageReady))
        );

        assert!(doc.file_list.navigate(Navigation::To(0)));
        write_test_pixel(&dir.join("image_001.png"), [50, 40, 30, 255]);
        doc.file_saved(&dir.join("image_001.png"));
        assert!(doc.file_list.navigate(Navigation::To(1)));
        release_tx.send(()).unwrap();
        notified_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(started_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
        doc.process_prefetch_responses();
        assert!(doc.current_image().is_none(), "上書き前の画像を表示しない");
        release_tx.send(()).unwrap();
        notified_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        doc.process_prefetch_responses();
        assert_eq!(doc.file_list().current_index(), Some(1));
        assert_eq!(doc.current_image().unwrap().data, vec![10, 20, 30, 255]);
        assert!(
            event_rx
                .try_iter()
                .any(|event| matches!(event, DocumentEvent::ImageReady))
        );
    }
}
