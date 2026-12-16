//! Virtual read-only / cached filesystem layer (`ArchiveFs`) for browsing inside archive files.
//!
//! Wraps any inner [`Fs`] (such as `RoutingFs`) and intercepts `archive://...` paths:
//! - Lists directories from an LRU-cached [`ArchiveTree`] built once per `(archive, mtime, size)`
//!   using [`crate::archive::list_path`] (supporting `.zip`, `.7z`, `.rar`, `.tar.*` and split sets).
//! - Reads and stages individual entries on demand for previews, Quick Look, opening, and
//!   extracting selections without unpacking the entire archive when the format allows seeking
//!   (`.zip`, `.7z`, `.tar`, `.tar.gz`).
//! - Never runs on the UI thread (`debug_assert_not_ui_thread`).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::SystemTime;

use parking_lot::Mutex;

use crate::archive::{
    ArchiveError, ArchiveKind, ExtractOptions, archive_kind, extract, list_path, safe_relative_path,
};
use crate::archive_path::ArchivePath;
use crate::entry::{Entry, EntryKind};
use crate::fs::{ChangeCallback, DirIter, Fs, ReadSeek, WatchCallback, debug_assert_not_ui_thread};

/// Max entries indexed per archive for virtual browsing.
const MAX_BROWSE_ITEMS: usize = 250_000;
/// Number of parsed archive trees kept hot in RAM.
const MAX_CACHED_TREES: usize = 16;
/// Max bytes read into memory by [`ArchiveFs::read`] or [`ArchiveFs::open`] before staging to disk.
const IN_MEMORY_OPEN_MAX: u64 = 16 * 1024 * 1024;
/// Staging directories kept under the temp cache folder before pruning oldest.
const MAX_STAGED_ARCHIVES: usize = 12;
/// Hard per-file uncompressed limit (2 GiB) when staging or extracting entries directly to disk.
const MAX_EXTRACT_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

static STAGE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

type LegacyDecoder = Arc<dyn Fn(&[u8]) -> String + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    archive: PathBuf,
    modified: Option<SystemTime>,
    size: u64,
}

#[derive(Clone, Debug)]
struct ArchiveNode {
    name: String,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
}

impl ArchiveNode {
    fn to_entry(&self) -> Entry {
        let kind = if self.is_dir {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        Entry::new(self.name.as_str(), kind, self.size, self.modified, 0)
    }
}

struct ArchiveTree {
    /// Direct children per normalized folder path (`""` is the archive root).
    dirs: HashMap<String, Vec<ArchiveNode>>,
    /// Every node (file or folder) keyed by normalized inner path.
    nodes: HashMap<String, ArchiveNode>,
}

struct CachedTree {
    key: CacheKey,
    tree: Arc<ArchiveTree>,
    last_used: u64,
}

#[derive(Default)]
struct ArchiveCache {
    tick: u64,
    trees: Vec<CachedTree>,
}

/// [`Fs`] wrapper that transparently serves `archive://...` paths while forwarding all other paths
/// to `inner`.
pub struct ArchiveFs {
    inner: Arc<dyn Fs>,
    decode_legacy: LegacyDecoder,
    cache: Mutex<ArchiveCache>,
    stage_lock: Mutex<()>,
    cache_dir: PathBuf,
}

impl ArchiveFs {
    /// Wraps `inner` with virtual archive browsing, caching extracted previews under `cache_dir`.
    pub fn new(inner: Arc<dyn Fs>, decode_legacy: LegacyDecoder, cache_dir: PathBuf) -> Self {
        Self {
            inner,
            decode_legacy,
            cache: Mutex::new(ArchiveCache::default()),
            stage_lock: Mutex::new(()),
            cache_dir,
        }
    }

    /// Drops any cached listing and staged extraction for `archive` (call after mutating a `.zip`).
    pub fn invalidate(&self, archive: &Path) {
        let target_key = crate::path::key(archive);
        let mut cache = self.cache.lock();
        cache
            .trees
            .retain(|entry| crate::path::key(&entry.key.archive) != target_key);
    }

    /// Returns the legacy code-page decoder shared with [`crate::archive`].
    #[must_use]
    pub fn decode_legacy(&self) -> &LegacyDecoder {
        &self.decode_legacy
    }

