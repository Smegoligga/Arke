//! Virtual paths inside archive files (`.zip`, `.7z`, `.rar`, `.tar.*`).
//!
//! An archive location travels through Arke as an ordinary `PathBuf` using the `archive://`
//! scheme, e.g. `archive://C%3A%5CUsers%5Cme%5Cdocs.zip/src/ui`:
//!
//! - The host archive's path is percent-encoded so it contains no `/`, `\` or `:`, allowing
//!   [`Path::join`] and [`ArchivePath::from_path`] to split host vs. inner path purely by string
//!   parsing with **zero filesystem I/O** (safe on the UI thread).
//! - Navigating up from the archive root steps straight out to the archive's parent folder on disk.
//! - Breadcrumbs merge the host archive's real parent segments with the archive file name and
//!   inner subfolders (`C: › Users › me › docs.zip › src › ui`).

use std::fmt;
use std::path::{Component, Path, PathBuf};

use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};

use crate::archive::{ArchiveKind, archive_kind};

/// Scheme prefix in canonical form.
pub const SCHEME_PREFIX: &str = "archive://";

/// Characters encoded in the host archive path so the host segment never contains separators,
/// colons, query/fragment delimiters, or control characters.
const HOST_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b'%')
    .add(b'/')
    .add(b'\\')
    .add(b':')
    .add(b'?')
    .add(b'#');

/// A location inside a local archive file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ArchivePath {
    /// Path to the archive file on disk (e.g. `C:\Users\Admin\docs.zip`).
    pub archive: PathBuf,
    /// Relative folder or file path inside the archive (`/`-separated, no leading/trailing `/`;
    /// empty string means the archive root).
    pub inner: String,
}

/// Cheap O(1) prefix check: whether `path` uses the `archive://` scheme. Never touches disk.
#[must_use]
pub fn is_archive_path(path: &Path) -> bool {
    path.to_str().is_some_and(strip_scheme)
}

fn strip_scheme(s: &str) -> bool {
    split_scheme(s).is_some()
}

fn split_scheme(s: &str) -> Option<&str> {
    let prefix = s.get(..10)?;
    if prefix.eq_ignore_ascii_case("archive://") || prefix.eq_ignore_ascii_case(r"archive:\\") {
        Some(&s[10..])
    } else {
        None
    }
}

/// Normalizes an inner archive path into `/`-separated segments with `.` and `..` resolved.
/// Returns `(normalized, popped_above_root)` where `popped_above_root` counts any leading `..`
/// that stepped above the archive root.
fn normalize_inner_with_escape(raw: &str) -> (String, usize) {
    let mut parts: Vec<&str> = Vec::new();
    let mut escaped = 0usize;
    for part in raw.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    escaped += 1;
                }
            }
            name => parts.push(name),
        }
    }
    (parts.join("/"), escaped)
}

/// Normalizes an inner archive path into `/`-separated segments without escaping above root.
#[must_use]
pub fn normalize_inner(raw: &str) -> String {
    normalize_inner_with_escape(raw).0
}

impl ArchivePath {
    /// Root folder of the archive file at `archive`.
    #[must_use]
    pub fn root(archive: impl Into<PathBuf>) -> Self {
        Self {
            archive: archive.into(),
            inner: String::new(),
        }
    }

    /// A specific folder or file inside `archive`.
    #[must_use]
    pub fn new(archive: impl Into<PathBuf>, inner: &str) -> Self {
        Self {
            archive: archive.into(),
            inner: normalize_inner(inner),
        }
    }

