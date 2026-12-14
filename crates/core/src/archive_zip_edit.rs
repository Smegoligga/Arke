//! Atomic in-place mutations for `.zip` archives (add files/folders, delete, rename, create
//! directory).
//!
//! Untouched entries are copied with [`zip::ZipWriter::raw_copy_file`] / `raw_copy_file_rename`
//! so editing one entry in a large archive does not recompress existing entries. Every edit writes
//! to a sibling temporary file, flushes it, and swaps it into place with backup rollback on
//! failure so the original `.zip` is never left half-written.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::archive_path::normalize_inner;
use crate::fs::debug_assert_not_ui_thread;

/// Maximum recursion depth when collecting local directories to add to a `.zip`.
const MAX_COLLECT_DEPTH: usize = 64;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn validate_inner_path(inner: &str) -> io::Result<()> {
    if inner.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty archive entry name",
        ));
    }
    for segment in inner.split('/') {
        crate::path::validate_file_name(segment).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid archive entry name: {e}"),
            )
        })?;
    }
    Ok(())
}

fn validate_single_name(name: &str) -> io::Result<()> {
    crate::path::validate_file_name(name).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid archive entry name: {e}"),
        )
    })
}

fn normalized_name(raw: &[u8], decode_legacy: &dyn Fn(&[u8]) -> String) -> String {
    let text = match std::str::from_utf8(raw) {
        Ok(s) => s.to_owned(),
        Err(_) => decode_legacy(raw),
    };
    normalize_inner(&text)
}

fn ensure_writable_zip(zip_path: &Path) -> io::Result<()> {
    debug_assert_not_ui_thread("archive_zip_edit", zip_path);
    if !zip_path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("zip not found: {}", zip_path.display()),
        ));
    }
    let name = zip_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name.ends_with(".001") || zip_path.with_extension("z01").is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "split zip archives are read-only",
        ));
    }
    Ok(())
}

fn temp_sibling(zip_path: &Path, tag: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base = zip_path.file_name().unwrap_or_default().to_string_lossy();
    zip_path.with_file_name(format!(".{base}.arke-{tag}-{}-{seq}", std::process::id()))
}

/// Replaces `dest` with `tmp` safely on both Windows (where `rename` fails if `dest` exists) and
/// Unix, rolling back from backup if the swap fails.
fn swap_in_place(tmp: &Path, dest: &Path) -> io::Result<()> {
    #[cfg(not(windows))]
    {
        fs::rename(tmp, dest)
    }
    #[cfg(windows)]
    {
        let backup = temp_sibling(dest, "bak");
        fs::rename(dest, &backup)?;
        match fs::rename(tmp, dest) {
            Ok(()) => {
                let _ = fs::remove_file(&backup);
                Ok(())
            }
            Err(err) => {
                let _ = fs::rename(&backup, dest);
                let _ = fs::remove_file(tmp);
                Err(err)
            }
        }
    }
}