    /// Loads (or retrieves from LRU cache) the directory tree for `archive`.
    fn load_tree(&self, archive: &Path) -> io::Result<Arc<ArchiveTree>> {
        debug_assert_not_ui_thread("ArchiveFs::load_tree", archive);
        let meta = fs::metadata(archive)?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("archive not found: {}", archive.display()),
            ));
        }
        let key = CacheKey {
            archive: archive.to_path_buf(),
            modified: meta.modified().ok(),
            size: meta.len(),
        };
        {
            let mut cache = self.cache.lock();
            cache.tick = cache.tick.wrapping_add(1);
            let tick = cache.tick;
            if let Some(hit) = cache.trees.iter_mut().find(|c| c.key == key) {
                hit.last_used = tick;
                return Ok(Arc::clone(&hit.tree));
            }
        }
        let kind = archive
            .file_name()
            .and_then(|n| archive_kind(&n.to_string_lossy()))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unsupported archive: {}", archive.display()),
                )
            })?;
        let host_mtime = key.modified;
        let tree = Arc::new(build_tree(kind, archive, host_mtime, &*self.decode_legacy)?);
        let mut cache = self.cache.lock();
        cache.tick = cache.tick.wrapping_add(1);
        let tick = cache.tick;
        // Replace any older version of the same archive path before enforcing LRU cap.
        let target_key = crate::path::key(archive);
        cache
            .trees
            .retain(|c| crate::path::key(&c.key.archive) != target_key);
        if cache.trees.len() >= MAX_CACHED_TREES
            && let Some((oldest_idx, _)) = cache
                .trees
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| c.last_used)
        {
            cache.trees.remove(oldest_idx);
        }
        cache.trees.push(CachedTree {
            key,
            tree: Arc::clone(&tree),
            last_used: tick,
        });
        drop(cache);
        Ok(tree)
    }

    /// Stages a single archive file entry to a deterministic path in `cache_dir` and returns the
    /// local file path on disk (for opening in external apps or random-access previews).
    ///
    /// Streams directly to an atomic sibling temp file (never buffers the full entry in RAM) and
    /// caps extracted output at [`MAX_EXTRACT_FILE_BYTES`].
    pub fn stage_file(&self, ap: &ArchivePath) -> io::Result<PathBuf> {
        debug_assert_not_ui_thread("ArchiveFs::stage_file", &ap.archive);
        if ap.is_root() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot stage archive root as file",
            ));
        }
        let kind = ap.kind().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "unsupported archive format")
        })?;
        let meta = fs::metadata(&ap.archive)?;
        let stage_root = self.stage_dir_for(&ap.archive, meta.modified().ok(), meta.len());
        let rel = safe_relative_path(ap.inner.as_bytes(), &*self.decode_legacy)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unsafe path in archive"))?;
        let target = stage_root.join(&rel);
        if fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_file()) {
            return Ok(target);
        }
        if kind.needs_path() {
            self.stage_whole_system_archive(kind, &ap.archive, &stage_root)?;
            if fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_file()) {
                return Ok(target);
            }
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("entry not found in archive: {}", ap.inner),
            ));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut targets = HashMap::with_capacity(1);
        targets.insert(ap.inner.clone(), target.clone());
        let cancel = AtomicBool::new(false);
        extract_files_direct(
            &ap.archive,
            kind,
            &targets,
            &*self.decode_legacy,
            &cancel,
            &mut |_| {},
            false,
        )?;
        if !fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_file()) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("entry not found in archive: {}", ap.inner),
            ));
        }
        self.prune_stage_dirs();
        Ok(target)
    }

    /// Extracts selected inner paths (`files` or `folders`) from `archive` into `dest_dir`,
    /// preserving relative structure below each selected item's parent folder (matching Explorer
    /// drag/copy-out semantics). Returns the top-level created paths.
    pub fn extract_selection(
        &self,
        archive: &Path,
        inner_paths: &[String],
        dest_dir: &Path,
        cancel: &AtomicBool,
        on_bytes: &mut dyn FnMut(u64),
    ) -> io::Result<Vec<PathBuf>> {
        let items: Vec<(String, Option<String>)> =
            inner_paths.iter().cloned().map(|p| (p, None)).collect();
        self.extract_selection_mapped(archive, &items, dest_dir, cancel, on_bytes)
    }

    /// Like [`Self::extract_selection`], but allows each top-level selected item to land under a
    /// settled replacement name (e.g. "Keep both" conflict resolution).
    pub fn extract_selection_mapped(
        &self,
        archive: &Path,
        items: &[(String, Option<String>)],
        dest_dir: &Path,
        cancel: &AtomicBool,
        on_bytes: &mut dyn FnMut(u64),
    ) -> io::Result<Vec<PathBuf>> {
        debug_assert_not_ui_thread("ArchiveFs::extract_selection_mapped", archive);
        let kind = archive
            .file_name()
            .and_then(|n| archive_kind(&n.to_string_lossy()))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unsupported archive"))?;
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let tree = self.load_tree(archive)?;
        let normalized: Vec<(String, Option<&str>)> = items
            .iter()
            .filter_map(|(p, rename)| {
                let norm = crate::archive_path::normalize_inner(p);
                (!norm.is_empty()).then_some((norm, rename.as_deref()))
            })
            .collect();
        if normalized.is_empty() {
            return Ok(Vec::new());
        }
        let (plan, top_created) = self.build_extract_plan(&tree, &normalized, dest_dir)?;

        // Create directories first so empty folders survive.
        for (_, dest, is_dir) in &plan {
            if *is_dir {
                fs::create_dir_all(dest)?;
            } else if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
        }
        let file_targets: HashMap<String, PathBuf> = plan
            .into_iter()
            .filter(|(_, _, is_dir)| !*is_dir)
            .map(|(src, dst, _)| (src, dst))
            .collect();
        if file_targets.is_empty() {
            return Ok(top_created);
        }

        if kind.needs_path() {
            let meta = fs::metadata(archive)?;
            let stage_root = self.stage_dir_for(archive, meta.modified().ok(), meta.len());
            self.stage_whole_system_archive(kind, archive, &stage_root)?;
            for (inner, dst) in &file_targets {
                if cancel.load(Ordering::Relaxed) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                if let Some(rel) = safe_relative_path(inner.as_bytes(), &*self.decode_legacy) {
                    let src = stage_root.join(rel);
                    if fs::symlink_metadata(&src).is_ok_and(|m| m.file_type().is_file()) {
                        let mut reader = BufReader::new(File::open(&src)?);
                        copy_stream_to_file(&mut reader, dst, cancel, on_bytes, true)?;
                    }
                }
            }
            return Ok(top_created);
        }

        extract_files_direct(
            archive,
            kind,
            &file_targets,
            &*self.decode_legacy,
            cancel,
            on_bytes,
            true,
        )?;
        Ok(top_created)
    }

    #[expect(
        clippy::type_complexity,
        reason = "internal helper returning planned (inner, dest, is_dir) entries and created top-level targets"
    )]
    fn build_extract_plan(
        &self,
        tree: &ArchiveTree,
        normalized: &[(String, Option<&str>)],
        dest_dir: &Path,
    ) -> io::Result<(Vec<(String, PathBuf, bool)>, Vec<PathBuf>)> {
        let mut plan: Vec<(String, PathBuf, bool)> = Vec::new();
        let mut top_created: Vec<PathBuf> = Vec::new();
        let mut seen_top: HashSet<PathBuf> = HashSet::new();
        for (sel, rename_to) in normalized {
            let parent_prefix = sel.rfind('/').map_or("", |cut| &sel[..=cut]);
            let Some(node) = tree.nodes.get(sel) else {
                continue;
            };
            let top_name = match rename_to {
                Some(custom) => {
                    crate::path::validate_file_name(custom).map_err(|e| {
                        io::Error::new(io::ErrorKind::InvalidInput, format!("invalid name: {e}"))
                    })?;
                    *custom
                }
                None => sel.strip_prefix(parent_prefix).unwrap_or(sel),
            };
            let rel_top = safe_relative_path(top_name.as_bytes(), &*self.decode_legacy)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unsafe path"))?;
            let top_dest = dest_dir.join(&rel_top);
            if seen_top.insert(top_dest.clone()) {
                top_created.push(top_dest);
            }
            if node.is_dir {
                plan.push((sel.clone(), dest_dir.join(&rel_top), true));
                let dir_prefix = format!("{sel}/");
                for (path, child) in &tree.nodes {
                    if let Some(sub) = path.strip_prefix(&dir_prefix)
                        && let Some(safe_sub) =
                            safe_relative_path(sub.as_bytes(), &*self.decode_legacy)
                    {
                        plan.push((
                            path.clone(),
                            dest_dir.join(&rel_top).join(safe_sub),
                            child.is_dir,
                        ));
                    }
                }
            } else {
                plan.push((sel.clone(), dest_dir.join(rel_top), false));
            }
        }
        Ok((plan, top_created))
    }

    fn stage_dir_for(&self, archive: &Path, modified: Option<SystemTime>, size: u64) -> PathBuf {
        let mtime_secs = modified
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        let key_str = format!("{}|{mtime_secs}|{size}", crate::path::key(archive));
        let hash = fnv1a_64(key_str.as_bytes());
        self.cache_dir.join(format!("{hash:016x}"))
    }

    fn stage_whole_system_archive(
        &self,
        kind: ArchiveKind,
        archive: &Path,
        stage_root: &Path,
    ) -> io::Result<()> {
        let _guard = self.stage_lock.lock();
        let marker = stage_root.join(".arke-staged");
        if marker.is_file() {
            return Ok(());
        }
        fs::create_dir_all(stage_root)?;
        let cancel = AtomicBool::new(false);
        let opts = ExtractOptions {
            cancel: &cancel,
            progress: &|_| {},
            decode_legacy: &*self.decode_legacy,
            local_time: &|_| None,
            password: None,
            workers: 1,
        };
        extract(archive, stage_root, kind, &opts).map_err(archive_to_io)?;
        let _ = fs::write(&marker, b"ok");
        self.prune_stage_dirs();
        Ok(())
    }

    fn prune_stage_dirs(&self) {
        let Ok(rd) = fs::read_dir(&self.cache_dir) else {
            return;
        };
        let mut dirs: Vec<(SystemTime, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                let meta = e.metadata().ok()?;
                meta.is_dir()
                    .then(|| (meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), path))
            })
            .collect();
        if dirs.len() <= MAX_STAGED_ARCHIVES {
            return;
        }
        dirs.sort_by_key(|(t, _)| *t);
        let remove_count = dirs.len().saturating_sub(MAX_STAGED_ARCHIVES);
        for (_, path) in dirs.into_iter().take(remove_count) {
            let _ = fs::remove_dir_all(path);
        }
    }
}

