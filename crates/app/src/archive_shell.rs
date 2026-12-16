//! Virtual archive layer in the shell: [`ArchiveShell`] wraps the inner [`Shell`] (typically
//! [`crate::remote_shell::RemoteShell`]) and handles every shell operation involving an
//! `archive://...` path.
//!
//! - Opening a file inside an archive stages that single entry into `%TEMP%\Arke\archive-cache\`
//!   and launches it with its default program.
//! - Copying out extracts only the selected files/subfolders into the destination folder with
//!   byte progress and cancellation.
//! - For writable `.zip` archives: copying/moving in, deleting, renaming, creating folders, and
//!   creating files all rewrite the `.zip` atomically via [`arke_core::archive_zip_edit`] and
//!   invalidate [`arke_core::archive_fs::ArchiveFs`].
//! - For read-only archives (`.7z`, `.rar`, `.tar.*`, split sets), browsing, previews, opening,
//!   and copying out work seamlessly while mutations return a clear localized error.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use arke_core::archive_fs::ArchiveFs;
use arke_core::archive_path::ArchivePath;
use arke_core::archive_zip_edit;
use parking_lot::Mutex;
use rust_i18n::t;

use crate::shell::{
    ClipboardData, ClipboardFiles, CloudPin, CloudScan, DiscMedia, DragImage, DragImageRequest,
    DragOffers, DragOutEnd, FileDetails, FileOp, FolderAccess, FolderVisit, MenuHandler,
    NetConnect, NewFill, NewTypes, OpOutcome, OpProgress, PdfRender, PickRequest, Place,
    RecycleIds, RecycledItem, SettledOp, Shell, ShellError, ShellMenu, ShellMenuEntry, TypeApp,
    Undo, VolumeInfo, WindowRef,
};

#[derive(Clone)]
struct ClipRecord {
    seq: u32,
    paths: Vec<PathBuf>,
    cut: bool,
    stage_dir: PathBuf,
}

/// RAII temporary staging directory that always removes itself on drop.
struct TempStageDir(PathBuf);

impl Drop for TempStageDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// [`Shell`] wrapper intercepting `archive://...` paths.
pub(crate) struct ArchiveShell {
    inner: Arc<dyn Shell>,
    archive_fs: Arc<ArchiveFs>,
    clip: Mutex<Option<ClipRecord>>,
    temp_seq: AtomicU64,
}

impl ArchiveShell {
    pub(crate) fn new(inner: Arc<dyn Shell>, archive_fs: Arc<ArchiveFs>) -> Self {
        Self {
            inner,
            archive_fs,
            clip: Mutex::new(None),
            temp_seq: AtomicU64::new(0),
        }
    }

    fn stage_base_dir() -> PathBuf {
        arke_platform::paths::local_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("archive-stage")
    }

    /// Creates a brand-new unique staging directory (exclusive `create_dir`, never reusing a
    /// colliding PID-only folder).
    fn create_unique_stage_dir(&self, tag: &str) -> std::io::Result<PathBuf> {
        let base = Self::stage_base_dir();
        std::fs::create_dir_all(&base)?;
        for _ in 0..64 {
            let seq = self.temp_seq.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!("{tag}-{}-{seq}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate unique archive staging directory",
        ))
    }

    fn touches_archive(op: &FileOp) -> bool {
        match op {
            FileOp::Copy { sources, dest } | FileOp::Move { sources, dest } => {
                ArchivePath::from_path(dest).is_some()
                    || sources.iter().any(|p| ArchivePath::from_path(p).is_some())
            }
            FileOp::Delete { paths, .. } => {
                paths.iter().any(|p| ArchivePath::from_path(p).is_some())
            }
            FileOp::Rename { path, .. } => ArchivePath::from_path(path).is_some(),
            FileOp::RenameMany { items } => items
                .iter()
                .any(|(p, _)| ArchivePath::from_path(p).is_some()),
            FileOp::NewFolder { parent, .. } | FileOp::NewFile { parent, .. } => {
                ArchivePath::from_path(parent).is_some()
            }
        }
    }