    /// Parses an `archive://...` path (accepting `\` separators inserted by [`Path::join`]).
    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        let s = path.to_str()?;
        let rest = split_scheme(s)?;
        let (encoded_host, raw_inner) = match rest.find(['/', '\\']) {
            Some(sep) => (&rest[..sep], &rest[sep + 1..]),
            None => (rest, ""),
        };
        if encoded_host.is_empty() {
            return None;
        }
        let host = percent_decode_str(encoded_host).decode_utf8().ok()?;
        if host.is_empty() {
            return None;
        }
        Some(Self {
            archive: PathBuf::from(host.into_owned()),
            inner: normalize_inner(raw_inner),
        })
    }

    /// Syntactically parses a local path that points *inside* an archive file, such as
    /// `C:\Downloads\pack.zip\sub\file.txt`, into an [`ArchivePath`]. Returns `None` if no
    /// component before the last one has a supported archive extension.
    #[must_use]
    pub fn from_local_nested(path: &Path) -> Option<Self> {
        if is_archive_path(path) || crate::remote::is_remote(path) {
            return None;
        }
        let mut archive = PathBuf::new();
        let mut inner_parts: Vec<String> = Vec::new();
        let mut found = false;
        for comp in path.components() {
            if found {
                match comp {
                    Component::Normal(seg) => {
                        inner_parts.push(seg.to_string_lossy().into_owned());
                    }
                    Component::ParentDir => {
                        inner_parts.pop();
                    }
                    Component::CurDir | Component::Prefix(_) | Component::RootDir => {}
                }
            } else {
                archive.push(comp.as_os_str());
                if let Component::Normal(seg) = comp
                    && archive_kind(&seg.to_string_lossy()).is_some()
                {
                    found = true;
                }
            }
        }
        if !found || inner_parts.is_empty() {
            return None;
        }
        Some(Self {
            archive,
            inner: normalize_inner(&inner_parts.join("/")),
        })
    }

    /// Supported archive format of the host file, based on its extension.
    #[must_use]
    pub fn kind(&self) -> Option<ArchiveKind> {
        let name = self.archive.file_name()?.to_string_lossy();
        archive_kind(&name)
    }

    /// Whether in-place mutations (add/delete/rename/mkdir) are supported for this archive.
    /// Currently only non-split `.zip` archives are writable.
    #[must_use]
    pub fn is_writable(&self) -> bool {
        if self.kind() != Some(ArchiveKind::Zip) {
            return false;
        }
        self.archive
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| !n.to_ascii_lowercase().ends_with(".001"))
    }

    /// Whether this points to the archive's root directory.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.inner.is_empty()
    }

    /// Display name of the current level: the last inner segment, or the archive file name at root.
    #[must_use]
    pub fn name(&self) -> String {
        if !self.inner.is_empty()
            && let Some(last) = self.inner.rsplit('/').next()
            && !last.is_empty()
        {
            return last.to_owned();
        }
        self.archive.file_name().map_or_else(
            || self.archive.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    }

    /// Parent path: one level up inside the archive, or the host archive's real parent folder on
    /// disk when at the archive root.
    #[must_use]
    pub fn parent(&self) -> Option<PathBuf> {
        if self.inner.is_empty() {
            return crate::path::parent(&self.archive);
        }
        match self.inner.rfind('/') {
            Some(cut) => Some(
                Self {
                    archive: self.archive.clone(),
                    inner: self.inner[..cut].to_owned(),
                }
                .to_path(),
            ),
            None => Some(Self::root(self.archive.clone()).to_path()),
        }
    }

    /// Resolves a relative path inside the archive (`..` above root exits to the host folder).
    #[must_use]
    pub fn resolve_relative(&self, rel: &str) -> PathBuf {
        let combined = if self.inner.is_empty() {
            rel.to_owned()
        } else {
            format!("{}/{rel}", self.inner)
        };
        let (norm, escaped) = normalize_inner_with_escape(&combined);
        if escaped == 0 {
            return Self {
                archive: self.archive.clone(),
                inner: norm,
            }
            .to_path();
        }
        // First escape steps out of the archive to its host folder; further `..` climb from there.
        let mut out = crate::path::parent(&self.archive).unwrap_or_else(|| self.archive.clone());
        for _ in 1..escaped {
            if let Some(p) = crate::path::parent(&out) {
                out = p;
            }
        }
        if !norm.is_empty() {
            for seg in norm.split('/') {
                out.push(seg);
            }
        }
        out
    }

    /// Joins a child name or relative path inside this archive.
    #[must_use]
    pub fn join(&self, rel: &str) -> Self {
        let combined = if self.inner.is_empty() {
            rel.to_owned()
        } else {
            format!("{}/{rel}", self.inner)
        };
        Self {
            archive: self.archive.clone(),
            inner: normalize_inner(&combined),
        }
    }

    /// Canonical `PathBuf` (`archive://<encoded-host>[/<inner>]`).
    #[must_use]
    pub fn to_path(&self) -> PathBuf {
        PathBuf::from(self.to_string())
    }

    /// Human-readable display path for the path bar edit box and Copy Path:
    /// `C:\Downloads\pack.zip` or `C:\Downloads\pack.zip\src\ui`.
    #[must_use]
    pub fn display_string(&self) -> String {
        if self.inner.is_empty() {
            return self.archive.display().to_string();
        }
        let sep = if cfg!(windows) { '\\' } else { '/' };
        let inner = if cfg!(windows) {
            self.inner.replace('/', "\\")
        } else {
            self.inner.clone()
        };
        format!("{}{sep}{inner}", self.archive.display())
    }

    /// Normalized comparison key: uses [`crate::path::key`] for the host archive so case/slash
    /// spelling of the host matches on Windows, while keeping exact case inside the archive.
    #[must_use]
    pub fn key(&self) -> String {
        let host_key = crate::path::key(&self.archive);
        let encoded = utf8_percent_encode(&host_key, HOST_ENCODE_SET);
        if self.inner.is_empty() {
            format!("{SCHEME_PREFIX}{encoded}")
        } else {
            format!("{SCHEME_PREFIX}{encoded}/{}", self.inner)
        }
    }

    /// Breadcrumbs: host archive's real ancestor folders, then the archive itself (pointing to
    /// its virtual root), then each inner folder.
    #[must_use]
    pub fn breadcrumbs(&self) -> Vec<(String, PathBuf)> {
        let mut out = crate::path::breadcrumbs(&self.archive);
        let root_path = Self::root(self.archive.clone()).to_path();
        if let Some(last) = out.last_mut() {
            last.1 = root_path;
        } else {
            out.push((self.name(), root_path));
        }
        if !self.inner.is_empty() {
            let mut acc = String::new();
            for part in self.inner.split('/') {
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(part);
                out.push((
                    part.to_owned(),
                    Self {
                        archive: self.archive.clone(),
                        inner: acc.clone(),
                    }
                    .to_path(),
                ));
            }
        }
        out
    }
}