impl Fs for ArchiveFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        let Some(ap) = ArchivePath::from_path(path) else {
            return self.inner.read_dir(path);
        };
        let tree = self.load_tree(&ap.archive)?;
        if !ap.is_root() {
            match tree.nodes.get(&ap.inner) {
                Some(n) if n.is_dir => {}
                Some(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::NotADirectory,
                        format!("not a folder in archive: {}", ap.inner),
                    ));
                }
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("folder not found in archive: {}", ap.inner),
                    ));
                }
            }
        }
        let entries: Vec<io::Result<Entry>> = tree
            .dirs
            .get(&ap.inner)
            .map_or_default(|nodes| nodes.iter().map(|n| Ok(n.to_entry())).collect());
        Ok(Box::new(entries.into_iter()))
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        let Some(ap) = ArchivePath::from_path(path) else {
            return self.inner.stat(path);
        };
        let tree = self.load_tree(&ap.archive)?;
        if ap.is_root() {
            let mtime = fs::metadata(&ap.archive)
                .ok()
                .and_then(|m| m.modified().ok());
            return Ok(Entry::new(ap.name().as_str(), EntryKind::Dir, 0, mtime, 0));
        }
        tree.nodes
            .get(&ap.inner)
            .map(ArchiveNode::to_entry)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("not found in archive: {}", ap.inner),
                )
            })
    }

    fn listed_name(&self, path: &Path) -> Option<String> {
        if ArchivePath::from_path(path).is_some() {
            return None;
        }
        self.inner.listed_name(path)
    }

    fn folds_case(&self, folder: &Path) -> bool {
        if ArchivePath::from_path(folder).is_some() {
            return false;
        }
        self.inner.folds_case(folder)
    }

    fn watch(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        if let Some(ap) = ArchivePath::from_path(path) {
            // Watch the host archive's parent folder so external edits to the archive refresh.
            if let Some(parent) = ap.archive.parent() {
                let watched_key = crate::path::key(&ap.archive);
                return self.inner.watch(
                    parent,
                    Box::new(move |ev| match ev {
                        crate::fs::WatchEvent::Rescan => on_event(crate::fs::WatchEvent::Rescan),
                        crate::fs::WatchEvent::Changed(paths) => {
                            if paths.iter().any(|p| crate::path::key(p) == watched_key) {
                                on_event(crate::fs::WatchEvent::Rescan);
                            }
                        }
                        crate::fs::WatchEvent::Partial => {}
                    }),
                );
            }
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cannot watch archive root",
            ));
        }
        self.inner.watch(path, on_event)
    }

    fn watch_tree(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        if ArchivePath::from_path(path).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "tree watch not available in archives",
            ));
        }
        self.inner.watch_tree(path, on_event)
    }

    fn watch_changes(&self, path: &Path, on_change: ChangeCallback) -> io::Result<Box<dyn Send>> {
        if ArchivePath::from_path(path).is_some() {
            return self.watch(
                path,
                Box::new(move |ev| on_change(crate::fs::ChangeEvent::from(ev))),
            );
        }
        self.inner.watch_changes(path, on_change)
    }

    fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
        let Some(ap) = ArchivePath::from_path(path) else {
            return self.inner.read(path, max_len);
        };
        let kind = ap.kind().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "unsupported archive format")
        })?;
        if kind.needs_path() {
            let staged = self.stage_file(&ap)?;
            return self.inner.read(&staged, max_len);
        }
        let tree = self.load_tree(&ap.archive)?;
        if let Some(node) = tree.nodes.get(&ap.inner)
            && !node.is_dir
            && node.size > max_len
        {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "archive entry exceeds max_len",
            ));
        }
        read_entry_bytes(&ap.archive, kind, &ap.inner, max_len, &*self.decode_legacy)
    }

    fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
        let Some(ap) = ArchivePath::from_path(path) else {
            return self.inner.read_head(path, len);
        };
        let kind = ap.kind().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "unsupported archive format")
        })?;
        if kind.needs_path() {
            let staged = self.stage_file(&ap)?;
            return self.inner.read_head(&staged, len);
        }
        read_entry_bytes(&ap.archive, kind, &ap.inner, len, &*self.decode_legacy)
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        if ArchivePath::from_path(path).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "links are not followed inside archives",
            ));
        }
        self.inner.read_link(path)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        let Some(ap) = ArchivePath::from_path(path) else {
            return self.inner.open(path);
        };
        let kind = ap.kind().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "unsupported archive format")
        })?;
        if !kind.needs_path() {
            let tree = self.load_tree(&ap.archive)?;
            if let Some(node) = tree.nodes.get(&ap.inner)
                && !node.is_dir
                && node.size <= IN_MEMORY_OPEN_MAX
            {
                let bytes = read_entry_bytes(
                    &ap.archive,
                    kind,
                    &ap.inner,
                    IN_MEMORY_OPEN_MAX,
                    &*self.decode_legacy,
                )?;
                return Ok(Box::new(io::Cursor::new(bytes)));
            }
        }
        let staged = self.stage_file(&ap)?;
        Ok(Box::new(BufReader::new(File::open(staged)?)))
    }

    fn open_sequential(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        if ArchivePath::from_path(path).is_some() {
            return self.open(path);
        }
        self.inner.open_sequential(path)
    }
}