    fn read_only_err() -> ShellError {
        ShellError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            t!("archive_browse.read_only").into_owned(),
        ))
    }

    fn ensure_writable(ap: &ArchivePath) -> Result<(), ShellError> {
        if ap.is_writable() {
            Ok(())
        } else {
            Err(Self::read_only_err())
        }
    }

    fn archive_op(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        match op {
            FileOp::Copy { .. } | FileOp::Move { .. } => {
                self.transfer(&SettledOp::unchecked(op.clone()), owner, progress)
            }
            FileOp::Delete { paths, .. } => {
                let mut by_archive: HashMap<PathBuf, Vec<String>> = HashMap::new();
                for path in paths {
                    let Some(ap) = ArchivePath::from_path(path) else {
                        continue;
                    };
                    Self::ensure_writable(&ap)?;
                    by_archive.entry(ap.archive).or_default().push(ap.inner);
                }
                let decode = self.archive_fs.decode_legacy();
                for (archive, inners) in by_archive {
                    if progress.cancel.load(Ordering::Relaxed) {
                        return Ok(OpOutcome::Cancelled);
                    }
                    archive_zip_edit::delete_entries(&archive, &inners, &**decode)?;
                    self.archive_fs.invalidate(&archive);
                    progress
                        .done
                        .fetch_add(inners.len() as u64, Ordering::Relaxed);
                }
                Ok(OpOutcome::Done)
            }
            FileOp::Rename { path, new_name } => {
                let Some(ap) = ArchivePath::from_path(path) else {
                    return self.inner.file_op(op, owner);
                };
                Self::ensure_writable(&ap)?;
                let decode = self.archive_fs.decode_legacy();
                archive_zip_edit::rename_entry(&ap.archive, &ap.inner, new_name, &**decode)?;
                self.archive_fs.invalidate(&ap.archive);
                Ok(OpOutcome::Done)
            }
            FileOp::RenameMany { items } => self.archive_rename_many(items, owner, progress),
            FileOp::NewFolder { parent, name } => {
                let Some(ap) = ArchivePath::from_path(parent) else {
                    return self.inner.file_op(op, owner);
                };
                Self::ensure_writable(&ap)?;
                arke_core::path::validate_file_name(name).map_err(|e| {
                    ShellError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        e.to_string(),
                    ))
                })?;
                let target = ap.join(name);
                let decode = self.archive_fs.decode_legacy();
                archive_zip_edit::create_dir(&ap.archive, &target.inner, &**decode)?;
                self.archive_fs.invalidate(&ap.archive);
                Ok(OpOutcome::Done)
            }
            FileOp::NewFile { parent, name } => {
                let Some(ap) = ArchivePath::from_path(parent) else {
                    return self.inner.file_op(op, owner);
                };
                Self::ensure_writable(&ap)?;
                arke_core::path::validate_file_name(name).map_err(|e| {
                    ShellError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        e.to_string(),
                    ))
                })?;
                let stage_dir = TempStageDir(self.create_unique_stage_dir("newfile")?);
                let empty = stage_dir.0.join(name);
                std::fs::write(&empty, b"")?;
                let decode = self.archive_fs.decode_legacy();
                archive_zip_edit::add_local_entries(
                    &ap.archive,
                    &ap.inner,
                    std::slice::from_ref(&empty),
                    &**decode,
                    &progress.cancel,
                    &mut |_| {},
                )?;
                drop(stage_dir);
                self.archive_fs.invalidate(&ap.archive);
                Ok(OpOutcome::Done)
            }
        }
    }

    fn archive_rename_many(
        &self,
        items: &[(PathBuf, String)],
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        let decode = self.archive_fs.decode_legacy();
        let mut by_archive: HashMap<PathBuf, Vec<(String, String)>> = HashMap::new();
        let mut local_items: Vec<(PathBuf, String)> = Vec::new();
        for (path, new_name) in items {
            if let Some(ap) = ArchivePath::from_path(path) {
                Self::ensure_writable(&ap)?;
                by_archive
                    .entry(ap.archive)
                    .or_default()
                    .push((ap.inner, new_name.clone()));
            } else {
                local_items.push((path.clone(), new_name.clone()));
            }
        }
        for (archive, pairs) in by_archive {
            if progress.cancel.load(Ordering::Relaxed) {
                return Ok(OpOutcome::Cancelled);
            }
            let count = pairs.len() as u64;
            archive_zip_edit::rename_entries(&archive, &pairs, &**decode)?;
            self.archive_fs.invalidate(&archive);
            progress.done.fetch_add(count, Ordering::Relaxed);
        }
        if !local_items.is_empty() {
            let local_op = FileOp::RenameMany { items: local_items };
            return self.inner.file_op_tracked(&local_op, owner, progress).0;
        }
        Ok(OpOutcome::Done)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "handles archive->local, local->archive, and archive->archive transfers in one flow"
    )]
    fn transfer(
        &self,
        op: &SettledOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        type ArchiveExtractMap = HashMap<(PathBuf, PathBuf), Vec<(String, Option<String>)>>;
        type ArchiveAddMap = HashMap<(PathBuf, String), Vec<(PathBuf, Option<String>)>>;

        let is_move = op.is_move();
        let decode = self.archive_fs.decode_legacy();

        // Separate transfers by direction while honoring each item's settled rename.
        let mut from_archive_to_local: ArchiveExtractMap = HashMap::new();
        let mut from_local_to_archive: ArchiveAddMap = HashMap::new();
        let mut archive_to_archive: Vec<(ArchivePath, ArchivePath, Option<String>)> = Vec::new();
        let mut local_to_local: Vec<arke_platform::types::Placed> = Vec::new();
        let mut local_moved_sources: Vec<PathBuf> = Vec::new();
        let mut archive_moved_sources: HashMap<PathBuf, Vec<String>> = HashMap::new();

        for item in &op.items {
            let rename_to = item.new_name().map(str::to_owned);
            match (
                ArchivePath::from_path(&item.source),
                ArchivePath::from_path(&item.folder),
            ) {
                (Some(src_ap), None) => {
                    if is_move {
                        Self::ensure_writable(&src_ap)?;
                        archive_moved_sources
                            .entry(src_ap.archive.clone())
                            .or_default()
                            .push(src_ap.inner.clone());
                    }
                    from_archive_to_local
                        .entry((src_ap.archive, item.folder.clone()))
                        .or_default()
                        .push((src_ap.inner, rename_to));
                }
                (None, Some(dst_ap)) => {
                    Self::ensure_writable(&dst_ap)?;
                    if is_move {
                        local_moved_sources.push(item.source.clone());
                    }
                    from_local_to_archive
                        .entry((dst_ap.archive, dst_ap.inner))
                        .or_default()
                        .push((item.source.clone(), rename_to));
                }
                (Some(src_ap), Some(dst_ap)) => {
                    Self::ensure_writable(&dst_ap)?;
                    let dest_name = rename_to.clone().unwrap_or_else(|| src_ap.name());
                    let target_inner = dst_ap.join(&dest_name).inner;
                    // Moving or copying an entry onto its exact same location inside the same
                    // archive is a no-op; never queue it for deletion!
                    if arke_core::path::same(&src_ap.archive, &dst_ap.archive)
                        && target_inner == src_ap.inner
                    {
                        continue;
                    }
                    if is_move {
                        Self::ensure_writable(&src_ap)?;
                        archive_moved_sources
                            .entry(src_ap.archive.clone())
                            .or_default()
                            .push(src_ap.inner.clone());
                    }
                    archive_to_archive.push((src_ap, dst_ap, rename_to));
                }
                (None, None) => {
                    local_to_local.push(item.clone());
                }
            }
        }

        // 0. Local -> Local items in a mixed batch.
        if !local_to_local.is_empty() {
            let local_settled = SettledOp {
                items: local_to_local,
                ..op.clone()
            };
            let outcome = self
                .inner
                .file_op_settled(&local_settled, owner, progress)
                .0?;
            if matches!(outcome, OpOutcome::Cancelled) {
                return Ok(OpOutcome::Cancelled);
            }
        }

        // 1. Archive -> Local extraction.
        for ((archive, dest_dir), inners) in from_archive_to_local {
            if progress.cancel.load(Ordering::Relaxed) {
                return Ok(OpOutcome::Cancelled);
            }
            let count = inners.len() as u64;
            let res = self.archive_fs.extract_selection_mapped(
                &archive,
                &inners,
                &dest_dir,
                &progress.cancel,
                &mut |n| {
                    progress.bytes.fetch_add(n, Ordering::Relaxed);
                    progress.work_done.fetch_add(n, Ordering::Relaxed);
                },
            );
            match res {
                Ok(_) => {
                    progress.done.fetch_add(count, Ordering::Relaxed);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    return Ok(OpOutcome::Cancelled);
                }
                Err(e) => return Err(ShellError::Io(e)),
            }
        }

        // 2. Local -> Archive (.zip) addition.
        for ((archive, target_dir), sources) in from_local_to_archive {
            if progress.cancel.load(Ordering::Relaxed) {
                return Ok(OpOutcome::Cancelled);
            }
            let count = sources.len() as u64;
            let res = archive_zip_edit::add_local_entries_named(
                &archive,
                &target_dir,
                &sources,
                &**decode,
                &progress.cancel,
                &mut |n| {
                    progress.bytes.fetch_add(n, Ordering::Relaxed);
                    progress.work_done.fetch_add(n, Ordering::Relaxed);
                },
            );
            match res {
                Ok(_) => {
                    self.archive_fs.invalidate(&archive);
                    progress.done.fetch_add(count, Ordering::Relaxed);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    return Ok(OpOutcome::Cancelled);
                }
                Err(e) => return Err(ShellError::Io(e)),
            }
        }

        // 3. Archive -> Archive (stage to unique temp dir then add into destination zip).
        for (src_ap, dst_ap, rename_to) in archive_to_archive {
            if progress.cancel.load(Ordering::Relaxed) {
                return Ok(OpOutcome::Cancelled);
            }
            let stage_dir = TempStageDir(self.create_unique_stage_dir("arc-xfer")?);
            let extracted = self.archive_fs.extract_selection(
                &src_ap.archive,
                std::slice::from_ref(&src_ap.inner),
                &stage_dir.0,
                &progress.cancel,
                &mut |n| {
                    progress.bytes.fetch_add(n, Ordering::Relaxed);
                    progress.work_done.fetch_add(n, Ordering::Relaxed);
                },
            );
            let add_res = match extracted {
                Ok(paths) => {
                    let named: Vec<(PathBuf, Option<String>)> =
                        paths.into_iter().map(|p| (p, rename_to.clone())).collect();
                    archive_zip_edit::add_local_entries_named(
                        &dst_ap.archive,
                        &dst_ap.inner,
                        &named,
                        &**decode,
                        &progress.cancel,
                        &mut |n| {
                            progress.bytes.fetch_add(n, Ordering::Relaxed);
                            progress.work_done.fetch_add(n, Ordering::Relaxed);
                        },
                    )
                }
                Err(e) => Err(e),
            };
            drop(stage_dir);
            match add_res {
                Ok(_) => {
                    self.archive_fs.invalidate(&dst_ap.archive);
                    progress.done.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    return Ok(OpOutcome::Cancelled);
                }
                Err(e) => return Err(ShellError::Io(e)),
            }
        }

        // 4. Remove moved sources only after every copy succeeded.
        for (archive, inners) in archive_moved_sources {
            archive_zip_edit::delete_entries(&archive, &inners, &**decode)?;
            self.archive_fs.invalidate(&archive);
        }
        if !local_moved_sources.is_empty() {
            let del = FileOp::Delete {
                paths: local_moved_sources,
                recycle: false,
            };
            self.inner.file_op_tracked(&del, owner, progress).0?;
        }
        Ok(OpOutcome::Done)
    }
}