fn rewrite_zip(
    zip_path: &Path,
    edit: impl FnOnce(
        &mut ZipArchive<BufReader<File>>,
        &mut ZipWriter<BufWriter<File>>,
    ) -> io::Result<()>,
) -> io::Result<()> {
    ensure_writable_zip(zip_path)?;
    let tmp = temp_sibling(zip_path, "tmp");
    let result = (|| -> io::Result<()> {
        let src_file = File::open(zip_path)?;
        let mut reader = ZipArchive::new(BufReader::new(src_file))
            .map_err(|e| io::Error::other(e.to_string()))?;
        let out_file = File::create(&tmp)?;
        let mut writer = ZipWriter::new(BufWriter::new(out_file));
        edit(&mut reader, &mut writer)?;
        let mut buf = writer
            .finish()
            .map_err(|e| io::Error::other(e.to_string()))?;
        buf.flush()?;
        buf.get_ref().sync_all()?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    let swap_res = swap_in_place(&tmp, zip_path);
    if swap_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    swap_res
}

fn matches_target(entry_norm: &str, targets: &[String]) -> bool {
    targets.iter().any(|target| {
        entry_norm == target
            || entry_norm
                .strip_prefix(target.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Deletes one or more files/folders (and all descendants of deleted folders) from a `.zip`.
pub fn delete_entries(
    zip_path: &Path,
    inner_paths: &[String],
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> io::Result<usize> {
    let targets: Vec<String> = inner_paths
        .iter()
        .map(|p| normalize_inner(p))
        .filter(|p| !p.is_empty())
        .collect();
    if targets.is_empty() {
        return Ok(0);
    }
    let mut removed = 0usize;
    rewrite_zip(zip_path, |reader, writer| {
        for i in 0..reader.len() {
            let entry = reader
                .by_index_raw(i)
                .map_err(|e| io::Error::other(e.to_string()))?;
            let norm = normalized_name(entry.name_raw(), decode_legacy);
            if matches_target(&norm, &targets) {
                removed += 1;
                continue;
            }
            writer
                .raw_copy_file(entry)
                .map_err(|e| io::Error::other(e.to_string()))?;
        }
        Ok(())
    })?;
    Ok(removed)
}

/// Creates a new empty folder entry inside `zip_path` (e.g. `src/new_folder`).
pub fn create_dir(
    zip_path: &Path,
    inner_dir: &str,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> io::Result<()> {
    let norm = normalize_inner(inner_dir);
    validate_inner_path(&norm)?;
    let dir_name = format!("{norm}/");
    rewrite_zip(zip_path, |reader, writer| {
        for i in 0..reader.len() {
            let entry = reader
                .by_index_raw(i)
                .map_err(|e| io::Error::other(e.to_string()))?;
            if normalized_name(entry.name_raw(), decode_legacy) == norm {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("already exists in archive: {norm}"),
                ));
            }
            writer
                .raw_copy_file(entry)
                .map_err(|e| io::Error::other(e.to_string()))?;
        }
        writer
            .add_directory(dir_name, SimpleFileOptions::default())
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(())
    })
}

/// Renames a file or folder (and all descendants) inside `zip_path`.
pub fn rename_entry(
    zip_path: &Path,
    old_inner: &str,
    new_name: &str,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> io::Result<String> {
    let out = rename_entries(
        zip_path,
        &[(old_inner.to_owned(), new_name.to_owned())],
        decode_legacy,
    )?;
    out.into_iter()
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty rename"))
}

/// Renames multiple files or folders inside `zip_path` in a single atomic rewrite.
///
/// Each pair is `(old_inner, new_file_name)`. Swaps (`a -> b`, `b -> a`) and chains are handled
/// cleanly in one pass because untouched and renamed entries are streamed into a fresh archive.
pub fn rename_entries(
    zip_path: &Path,
    pairs: &[(String, String)],
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> io::Result<Vec<String>> {
    if pairs.is_empty() {
        return Ok(Vec::new());
    }
    let mut plan: Vec<(String, String)> = Vec::with_capacity(pairs.len());
    let mut result_paths: Vec<String> = Vec::with_capacity(pairs.len());
    let mut seen_targets: HashSet<String> = HashSet::with_capacity(pairs.len());
    for (old_raw, new_name) in pairs {
        let old = normalize_inner(old_raw);
        if old.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid archive entry name",
            ));
        }
        validate_single_name(new_name)?;
        let new_inner = match old.rfind('/') {
            Some(cut) => format!("{}/{new_name}", &old[..cut]),
            None => new_name.clone(),
        };
        if !seen_targets.insert(new_inner.clone()) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("duplicate rename target in archive: {new_inner}"),
            ));
        }
        result_paths.push(new_inner.clone());
        if new_inner != old {
            plan.push((old, new_inner));
        }
    }
    if plan.is_empty() {
        return Ok(result_paths);
    }

    let source_prefixes: Vec<String> = plan.iter().map(|(old, _)| old.clone()).collect();
    let target_prefixes: Vec<String> = plan.iter().map(|(_, new_i)| new_i.clone()).collect();
    let mut matched = vec![false; plan.len()];

    rewrite_zip(zip_path, |reader, writer| {
        // Ensure no untouched entry collides with any planned destination.
        for i in 0..reader.len() {
            let entry = reader
                .by_index_raw(i)
                .map_err(|e| io::Error::other(e.to_string()))?;
            let norm = normalized_name(entry.name_raw(), decode_legacy);
            if !matches_target(&norm, &source_prefixes) && matches_target(&norm, &target_prefixes) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("already exists in archive: {norm}"),
                ));
            }
        }
        for i in 0..reader.len() {
            let entry = reader
                .by_index_raw(i)
                .map_err(|e| io::Error::other(e.to_string()))?;
            let is_dir = entry.is_dir();
            let norm = normalized_name(entry.name_raw(), decode_legacy);
            let mut renamed_to: Option<String> = None;
            for (idx, (old, new_inner)) in plan.iter().enumerate() {
                if norm == *old {
                    matched[idx] = true;
                    renamed_to = Some(if is_dir {
                        format!("{new_inner}/")
                    } else {
                        new_inner.clone()
                    });
                    break;
                }
                if let Some(rest) = norm
                    .strip_prefix(old.as_str())
                    .and_then(|r| r.strip_prefix('/'))
                {
                    matched[idx] = true;
                    renamed_to = Some(if is_dir {
                        format!("{new_inner}/{rest}/")
                    } else {
                        format!("{new_inner}/{rest}")
                    });
                    break;
                }
            }
            if let Some(target_name) = renamed_to {
                writer
                    .raw_copy_file_rename(entry, target_name)
                    .map_err(|e| io::Error::other(e.to_string()))?;
            } else {
                writer
                    .raw_copy_file(entry)
                    .map_err(|e| io::Error::other(e.to_string()))?;
            }
        }
        if let Some((idx, _)) = matched.iter().enumerate().find(|(_, hit)| !**hit) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("entry not found in archive: {}", plan[idx].0),
            ));
        }
        Ok(())
    })?;
    Ok(result_paths)
}