fn archive_to_io(err: ArchiveError) -> io::Error {
    match err {
        ArchiveError::Open { source, .. }
        | ArchiveError::Create { source, .. }
        | ArchiveError::Write { source, .. } => source,
        other => io::Error::other(other.to_string()),
    }
}

fn normalized_entry_name(raw: &[u8], decode_legacy: &dyn Fn(&[u8]) -> String) -> String {
    let text = match std::str::from_utf8(raw) {
        Ok(s) => s.to_owned(),
        Err(_) => decode_legacy(raw),
    };
    crate::archive_path::normalize_inner(&text)
}

fn zip_entry_mtime(dt: Option<zip::DateTime>) -> Option<SystemTime> {
    let dt = dt?;
    let civil = jiff::civil::DateTime::new(
        i16::try_from(dt.year()).ok()?,
        i8::try_from(dt.month()).ok()?,
        i8::try_from(dt.day()).ok()?,
        i8::try_from(dt.hour()).ok()?,
        i8::try_from(dt.minute()).ok()?,
        i8::try_from(dt.second()).ok()?,
        0,
    )
    .ok()?;
    // `jiff` is built without `tz-system`; interpret DOS header timestamps in UTC so we avoid
    // repeated `TimeZone::system()` failures and WARN log spam on every entry.
    let zoned = civil.to_zoned(jiff::tz::TimeZone::UTC).ok()?;
    let secs = zoned.timestamp().as_second();
    if secs >= 0 {
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs.cast_unsigned()))
    } else {
        None
    }
}