fn is_archive(path: &Path) -> bool {
    ArchivePath::from_path(path).is_some()
}

impl Shell for ArchiveShell {
    fn load_places(&self) -> Vec<Place> {
        self.inner.load_places()
    }
    fn quick_access_pinned(&self) -> Option<Vec<PathBuf>> {
        self.inner.quick_access_pinned()
    }
    fn recent_files_enabled(&self) -> bool {
        self.inner.recent_files_enabled()
    }
    fn window_at_cursor(&self) -> Option<(WindowRef, (i32, i32))> {
        self.inner.window_at_cursor()
    }
    fn disk_spaces(&self, roots: &[PathBuf]) -> Vec<(PathBuf, (u64, u64))> {
        self.inner.disk_spaces(roots)
    }
    fn open(&self, path: &Path, sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        if let Some(ap) = ArchivePath::from_path(path) {
            let staged = self.archive_fs.stage_file(&ap)?;
            return self.inner.open(&staged, None);
        }
        self.inner.open(path, sort)
    }
    fn opens_with_arke(&self, path: &Path) -> bool {
        if is_archive(path) {
            return false;
        }
        self.inner.opens_with_arke(path)
    }
    fn expand_env(&self, input: &str) -> String {
        self.inner.expand_env(input)
    }
    fn format_time(&self, time: SystemTime) -> String {
        self.inner.format_time(time)
    }
    fn format_time_long(&self, time: SystemTime) -> String {
        self.inner.format_time_long(time)
    }
    fn format_time_short(&self, time: SystemTime) -> String {
        self.inner.format_time_short(time)
    }
    fn file_op(&self, op: &FileOp, owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        if Self::touches_archive(op) {
            let progress = Arc::new(OpProgress::default());
            return self.archive_op(op, owner, &progress);
        }
        self.inner.file_op(op, owner)
    }
    fn file_op_undoable(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        if Self::touches_archive(op) {
            return (self.file_op(op, owner), None);
        }
        self.inner.file_op_undoable(op, owner)
    }
    fn file_op_tracked(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        if Self::touches_archive(op) {
            return (self.archive_op(op, owner, progress), None);
        }
        self.inner.file_op_tracked(op, owner, progress)
    }
    fn file_op_settled(
        &self,
        op: &SettledOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        if Self::touches_archive(&op.op) {
            return (self.transfer(op, owner, progress), None);
        }
        self.inner.file_op_settled(op, owner, progress)
    }
    fn can_elevate(&self, paths: &[PathBuf]) -> bool {
        !paths.iter().any(|p| is_archive(p)) && self.inner.can_elevate(paths)
    }
    fn file_op_elevated(
        &self,
        op: &SettledOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        if Self::touches_archive(&op.op) {
            return Err(ShellError::Unsupported);
        }
        self.inner.file_op_elevated(op, owner, progress)
    }
    fn drag_out(
        &self,
        paths: &[PathBuf],
        offers: DragOffers,
        image: Option<&DragImage>,
        after_lost_press: bool,
    ) -> Result<DragOutEnd, ShellError> {
        if paths.iter().any(|p| is_archive(p)) {
            return Ok(DragOutEnd::Finished);
        }
        self.inner.drag_out(paths, offers, image, after_lost_press)
    }
    fn start_drag_out(
        &self,
        paths: &[PathBuf],
        offers: DragOffers,
        after_lost_press: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Option<flume::Receiver<DragOutEnd>> {
        if paths.iter().any(|p| is_archive(p)) {
            return None;
        }
        self.inner
            .start_drag_out(paths, offers, after_lost_press, window, cx)
    }
    fn drag_out_remote(
        &self,
        items: &Arc<crate::remote_shell::RemoteItems>,
        image: Option<&DragImage>,
        after_lost_press: bool,
        copies: &flume::Sender<crate::remote_shell::DropCopy>,
    ) -> Result<DragOutEnd, ShellError> {
        self.inner
            .drag_out_remote(items, image, after_lost_press, copies)
    }
    fn escape_pressed(&self) -> bool {
        self.inner.escape_pressed()
    }
    fn covered_at_cursor(&self, owner: Option<WindowRef>) -> bool {
        self.inner.covered_at_cursor(owner)
    }
    fn drag_image(
        &self,
        base: Option<arke_core::thumbs::Thumbnail>,
        request: &DragImageRequest,
    ) -> Option<DragImage> {
        if is_archive(&request.path) {
            let request = DragImageRequest {
                own_icon: false,
                ..request.clone()
            };
            return self.inner.drag_image(base, &request);
        }
        self.inner.drag_image(base, request)
    }
    fn undo(&self, undo: &Undo, owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        self.inner.undo(undo, owner)
    }
    fn undo_tracked(
        &self,
        undo: &Undo,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        self.inner.undo_tracked(undo, owner, progress)
    }
    fn recycle_bin(
        &self,
        found: &mut dyn FnMut(Vec<RecycledItem>) -> bool,
    ) -> Result<(), ShellError> {
        self.inner.recycle_bin(found)
    }
    fn recycle_restore(
        &self,
        items: &[RecycledItem],
        owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        self.inner.recycle_restore(items, owner)
    }
    fn recycle_restore_to(
        &self,
        items: &[RecycledItem],
        dest: &Path,
        owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        self.inner.recycle_restore_to(items, dest, owner)
    }
    fn recycle_drag_ids(&self, items: &[RecycledItem]) -> Result<RecycleIds, ShellError> {
        self.inner.recycle_drag_ids(items)
    }
    fn drag_out_recycled(
        &self,
        ids: &RecycleIds,
        image: Option<&DragImage>,
        after_lost_press: bool,
    ) -> Result<DragOutEnd, ShellError> {
        self.inner.drag_out_recycled(ids, image, after_lost_press)
    }
    fn recycle_purge(
        &self,
        items: &[RecycledItem],
        progress: &OpProgress,
    ) -> Result<OpOutcome, ShellError> {
        self.inner.recycle_purge(items, progress)
    }
    fn set_clipboard_files(&self, files: &ClipboardFiles) -> Result<u32, ShellError> {
        if !files.paths.iter().any(|p| is_archive(p)) {
            let prev = self.clip.lock().take();
            if let Some(prev) = prev {
                let _ = std::fs::remove_dir_all(&prev.stage_dir);
            }
            return self.inner.set_clipboard_files(files);
        }
        // Stage archive items into a unique user-private folder so pasting into external apps
        // works too, without colliding with concurrent copies or leaving stale clip dirs around.
        let stage_dir = self.create_unique_stage_dir("clip")?;
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut by_archive: HashMap<PathBuf, Vec<String>> = HashMap::new();
        let mut staged: Vec<PathBuf> = Vec::new();
        for p in &files.paths {
            if let Some(ap) = ArchivePath::from_path(p) {
                by_archive.entry(ap.archive).or_default().push(ap.inner);
            } else {
                staged.push(p.clone());
            }
        }
        for (archive, inners) in by_archive {
            let extracted = match self.archive_fs.extract_selection(
                &archive,
                &inners,
                &stage_dir,
                &cancel,
                &mut |_| {},
            ) {
                Ok(paths) => paths,
                Err(err) => {
                    let _ = std::fs::remove_dir_all(&stage_dir);
                    return Err(ShellError::Io(err));
                }
            };
            staged.extend(extracted);
        }
        let seq = match self.inner.set_clipboard_files(&ClipboardFiles {
            paths: staged,
            cut: false,
        }) {
            Ok(seq) => seq,
            Err(err) => {
                let _ = std::fs::remove_dir_all(&stage_dir);
                return Err(err);
            }
        };
        let prev = self.clip.lock().replace(ClipRecord {
            seq,
            paths: files.paths.clone(),
            cut: files.cut,
            stage_dir,
        });
        if let Some(prev) = prev {
            let _ = std::fs::remove_dir_all(&prev.stage_dir);
        }
        Ok(seq)
    }
    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        let record = self.clip.lock().clone();
        if let Some(record) = record
            && self.inner.clipboard_seq() == record.seq
        {
            return Ok(Some((
                ClipboardFiles {
                    paths: record.paths,
                    cut: record.cut,
                },
                record.seq,
            )));
        }
        self.inner.clipboard_files()
    }
    fn set_clipboard_remote(
        &self,
        items: &Arc<crate::remote_shell::RemoteItems>,
    ) -> Result<u32, ShellError> {
        self.inner.set_clipboard_remote(items)
    }
    fn clipboard_is_remote(&self, seq: u32) -> bool {
        self.inner.clipboard_is_remote(seq)
    }
    fn clipboard_virtual_files(&self) -> Result<Option<crate::platform::VirtualDrop>, ShellError> {
        self.inner.clipboard_virtual_files()
    }
    fn clear_clipboard_if(&self, seq: u32) {
        self.inner.clear_clipboard_if(seq);
    }
    fn clipboard_seq(&self) -> u32 {
        self.inner.clipboard_seq()
    }
    fn clipboard_has_files(&self) -> bool {
        self.inner.clipboard_has_files()
    }
    fn clipboard_has_data(&self) -> bool {
        self.inner.clipboard_has_data()
    }
    fn clipboard_data(&self) -> Result<Option<ClipboardData>, ShellError> {
        self.inner.clipboard_data()
    }
    fn is_local_disk(&self, path: &Path) -> bool {
        !is_archive(path) && self.inner.is_local_disk(path)
    }
    fn is_fixed_disk(&self, path: &Path) -> bool {
        !is_archive(path) && self.inner.is_fixed_disk(path)
    }
    fn has_recycle_bin(&self, path: &Path) -> bool {
        !is_archive(path) && self.inner.has_recycle_bin(path)
    }
    fn file_icon(&self, path: &Path, size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        if is_archive(path) {
            return None;
        }
        self.inner.file_icon(path, size)
    }
    fn type_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        self.inner.type_icon(ext, px)
    }
    fn app_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        self.inner.app_icon(ext, px)
    }
    fn video_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        if is_archive(path) {
            return Ok(None);
        }
        self.inner.video_thumbnail(path, max_side)
    }
    fn device_thumbnail(&self, path: &Path) -> Result<Option<Vec<u8>>, ShellError> {
        if is_archive(path) {
            return Ok(None);
        }
        self.inner.device_thumbnail(path)
    }
    fn media_details(
        &self,
        path: &Path,
    ) -> Result<Option<arke_core::media_info::MediaDetails>, ShellError> {
        if is_archive(path) {
            return Ok(None);
        }
        self.inner.media_details(path)
    }
    fn open_video(&self, path: &Path, max: (u32, u32)) -> Option<crate::video_host::VideoSession> {
        if is_archive(path) {
            return None;
        }
        self.inner.open_video(path, max)
    }
    fn icon_resource(
        &self,
        path: &Path,
        index: i32,
        px: u32,
    ) -> Option<arke_core::thumbs::Thumbnail> {
        if is_archive(path) {
            return None;
        }
        self.inner.icon_resource(path, index, px)
    }
    fn shell_menu(
        &self,
        paths: &[PathBuf],
        background: bool,
        extended: bool,
    ) -> Result<ShellMenu, ShellError> {
        if paths.iter().any(|p| is_archive(p)) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.shell_menu(paths, background, extended)
    }
    fn has_shell_menu(&self, items: &[(PathBuf, bool)], background: bool) -> bool {
        items.iter().all(|(p, _)| !is_archive(p)) && self.inner.has_shell_menu(items, background)
    }
    fn shell_menu_prefetch(&self) -> bool {
        self.inner.shell_menu_prefetch()
    }
    fn invoke_shell_menu(
        &self,
        session: u64,
        id: u32,
        client_point: (i32, i32),
        owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        self.inner
            .invoke_shell_menu(session, id, client_point, owner)
    }
    fn release_shell_menu(&self, session: u64) {
        self.inner.release_shell_menu(session);
    }
    fn fill_shell_submenu(
        &self,
        session: u64,
        index: u32,
    ) -> Result<Vec<ShellMenuEntry>, ShellError> {
        self.inner.fill_shell_submenu(session, index)
    }
    fn shell_menu_kind(&self, paths: &[PathBuf], background: bool) -> Option<String> {
        if paths.iter().any(|p| is_archive(p)) {
            return None;
        }
        self.inner.shell_menu_kind(paths, background)
    }
    fn packaged_item_types(&self, clsid: &str) -> Vec<String> {
        self.inner.packaged_item_types(clsid)
    }
    fn packaged_commands(&self, kind: &str) -> Vec<String> {
        self.inner.packaged_commands(kind)
    }
    fn packaged_commands_of_type(&self, kind: &str) -> Vec<String> {
        self.inner.packaged_commands_of_type(kind)
    }
    fn blocked_shell_extensions(&self) -> Arc<[String]> {
        self.inner.blocked_shell_extensions()
    }
    fn new_file_types(&self) -> NewTypes {
        self.inner.new_file_types()
    }
    fn fill_new_file(&self, path: &Path, fill: &NewFill) -> Result<(), ShellError> {
        if is_archive(path) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.fill_new_file(path, fill)
    }
    fn shell_menu_handlers(
        &self,
        paths: &[PathBuf],
        background: bool,
    ) -> Result<Vec<MenuHandler>, ShellError> {
        if paths.iter().any(|p| is_archive(p)) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.shell_menu_handlers(paths, background)
    }
    fn shell_menu_handler(
        &self,
        paths: &[PathBuf],
        background: bool,
        extended: bool,
        handler: &MenuHandler,
        group: u64,
    ) -> Result<(ShellMenu, std::time::Duration), ShellError> {
        if paths.iter().any(|p| is_archive(p)) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner
            .shell_menu_handler(paths, background, extended, handler, group)
    }
    fn shell_drop_handlers(&self, folder: &Path) -> Result<Vec<MenuHandler>, ShellError> {
        if is_archive(folder) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.shell_drop_handlers(folder)
    }
    fn shell_drop_handler(
        &self,
        paths: &[PathBuf],
        folder: &Path,
        handler: &MenuHandler,
        group: u64,
    ) -> Result<(ShellMenu, std::time::Duration), ShellError> {
        if is_archive(folder) || paths.iter().any(|p| is_archive(p)) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.shell_drop_handler(paths, folder, handler, group)
    }
    fn set_clipboard_text(&self, text: &str) -> Result<(), ShellError> {
        self.inner.set_clipboard_text(text)
    }
    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        if let Some(ap) = ArchivePath::from_path(path) {
            return self.inner.reveal_in_explorer(&ap.archive, true);
        }
        self.inner.reveal_in_explorer(path, select)
    }
    fn is_namespace_path(&self, text: &str) -> bool {
        self.inner.is_namespace_path(text)
    }
    fn open_namespace_in_explorer(&self, target: &str) -> Result<(), ShellError> {
        self.inner.open_namespace_in_explorer(target)
    }
    fn file_details(&self, path: &Path) -> FileDetails {
        if is_archive(path) {
            return FileDetails::default();
        }
        self.inner.file_details(path)
    }
    fn set_attributes(&self, paths: &[PathBuf], set: u32, clear: u32) -> Result<(), ShellError> {
        if paths.iter().any(|p| is_archive(p)) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.set_attributes(paths, set, clear)
    }
    fn is_blocked(&self, path: &Path) -> bool {
        !is_archive(path) && self.inner.is_blocked(path)
    }
    fn unblock(&self, path: &Path) -> Result<(), ShellError> {
        if is_archive(path) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.unblock(path)
    }
    fn default_app(&self, path: &Path) -> Option<String> {
        if is_archive(path) {
            return None;
        }
        self.inner.default_app(path)
    }
    fn volume_info(&self, root: &Path) -> Option<VolumeInfo> {
        if is_archive(root) {
            return None;
        }
        self.inner.volume_info(root)
    }
    fn show_properties(
        &self,
        paths: &[PathBuf],
        owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        if paths.iter().any(|p| is_archive(p)) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.show_properties(paths, owner)
    }
    fn shortcut_target(&self, path: &Path) -> Option<(PathBuf, bool)> {
        if is_archive(path) {
            return None;
        }
        self.inner.shortcut_target(path)
    }
    fn set_cloud_pin(&self, paths: &[PathBuf], pin: CloudPin) -> Result<(), ShellError> {
        if paths.iter().any(|p| is_archive(p)) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.set_cloud_pin(paths, pin)
    }
    fn create_shortcuts(
        &self,
        sources: &[PathBuf],
        dest: &Path,
    ) -> Result<Vec<PathBuf>, ShellError> {
        if is_archive(dest) || sources.iter().any(|p| is_archive(p)) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.create_shortcuts(sources, dest)
    }
    fn recent_files(&self, limit: usize) -> Vec<crate::home::RecentFile> {
        self.inner.recent_files(limit)
    }
    fn remove_recent_file(&self, path: &Path) -> Result<(), ShellError> {
        self.inner.remove_recent_file(path)
    }
    fn is_ejectable(&self, root: &Path) -> bool {
        !is_archive(root) && self.inner.is_ejectable(root)
    }
    fn is_optical(&self, root: &Path) -> bool {
        !is_archive(root) && self.inner.is_optical(root)
    }
    fn disc_media(&self, root: &Path) -> DiscMedia {
        if is_archive(root) {
            return DiscMedia::NotOptical;
        }
        self.inner.disc_media(root)
    }
    fn eject_drive(&self, root: &Path) -> Result<(), ShellError> {
        self.inner.eject_drive(root)
    }
    fn eject_with_windows(&self, root: &Path) -> Result<(), ShellError> {
        self.inner.eject_with_windows(root)
    }
    fn is_drive_locked(&self, root: &Path) -> bool {
        !is_archive(root) && self.inner.is_drive_locked(root)
    }
    fn unlock_drive(&self, root: &Path) -> Result<bool, ShellError> {
        if is_archive(root) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.unlock_drive(root)
    }
    fn folder_access(&self, path: &Path) -> FolderAccess {
        if is_archive(path) {
            return FolderAccess::NotDenied;
        }
        self.inner.folder_access(path)
    }
    fn grant_folder_access(&self, path: &Path) -> Result<crate::shell::AccessGrant, ShellError> {
        if is_archive(path) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.grant_folder_access(path)
    }
    fn ejects_with_windows(&self) -> bool {
        self.inner.ejects_with_windows()
    }
    fn format_drive(&self, root: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        if is_archive(root) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.format_drive(root, owner)
    }
    fn disk_cleanup(&self, root: &Path) -> Result<(), ShellError> {
        if is_archive(root) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.disk_cleanup(root)
    }
    fn choose_app(&self, path: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        if is_archive(path) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.choose_app(path, owner)
    }
    fn type_apps(&self, path: &Path, icon_px: u32) -> Vec<TypeApp> {
        if is_archive(path) {
            return Vec::new();
        }
        self.inner.type_apps(path, icon_px)
    }
    fn open_with_type_app(&self, path: &Path, id: &str) -> Result<bool, ShellError> {
        if is_archive(path) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.open_with_type_app(path, id)
    }
    fn set_default_app(&self, path: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        if is_archive(path) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.set_default_app(path, owner)
    }
    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        if let Some(ap) = ArchivePath::from_path(dir)
            && let Some(parent) = ap.archive.parent()
        {
            return self.inner.open_terminal(parent);
        }
        self.inner.open_terminal(dir)
    }
    fn run_in(&self, command_line: &str, dir: &Path) -> Result<(), ShellError> {
        if let Some(ap) = ArchivePath::from_path(dir)
            && let Some(parent) = ap.archive.parent()
        {
            return self.inner.run_in(command_line, parent);
        }
        self.inner.run_in(command_line, dir)
    }
    fn run_program(&self, program: &Path, args: &std::ffi::OsStr) -> Result<(), ShellError> {
        self.inner.run_program(program, args)
    }
    fn run_with_files(&self, program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
        if is_archive(program) || files.iter().any(|f| is_archive(f)) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.run_with_files(program, files)
    }
    fn write_pipe(&self, pipe: &str, line: &str) -> Result<(), ShellError> {
        self.inner.write_pipe(pipe, line)
    }
    fn local_parts(&self, time: SystemTime) -> Option<[u16; 6]> {
        self.inner.local_parts(time)
    }
    fn decode_ansi(&self, bytes: &[u8]) -> String {
        self.inner.decode_ansi(bytes)
    }
    fn solid_state(&self, path: &Path) -> bool {
        match ArchivePath::from_path(path) {
            Some(ap) => self.inner.solid_state(&ap.archive),
            None => self.inner.solid_state(path),
        }
    }
    fn net_probe(&self) -> Option<Arc<dyn arke_core::net::NetProbe>> {
        self.inner.net_probe()
    }
    fn net_connect(&self, request: &NetConnect) -> Result<Option<u32>, ShellError> {
        self.inner.net_connect(request)
    }
    fn net_disconnect(&self, drive: &Path) -> Result<(), ShellError> {
        self.inner.net_disconnect(drive)
    }
    fn set_autostart(&self, on: bool) -> Result<(), ShellError> {
        self.inner.set_autostart(on)
    }
    fn set_start_menu(&self, on: bool) -> Result<(), ShellError> {
        self.inner.set_start_menu(on)
    }
    fn taskbar_app_id(&self) -> Option<String> {
        self.inner.taskbar_app_id()
    }
    fn update_pinned_shortcuts(&self) -> Result<usize, ShellError> {
        self.inner.update_pinned_shortcuts()
    }
    fn map_drive_dialog(&self, owner: Option<WindowRef>) -> Result<bool, ShellError> {
        self.inner.map_drive_dialog(owner)
    }
    fn disconnect_drive_dialog(&self, owner: Option<WindowRef>) -> Result<bool, ShellError> {
        self.inner.disconnect_drive_dialog(owner)
    }
    fn pick_file(
        &self,
        request: &PickRequest,
        owner: Option<WindowRef>,
    ) -> Result<Option<PathBuf>, ShellError> {
        self.inner.pick_file(request, owner)
    }
    fn drive_key(&self, path: &Path) -> String {
        match ArchivePath::from_path(path) {
            Some(ap) => self.inner.drive_key(&ap.archive),
            None => self.inner.drive_key(path),
        }
    }
    fn render_pdf(&self, path: &Path, page: u32, max: (u32, u32)) -> Result<PdfRender, ShellError> {
        if let Some(ap) = ArchivePath::from_path(path) {
            let staged = self.archive_fs.stage_file(&ap)?;
            return self.inner.render_pdf(&staged, page, max);
        }
        self.inner.render_pdf(path, page, max)
    }
    fn pdf_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        if is_archive(path) {
            return Ok(None);
        }
        self.inner.pdf_thumbnail(path, max_side)
    }
    fn cloud_scan(&self, dir: &Path, items: &[Arc<str>]) -> CloudScan {
        if is_archive(dir) {
            return CloudScan::default();
        }
        self.inner.cloud_scan(dir, items)
    }
    fn cloud_verify(&self, dir: &Path, plain: Vec<Arc<str>>) -> (Vec<Arc<str>>, Vec<Arc<str>>) {
        if is_archive(dir) {
            return (plain, Vec::new());
        }
        self.inner.cloud_verify(dir, plain)
    }
    fn cloud_item_states(
        &self,
        dir: &Path,
        items: &[(Arc<str>, bool)],
    ) -> Vec<(Arc<str>, arke_core::entry::CloudSync)> {
        if is_archive(dir) {
            return Vec::new();
        }
        self.inner.cloud_item_states(dir, items)
    }
    fn folder_visit(&self, slot: u64, visit: Option<FolderVisit>) {
        if visit.as_ref().is_some_and(|v| is_archive(&v.dir)) {
            return;
        }
        self.inner.folder_visit(slot, visit);
    }
    fn folder_revisit(&self, slot: u64) {
        self.inner.folder_revisit(slot);
    }
    fn beep(&self) {
        self.inner.beep();
    }
}