/// Adds local files and folders into `target_dir` inside `zip_path`, replacing any existing entry
/// with the same archive path.
pub fn add_local_entries(
    zip_path: &Path,
    target_dir: &str,
    sources: &[PathBuf],
    decode_legacy: &dyn Fn(&[u8]) -> String,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
) -> io::Result<Vec<String>> {
    let items: Vec<(PathBuf, Option<String>)> =
        sources.iter().cloned().map(|p| (p, None)).collect();
    add_local_entries_named(
        zip_path,
        target_dir,
        &items,
        decode_legacy,
        cancel,
        on_bytes,
    )
}

/// Like [`add_local_entries`], allowing each top-level source to be added under a custom name
/// (e.g. settled "Keep both" conflict rename).
pub fn add_local_entries_named(
    zip_path: &Path,
    target_dir: &str,
    sources: &[(PathBuf, Option<String>)],
    decode_legacy: &dyn Fn(&[u8]) -> String,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
) -> io::Result<Vec<String>> {
    let base_dir = normalize_inner(target_dir);
    let mut additions: Vec<(String, Option<PathBuf>)> = Vec::new();
    let mut top_added: Vec<String> = Vec::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    for (src, custom_name) in sources {
        if crate::path::same(src, zip_path) {
            continue;
        }
        let name = if let Some(custom) = custom_name {
            validate_single_name(custom)?;
            custom.clone()
        } else {
            let Some(n) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            n
        };
        let root_rel = if base_dir.is_empty() {
            name
        } else {
            format!("{base_dir}/{name}")
        };
        top_added.push(root_rel.clone());
        collect_local_tree(
            src,
            zip_path,
            &root_rel,
            0,
            &mut visited_dirs,
            &mut additions,
        )?;
    }
    if additions.is_empty() {
        return Ok(Vec::new());
    }
    let replace_set: HashSet<String> = additions.iter().map(|(rel, _)| rel.clone()).collect();
    rewrite_zip(zip_path, |reader, writer| {
        for i in 0..reader.len() {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            let entry = reader
                .by_index_raw(i)
                .map_err(|e| io::Error::other(e.to_string()))?;
            let norm = normalized_name(entry.name_raw(), decode_legacy);
            if replace_set.contains(&norm) {
                continue;
            }
            writer
                .raw_copy_file(entry)
                .map_err(|e| io::Error::other(e.to_string()))?;
        }
        let mut buf = vec![0u8; 64 * 1024];
        for (rel, disk_path) in &additions {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            match disk_path {
                None => {
                    writer
                        .add_directory(format!("{rel}/"), SimpleFileOptions::default())
                        .map_err(|e| io::Error::other(e.to_string()))?;
                }
                Some(path) => {
                    let meta = fs::metadata(path)?;
                    let opts = SimpleFileOptions::default()
                        .compression_method(CompressionMethod::Deflated)
                        .large_file(meta.len() >= u64::from(u32::MAX));
                    writer
                        .start_file(rel.as_str(), opts)
                        .map_err(|e| io::Error::other(e.to_string()))?;
                    let mut src = File::open(path)?;
                    loop {
                        if cancel.load(Ordering::Relaxed) {
                            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                        }
                        let n = src.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        writer.write_all(&buf[..n])?;
                        on_bytes(n as u64);
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok(top_added)
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn collect_local_tree(
    disk: &Path,
    zip_path: &Path,
    archive_rel: &str,
    depth: usize,
    visited_dirs: &mut HashSet<PathBuf>,
    out: &mut Vec<(String, Option<PathBuf>)>,
) -> io::Result<()> {
    if depth > MAX_COLLECT_DEPTH || crate::path::same(disk, zip_path) {
        return Ok(());
    }
    let meta = fs::symlink_metadata(disk)?;
    if is_reparse_or_symlink(&meta) {
        return Ok(());
    }
    if meta.is_dir() {
        if let Ok(canon) = fs::canonicalize(disk)
            && !visited_dirs.insert(canon)
        {
            return Ok(());
        }
        out.push((archive_rel.to_owned(), None));
        for entry in fs::read_dir(disk)? {
            let entry = entry?;
            let child_name = entry.file_name().to_string_lossy().into_owned();
            if child_name.is_empty()
                || child_name == "."
                || child_name == ".."
                || child_name.contains(['/', '\\', '\0'])
            {
                continue;
            }
            let child_rel = format!("{archive_rel}/{child_name}");
            collect_local_tree(
                &entry.path(),
                zip_path,
                &child_rel,
                depth + 1,
                visited_dirs,
                out,
            )?;
        }
    } else if meta.is_file() {
        out.push((archive_rel.to_owned(), Some(disk.to_path_buf())));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive_fs::ArchiveFs;
    use crate::archive_path::ArchivePath;
    use crate::fake::FakeFs;
    use crate::fs::Fs;
    use std::sync::Arc;

    #[test]
    fn adds_renames_creates_dir_and_deletes_in_zip_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("edit.zip");
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = ZipWriter::new(f);
            zw.start_file("keep.txt", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"keep-me").unwrap();
            zw.finish().unwrap();
        }
        let decode = |b: &[u8]| String::from_utf8_lossy(b).into_owned();

        // Add local file into `docs`
        let local_file = dir.path().join("note.txt");
        fs::write(&local_file, b"added-body").unwrap();
        let cancel = AtomicBool::new(false);
        let mut bytes = 0u64;
        let added = add_local_entries(
            &zip_path,
            "docs",
            &[local_file],
            &decode,
            &cancel,
            &mut |n| bytes += n,
        )
        .unwrap();
        assert_eq!(added, vec!["docs/note.txt"]);
        assert_eq!(bytes, 10);

        // Create empty directory
        create_dir(&zip_path, "empty_dir", &decode).unwrap();

        // Rename `docs` folder -> `notes` (must move child `docs/note.txt` -> `notes/note.txt`)
        let renamed = rename_entry(&zip_path, "docs", "notes", &decode).unwrap();
        assert_eq!(renamed, "notes");

        // Delete `keep.txt`
        let removed = delete_entries(&zip_path, &["keep.txt".into()], &decode).unwrap();
        assert_eq!(removed, 1);

        // Verify final contents through ArchiveFs
        let afs = ArchiveFs::new(FakeFs::new(), Arc::new(decode), dir.path().join("cache"));
        let note_path = ArchivePath::new(&zip_path, "notes/note.txt").to_path();
        assert_eq!(afs.read(&note_path, 1024).unwrap(), b"added-body");
        assert!(
            afs.stat(&ArchivePath::new(&zip_path, "keep.txt").to_path())
                .is_err()
        );
        assert!(
            afs.stat(&ArchivePath::new(&zip_path, "empty_dir").to_path())
                .unwrap()
                .is_dir_like()
        );
    }
}