fn build_tree(
    kind: ArchiveKind,
    archive: &Path,
    host_mtime: Option<SystemTime>,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> io::Result<ArchiveTree> {
    let mut nodes: HashMap<String, ArchiveNode> = HashMap::new();
    let mut inserted_from_zip = false;

    // For plain `.zip` files, read the central directory directly so we keep per-entry timestamps.
    if kind == ArchiveKind::Zip
        && !archive
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().ends_with(".001"))
        && let Ok(file) = File::open(archive)
        && let Ok(mut zip) = zip::ZipArchive::new(BufReader::new(file))
    {
        for i in 0..zip.len().min(MAX_BROWSE_ITEMS) {
            if let Ok(entry) = zip.by_index_raw(i) {
                let norm = normalized_entry_name(entry.name_raw(), decode_legacy);
                if norm.is_empty() {
                    continue;
                }
                let name = norm.rsplit('/').next().unwrap_or(&norm).to_owned();
                let is_dir = entry.is_dir();
                let size = if is_dir { 0 } else { entry.size() };
                let modified = zip_entry_mtime(entry.last_modified()).or(host_mtime);
                nodes.insert(
                    norm,
                    ArchiveNode {
                        name,
                        is_dir,
                        size,
                        modified,
                    },
                );
            }
        }
        inserted_from_zip = true;
    }

    if !inserted_from_zip {
        let listing =
            list_path(kind, archive, MAX_BROWSE_ITEMS, decode_legacy).map_err(archive_to_io)?;
        for item in listing.items {
            let norm = crate::archive_path::normalize_inner(&item.path);
            if norm.is_empty() {
                continue;
            }
            let name = norm.rsplit('/').next().unwrap_or(&norm).to_owned();
            nodes.insert(
                norm,
                ArchiveNode {
                    name,
                    is_dir: item.is_dir,
                    size: if item.is_dir { 0 } else { item.size },
                    modified: host_mtime,
                },
            );
        }
    }

    // Synthesize any implied intermediate folders missing explicit directory records.
    let existing_paths: Vec<String> = nodes.keys().cloned().collect();
    for path in existing_paths {
        let mut cursor = path.as_str();
        while let Some(cut) = cursor.rfind('/') {
            let parent = &cursor[..cut];
            if !parent.is_empty() && !nodes.contains_key(parent) {
                let name = parent.rsplit('/').next().unwrap_or(parent).to_owned();
                nodes.insert(
                    parent.to_owned(),
                    ArchiveNode {
                        name,
                        is_dir: true,
                        size: 0,
                        modified: host_mtime,
                    },
                );
            }
            cursor = parent;
        }
    }

    let mut dirs: HashMap<String, Vec<ArchiveNode>> = HashMap::new();
    for (path, node) in &nodes {
        let parent = path
            .rfind('/')
            .map_or_else(String::new, |cut| path[..cut].to_owned());
        dirs.entry(parent).or_default().push(node.clone());
    }
    Ok(ArchiveTree { dirs, nodes })
}