impl fmt::Display for ArchivePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let host_str = self.archive.to_string_lossy();
        let encoded = utf8_percent_encode(&host_str, HOST_ENCODE_SET);
        if self.inner.is_empty() {
            write!(f, "{SCHEME_PREFIX}{encoded}")
        } else {
            write!(f, "{SCHEME_PREFIX}{encoded}/{}", self.inner)
        }
    }
}

/// Canonicalizes an `archive://` path; non-archive paths pass through unchanged.
#[must_use]
pub fn canonical(path: PathBuf) -> PathBuf {
    match ArchivePath::from_path(&path) {
        Some(ap) => ap.to_path(),
        None => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_windows_and_unicode_paths() {
        let host = PathBuf::from(r"C:\Users\Admin\My Docs\Báo cáo (1)!.zip");
        let root = ArchivePath::root(&host);
        let root_path = root.to_path();
        assert!(is_archive_path(&root_path));
        assert_eq!(ArchivePath::from_path(&root_path), Some(root.clone()));

        let joined = root_path.join("src").join("ui");
        let parsed = ArchivePath::from_path(&joined).unwrap();
        assert_eq!(parsed.archive, host);
        assert_eq!(parsed.inner, "src/ui");
        assert_eq!(parsed.name(), "ui");
        assert_eq!(
            parsed.parent(),
            Some(ArchivePath::new(&host, "src").to_path())
        );
        assert_eq!(
            ArchivePath::new(&host, "src").parent(),
            Some(root.to_path())
        );
        if cfg!(windows) {
            assert_eq!(
                root.parent(),
                Some(PathBuf::from(r"C:\Users\Admin\My Docs"))
            );
        }
    }

    #[test]
    fn parses_local_nested_archive_paths() {
        if cfg!(windows) {
            let nested = Path::new(r"C:\Downloads\pack.zip\docs\readme.txt");
            let ap = ArchivePath::from_local_nested(nested).unwrap();
            assert_eq!(ap.archive, PathBuf::from(r"C:\Downloads\pack.zip"));
            assert_eq!(ap.inner, "docs/readme.txt");
            assert_eq!(ap.kind(), Some(ArchiveKind::Zip));
            assert!(ap.is_writable());

            // Archive itself (no inner path) is NOT nested.
            assert!(ArchivePath::from_local_nested(Path::new(r"C:\Downloads\pack.zip")).is_none());
            assert!(
                ArchivePath::from_local_nested(Path::new(r"C:\Downloads\plain\file.txt")).is_none()
            );
        } else {
            let nested = Path::new("/tmp/Downloads/pack.zip/docs/readme.txt");
            let ap = ArchivePath::from_local_nested(nested).unwrap();
            assert_eq!(ap.archive, PathBuf::from("/tmp/Downloads/pack.zip"));
            assert_eq!(ap.inner, "docs/readme.txt");
            assert_eq!(ap.kind(), Some(ArchiveKind::Zip));
            assert!(ap.is_writable());

            assert!(ArchivePath::from_local_nested(Path::new("/tmp/Downloads/pack.zip")).is_none());
            assert!(
                ArchivePath::from_local_nested(Path::new("/tmp/Downloads/plain/file.txt"))
                    .is_none()
            );
        }
    }

    #[test]
    fn breadcrumbs_connect_host_folder_to_inner_segments() {
        if !cfg!(windows) {
            return;
        }
        let ap = ArchivePath::new(r"C:\Work\bundle.7z", "assets/icons");
        let crumbs = ap.breadcrumbs();
        let labels: Vec<&str> = crumbs.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, ["C:", "Work", "bundle.7z", "assets", "icons"]);
        assert_eq!(crumbs[1].1, PathBuf::from(r"C:\Work"));
        assert_eq!(
            crumbs[2].1,
            ArchivePath::root(r"C:\Work\bundle.7z").to_path()
        );
        assert_eq!(
            crumbs[4].1,
            ArchivePath::new(r"C:\Work\bundle.7z", "assets/icons").to_path()
        );
    }

    #[test]
    fn resolve_relative_escapes_cleanly_to_host_parent() {
        if !cfg!(windows) {
            return;
        }
        let ap = ArchivePath::new(r"C:\Work\bundle.zip", "a/b");
        assert_eq!(
            ap.resolve_relative(".."),
            ArchivePath::new(r"C:\Work\bundle.zip", "a").to_path()
        );
        assert_eq!(ap.resolve_relative("../../.."), PathBuf::from(r"C:\Work"));
        assert_eq!(ap.resolve_relative("../../../.."), PathBuf::from(r"C:\"));
    }

    #[test]
    fn split_zip_is_read_only() {
        let split = ArchivePath::root(r"C:\Work\part.zip.001");
        assert_eq!(split.kind(), Some(ArchiveKind::Zip));
        assert!(!split.is_writable());
        let rar = ArchivePath::root(r"C:\Work\data.rar");
        assert!(!rar.is_writable());
    }
}