fn read_limited(reader: &mut dyn Read, max_len: u64) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut limited = reader.take(max_len);
    limited.read_to_end(&mut out)?;
    Ok(out)
}

fn read_entry_bytes(
    archive: &Path,
    kind: ArchiveKind,
    target_inner: &str,
    max_len: u64,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> io::Result<Vec<u8>> {
    match kind {
        ArchiveKind::Zip => {
            let file = File::open(archive)?;
            let mut zip = zip::ZipArchive::new(BufReader::new(file))
                .map_err(|e| io::Error::other(e.to_string()))?;
            let mut match_index = None;
            for i in 0..zip.len() {
                if let Ok(raw) = zip.by_index_raw(i)
                    && !raw.is_dir()
                    && normalized_entry_name(raw.name_raw(), decode_legacy) == target_inner
                {
                    match_index = Some(i);
                    break;
                }
            }
            let idx = match_index.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("entry not found: {target_inner}"),
                )
            })?;
            let mut entry = zip
                .by_index(idx)
                .map_err(|e| io::Error::other(e.to_string()))?;
            read_limited(&mut entry, max_len)
        }
        ArchiveKind::Tar => {
            let file = File::open(archive)?;
            read_tar_entry(BufReader::new(file), target_inner, max_len, decode_legacy)
        }
        ArchiveKind::TarGz => {
            let file = File::open(archive)?;
            read_tar_entry(
                flate2::read::GzDecoder::new(BufReader::new(file)),
                target_inner,
                max_len,
                decode_legacy,
            )
        }
        ArchiveKind::SevenZip => read_7z_entry(archive, target_inner, max_len, decode_legacy),
        ArchiveKind::TarXz | ArchiveKind::TarBz2 | ArchiveKind::TarZst | ArchiveKind::Rar => {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "system archive must be staged first",
            ))
        }
    }
}

fn read_tar_entry(
    reader: impl Read,
    target_inner: &str,
    max_len: u64,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> io::Result<Vec<u8>> {
    let mut tar = tar::Archive::new(reader);
    for entry in tar.entries()? {
        let mut entry = entry?;
        if !matches!(
            entry.header().entry_type(),
            tar::EntryType::Regular | tar::EntryType::Continuous
        ) {
            continue;
        }
        let norm = normalized_entry_name(&entry.path_bytes(), decode_legacy);
        if norm == target_inner {
            return read_limited(&mut entry, max_len);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("entry not found: {target_inner}"),
    ))
}

fn read_7z_entry(
    archive: &Path,
    target_inner: &str,
    max_len: u64,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> io::Result<Vec<u8>> {
    use sevenz_rust2::{Archive, ArchiveReader, EntryDecision, Password};
    let mut file = BufReader::new(File::open(archive)?);
    let header = Archive::read(&mut file, &Password::empty())
        .map_err(|e| io::Error::other(e.to_string()))?;
    let mut reader = ArchiveReader::from_archive(header, &mut file, Password::empty());
    let mut found: Option<io::Result<Vec<u8>>> = None;
    let res = reader.for_each_entries_with_decision(|entry, data| {
        if entry.is_directory || entry.is_anti_item {
            return Ok(EntryDecision::Continue);
        }
        let norm = normalized_entry_name(entry.name.as_bytes(), decode_legacy);
        if norm == target_inner {
            found = Some(read_limited(data, max_len));
            return Ok(EntryDecision::Stop);
        }
        Ok(EntryDecision::Continue)
    });
    if let Some(out) = found {
        return out;
    }
    res.map_err(|e| io::Error::other(e.to_string()))?;
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("entry not found: {target_inner}"),
    ))
}

fn extract_files_direct(
    archive: &Path,
    kind: ArchiveKind,
    targets: &HashMap<String, PathBuf>,
    decode_legacy: &dyn Fn(&[u8]) -> String,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
    replace_existing: bool,
) -> io::Result<()> {
    match kind {
        ArchiveKind::Zip => {
            let file = File::open(archive)?;
            let mut zip = zip::ZipArchive::new(BufReader::new(file))
                .map_err(|e| io::Error::other(e.to_string()))?;
            let mut indices: Vec<(usize, PathBuf)> = Vec::new();
            for i in 0..zip.len() {
                if let Ok(raw) = zip.by_index_raw(i)
                    && !raw.is_dir()
                {
                    let norm = normalized_entry_name(raw.name_raw(), decode_legacy);
                    if let Some(dst) = targets.get(&norm) {
                        indices.push((i, dst.clone()));
                    }
                }
            }
            for (idx, dst) in indices {
                if cancel.load(Ordering::Relaxed) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                let mut entry = zip
                    .by_index(idx)
                    .map_err(|e| io::Error::other(e.to_string()))?;
                copy_stream_to_file(&mut entry, &dst, cancel, on_bytes, replace_existing)?;
            }
            Ok(())
        }
        ArchiveKind::Tar => {
            let file = File::open(archive)?;
            extract_tar_selection(
                BufReader::new(file),
                targets,
                decode_legacy,
                cancel,
                on_bytes,
                replace_existing,
            )
        }
        ArchiveKind::TarGz => {
            let file = File::open(archive)?;
            extract_tar_selection(
                flate2::read::GzDecoder::new(BufReader::new(file)),
                targets,
                decode_legacy,
                cancel,
                on_bytes,
                replace_existing,
            )
        }
        ArchiveKind::SevenZip => extract_7z_selection(
            archive,
            targets,
            decode_legacy,
            cancel,
            on_bytes,
            replace_existing,
        ),
        ArchiveKind::TarXz | ArchiveKind::TarBz2 | ArchiveKind::TarZst | ArchiveKind::Rar => Err(
            io::Error::new(io::ErrorKind::Unsupported, "handled via staging"),
        ),
    }
}

fn extract_tar_selection(
    reader: impl Read,
    targets: &HashMap<String, PathBuf>,
    decode_legacy: &dyn Fn(&[u8]) -> String,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
    replace_existing: bool,
) -> io::Result<()> {
    let mut tar = tar::Archive::new(reader);
    let mut extracted: HashSet<String> = HashSet::with_capacity(targets.len());
    for entry in tar.entries()? {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let mut entry = entry?;
        if !matches!(
            entry.header().entry_type(),
            tar::EntryType::Regular | tar::EntryType::Continuous
        ) {
            continue;
        }
        let norm = normalized_entry_name(&entry.path_bytes(), decode_legacy);
        if let Some(dst) = targets.get(&norm) {
            copy_stream_to_file(&mut entry, dst, cancel, on_bytes, replace_existing)?;
            extracted.insert(norm);
            if extracted.len() == targets.len() {
                break;
            }
        }
    }
    Ok(())
}

fn extract_7z_selection(
    archive: &Path,
    targets: &HashMap<String, PathBuf>,
    decode_legacy: &dyn Fn(&[u8]) -> String,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
    replace_existing: bool,
) -> io::Result<()> {
    use sevenz_rust2::{Archive, ArchiveReader, EntryDecision, Password};
    let mut file = BufReader::new(File::open(archive)?);
    let header = Archive::read(&mut file, &Password::empty())
        .map_err(|e| io::Error::other(e.to_string()))?;
    let mut reader = ArchiveReader::from_archive(header, &mut file, Password::empty());
    let mut extracted: HashSet<String> = HashSet::with_capacity(targets.len());
    let mut io_err: Option<io::Error> = None;
    let res = reader.for_each_entries_with_decision(|entry, data| {
        if cancel.load(Ordering::Relaxed) {
            io_err = Some(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            return Ok(EntryDecision::Stop);
        }
        if entry.is_directory || entry.is_anti_item {
            return Ok(EntryDecision::Continue);
        }
        let norm = normalized_entry_name(entry.name.as_bytes(), decode_legacy);
        if let Some(dst) = targets.get(&norm) {
            if let Err(e) = copy_stream_to_file(data, dst, cancel, on_bytes, replace_existing) {
                io_err = Some(e);
                return Ok(EntryDecision::Stop);
            }
            extracted.insert(norm);
            if extracted.len() == targets.len() {
                return Ok(EntryDecision::Stop);
            }
        }
        Ok(EntryDecision::Continue)
    });
    if let Some(err) = io_err {
        return Err(err);
    }
    res.map_err(|e| io::Error::other(e.to_string()))
}

struct TempFileGuard(Option<PathBuf>);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Streams `src` into a uniquely named sibling temp file (`create_new`, never following symlinks),
/// enforces [`MAX_EXTRACT_FILE_BYTES`], and atomically moves it to `dst`.
fn copy_stream_to_file(
    src: &mut dyn Read,
    dst: &Path,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
    replace_existing: bool,
) -> io::Result<()> {
    use std::io::Write;
    if let Ok(meta) = fs::symlink_metadata(dst)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing to overwrite symlink: {}", dst.display()),
        ));
    }
    let seq = STAGE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dst.with_file_name(format!(
        ".{}.tmp-{}-{seq}",
        dst.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    let file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let mut guard = TempFileGuard(Some(tmp.clone()));
    let mut out = io::BufWriter::new(file);
    let mut buf = vec![0u8; 64 * 1024];
    let mut written = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > MAX_EXTRACT_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "archive entry exceeds maximum extract size",
            ));
        }
        out.write_all(&buf[..n])?;
        on_bytes(n as u64);
    }
    out.flush()?;
    drop(out);

    match fs::rename(&tmp, dst) {
        Ok(()) => {
            guard.0 = None;
            Ok(())
        }
        Err(err) => {
            if !replace_existing {
                if fs::symlink_metadata(dst).is_ok_and(|m| m.file_type().is_file()) {
                    return Ok(());
                }
                return Err(err);
            }
            if let Ok(meta) = fs::symlink_metadata(dst) {
                if meta.file_type().is_symlink() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("refusing to overwrite symlink: {}", dst.display()),
                    ));
                }
                if meta.file_type().is_file() {
                    fs::remove_file(dst)?;
                    fs::rename(&tmp, dst)?;
                    guard.0 = None;
                    return Ok(());
                }
            }
            Err(err)
        }
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeFs;
    use std::io::Write;

    fn sample_zip(path: &Path) {
        let file = File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("readme.txt", opts).unwrap();
        zip.write_all(b"hello archive").unwrap();
        zip.start_file("src/ui/app.rs", opts).unwrap();
        zip.write_all(b"fn main() {}").unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn lists_stats_reads_and_extracts_zip_entries() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("sample.zip");
        sample_zip(&zip_path);
        let afs = ArchiveFs::new(
            FakeFs::new(),
            Arc::new(|b| String::from_utf8_lossy(b).into_owned()),
            dir.path().join("cache"),
        );

        let root = ArchivePath::root(&zip_path).to_path();
        let mut names: Vec<(String, bool)> = afs
            .read_dir(&root)
            .unwrap()
            .map(|r| {
                let e = r.unwrap();
                (e.name.to_string(), e.is_dir_like())
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![("readme.txt".into(), false), ("src".into(), true)]
        );

        let nested_dir = ArchivePath::new(&zip_path, "src/ui").to_path();
        let nested_entries: Vec<String> = afs
            .read_dir(&nested_dir)
            .unwrap()
            .map(|r| r.unwrap().name.to_string())
            .collect();
        assert_eq!(nested_entries, vec!["app.rs"]);

        let file_path = ArchivePath::new(&zip_path, "src/ui/app.rs").to_path();
        let stat = afs.stat(&file_path).unwrap();
        assert_eq!(stat.size, 12);
        assert_eq!(afs.read(&file_path, 1024).unwrap(), b"fn main() {}");

        let out_dir = dir.path().join("out");
        fs::create_dir_all(&out_dir).unwrap();
        let cancel = AtomicBool::new(false);
        let mut total_bytes = 0u64;
        let created = afs
            .extract_selection(&zip_path, &["src/ui".into()], &out_dir, &cancel, &mut |n| {
                total_bytes += n;
            })
            .unwrap();
        assert_eq!(created, vec![out_dir.join("ui")]);
        assert_eq!(
            fs::read_to_string(out_dir.join("ui").join("app.rs")).unwrap(),
            "fn main() {}"
        );
        assert_eq!(total_bytes, 12);
    }
}
