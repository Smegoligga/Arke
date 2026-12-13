//! Per-user (`HKCU`) COM registration for `arke_dialog.dll` (`CLSID_FileOpenDialog` and
//! `CLSID_FileSaveDialog`).
//!
//! No administrator privileges are required. Elevated processes ignore per-user COM registrations
//! and keep Windows' own dialog, as do 32-bit processes (`WOW6432Node` is untouched).
//!
//! Every registry read and write goes through [`arke_core::folder_handler::Registry`]
//! ([`UserRegistry`] in production, double-locked to `HKCU\Software\Classes`, and
//! [`arke_core::folder_handler::MemoryRegistry`] in unit tests so tests never touch the real
//! Windows registry).
//!
//! Before registering, `arke_dialog.dll` is staged into `%LOCALAPPDATA%\Arke\dialog\` alongside an
//! `arke-exe.txt` sidecar naming the current `arke.exe`. Staging keeps the DLL beside `arke.exe`
//! unlocked for updates and rebuilds; if an existing staged DLL is currently loaded by another app,
//! it is renamed out of the way (Windows permits renaming a loaded DLL) and cleaned up later.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use arke_core::folder_handler::{Error as RegError, RegValue, Registry};

use super::registry::UserRegistry;

/// Standard per-user COM classes root under `HKEY_CURRENT_USER`.
pub const CLASSES: &str = arke_core::folder_handler::CLASSES;

/// File name of Arke's COM dialog proxy DLL.
pub const DLL_NAME: &str = "arke_dialog.dll";

/// Sidecar file next to a staged copy of [`DLL_NAME`] containing the path to `arke.exe`.
pub const SIDECAR_NAME: &str = "arke-exe.txt";

/// File name of the per-app exclusion list under `%LOCALAPPDATA%\Arke\`.
pub const WINDOWS_APPS_FILE: &str = "dialog-windows-apps.txt";

/// File name of the diagnostic log written by `arke_dialog.dll` under `%LOCALAPPDATA%\Arke\`.
pub const DIALOG_LOG_FILE: &str = "dialog.log";

/// Windows `CLSID_FileOpenDialog` and `CLSID_FileSaveDialog`.
const CLSIDS: [(&str, &str); 2] = [
    ("FileOpenDialog", "{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}"),
    ("FileSaveDialog", "{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}"),
];

fn server_key(classes_root: &str, clsid: &str) -> String {
    format!(r"{classes_root}\CLSID\{clsid}\InprocServer32")
}

fn clsid_key(classes_root: &str, clsid: &str) -> String {
    format!(r"{classes_root}\CLSID\{clsid}")
}

fn reg_io(err: RegError) -> std::io::Error {
    std::io::Error::other(err.to_string())
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_owned()
    };
    norm(a).eq_ignore_ascii_case(&norm(b))
}

fn registered_in(reg: &dyn Registry, classes_root: &str, clsid: &str) -> Option<String> {
    reg.read(&server_key(classes_root, clsid), "")
        .ok()
        .flatten()
        .and_then(|v| v.as_sz())
}

fn is_ours(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(DLL_NAME))
}

/// Registers both `FileOpenDialog` and `FileSaveDialog` under `classes_root` in `reg`.
pub fn enable_in(reg: &dyn Registry, dll: &Path, classes_root: &str) -> std::io::Result<()> {
    if !dll.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} not found", dll.display()),
        ));
    }
    let dll_text = dll.to_string_lossy();
    let dll_val = RegValue::sz(&dll_text);
    let model_val = RegValue::sz("Apartment");
    for (_, clsid) in CLSIDS {
        let key = server_key(classes_root, clsid);
        reg.write(&key, "", &dll_val).map_err(reg_io)?;
        reg.write(&key, "ThreadingModel", &model_val)
            .map_err(reg_io)?;
    }
    Ok(())
}

/// Registers both `FileOpenDialog` and `FileSaveDialog` under `HKCU\{classes_root}` pointing to
/// `dll`.
pub fn enable(dll: &Path, classes_root: &str) -> std::io::Result<()> {
    enable_in(&UserRegistry, dll, classes_root)
}

/// Removes Arke's registrations under `classes_root` in `reg`; third-party registrations stay
/// untouched.
pub fn disable_in(reg: &dyn Registry, classes_root: &str) -> std::io::Result<()> {
    for (_, clsid) in CLSIDS {
        if registered_in(reg, classes_root, clsid).is_some_and(|p| is_ours(&p)) {
            let srv = server_key(classes_root, clsid);
            reg.delete_value(&srv, "").map_err(reg_io)?;
            reg.delete_value(&srv, "ThreadingModel").map_err(reg_io)?;
            let _ = reg.delete_key_if_empty(&srv).map_err(reg_io)?;
            let _ = reg
                .delete_key_if_empty(&clsid_key(classes_root, clsid))
                .map_err(reg_io)?;
        }
    }
    Ok(())
}

/// Removes Arke's registrations under `HKCU\{classes_root}`; any third-party registration stays
/// untouched.
pub fn disable(classes_root: &str) -> std::io::Result<()> {
    disable_in(&UserRegistry, classes_root)
}

/// Currently registered DLL paths for the two dialog classes (ours or another app's) in `reg`.
pub fn registered_paths_in(reg: &dyn Registry, classes_root: &str) -> Vec<String> {
    CLSIDS
        .iter()
        .filter_map(|(_, clsid)| registered_in(reg, classes_root, clsid))
        .collect()
}

/// Currently registered DLL paths for the two dialog classes (ours or another app's).
pub fn registered_paths(classes_root: &str) -> Vec<String> {
    registered_paths_in(&UserRegistry, classes_root)
}

/// Whether both dialog classes in `reg` are registered to Arke's DLL.
pub fn is_enabled_in(reg: &dyn Registry, classes_root: &str) -> bool {
    CLSIDS
        .iter()
        .all(|(_, clsid)| registered_in(reg, classes_root, clsid).is_some_and(|p| is_ours(&p)))
}

/// Whether both dialog classes are registered to Arke's DLL.
pub fn is_enabled(classes_root: &str) -> bool {
    is_enabled_in(&UserRegistry, classes_root)
}

/// Whether either dialog class in `reg` is registered to Arke's DLL.
pub fn any_ours_in(reg: &dyn Registry, classes_root: &str) -> bool {
    CLSIDS
        .iter()
        .any(|(_, clsid)| registered_in(reg, classes_root, clsid).is_some_and(|p| is_ours(&p)))
}

/// Whether either dialog class is registered to Arke's DLL.
pub fn any_ours(classes_root: &str) -> bool {
    any_ours_in(&UserRegistry, classes_root)
}

/// Removes Arke's registration in `reg` if the registered DLL path no longer exists on disk.
pub fn drop_dangling_in(reg: &dyn Registry, classes_root: &str) -> bool {
    let dangling = CLSIDS.iter().any(|(_, clsid)| {
        registered_in(reg, classes_root, clsid)
            .is_some_and(|p| is_ours(&p) && !Path::new(&p).is_file())
    });
    dangling && disable_in(reg, classes_root).is_ok()
}

/// Removes Arke's registration if the registered DLL path no longer exists on disk, preventing
/// broken dialogs across other apps. Returns `true` when a dangling entry was removed.
pub fn drop_dangling(classes_root: &str) -> bool {
    drop_dangling_in(&UserRegistry, classes_root)
}

/// Updates an existing registration in `reg` when `dll` moved or was staged to a new path.
pub fn point_to_in(reg: &dyn Registry, dll: &Path, classes_root: &str) -> bool {
    let dll_text = dll.to_string_lossy();
    let differs = CLSIDS.iter().any(|(_, clsid)| {
        registered_in(reg, classes_root, clsid).is_none_or(|p| !p.eq_ignore_ascii_case(&dll_text))
    });
    is_enabled_in(reg, classes_root) && differs && enable_in(reg, dll, classes_root).is_ok()
}

/// Updates an existing registration when `dll` moved or was staged to a new path.
pub fn point_to(dll: &Path, classes_root: &str) -> bool {
    point_to_in(&UserRegistry, dll, classes_root)
}

/// Heals a stale registration in `reg` whose old DLL path disappeared when `dll` exists.
pub fn heal_in(reg: &dyn Registry, dll: &Path, classes_root: &str) -> bool {
    let dll_text = dll.to_string_lossy();
    let stale = CLSIDS.iter().any(|(_, clsid)| {
        registered_in(reg, classes_root, clsid).is_some_and(|p| {
            is_ours(&p) && !p.eq_ignore_ascii_case(&dll_text) && !Path::new(&p).is_file()
        })
    });
    stale && dll.is_file() && enable_in(reg, dll, classes_root).is_ok()
}

/// Heals a stale registration whose old DLL path disappeared when `dll` exists.
pub fn heal(dll: &Path, classes_root: &str) -> bool {
    heal_in(&UserRegistry, dll, classes_root)
}

/// Whether the current COM dialog registration in `reg` routes to `exe` (either via a DLL sitting
/// next to `exe` or via `arke-exe.txt` beside the staged DLL).
pub fn handled_by_this_exe_in(reg: &dyn Registry, classes_root: &str, exe: &Path) -> bool {
    CLSIDS.iter().any(|(_, clsid)| {
        let Some(dll_text) = registered_in(reg, classes_root, clsid) else {
            return false;
        };
        if !is_ours(&dll_text) {
            return false;
        }
        let dll = Path::new(&dll_text);
        let Some(dir) = dll.parent() else {
            return false;
        };
        if exe.parent().is_some_and(|exe_dir| same_path(dir, exe_dir)) {
            return true;
        }
        std::fs::read_to_string(dir.join(SIDECAR_NAME))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .is_some_and(|target| same_path(Path::new(&target), exe))
    })
}

/// Whether Windows' per-user Open/Save COM registration currently points to `exe`.
pub fn handled_by_this_exe(exe: &Path) -> bool {
    handled_by_this_exe_in(&UserRegistry, CLASSES, exe)
}

/// Read-only description of the two dialog CLSID registrations for "Report a problem".
pub fn describe_registration_in(reg: &dyn Registry, classes_root: &str) -> Vec<String> {
    CLSIDS
        .iter()
        .map(
            |(label, clsid)| match registered_in(reg, classes_root, clsid) {
                Some(path) => format!("- dialog {label}: {path}"),
                None => format!("- dialog {label}: Windows default"),
            },
        )
        .collect()
}

/// Read-only description of the current per-user Open/Save COM registration (background thread).
pub fn describe_registration() -> Vec<String> {
    describe_registration_in(&UserRegistry, CLASSES)
}

/// Removes stale `arke_dialog.old.*.dll` and interrupted `arke_dialog.new.*.dll` copies left
/// behind by live upgrades once unlocked.
fn sweep_old_copies(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let text = name.to_string_lossy();
        if (text.starts_with("arke_dialog.old.") || text.starts_with("arke_dialog.new."))
            && text.ends_with(".dll")
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Whether `dst` already holds exact `bytes`.
fn same_bytes(bytes: &[u8], dst: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(dst) else {
        return false;
    };
    meta.len() == bytes.len() as u64 && std::fs::read(dst).ok().as_deref() == Some(bytes)
}

/// Stages `arke_dialog.dll` from raw `bytes` into `stage_dir` and writes `arke-exe.txt`.
///
/// Writes to a temporary sibling file first and swaps it into place atomically; if an existing
/// staged DLL is loaded by another process, it is renamed to `arke_dialog.old.*.dll` first (which
/// Windows permits on loaded modules) so the new copy takes its place cleanly.
pub fn stage_bytes(bytes: &[u8], exe: &Path, stage_dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(stage_dir)?;
    sweep_old_copies(stage_dir);
    let dst = stage_dir.join(DLL_NAME);
    if !same_bytes(bytes, &dst) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let pid = std::process::id();
        let tmp = stage_dir.join(format!("arke_dialog.new.{pid}.{stamp}.dll"));
        std::fs::write(&tmp, bytes)?;
        if dst.exists() {
            let backup = stage_dir.join(format!("arke_dialog.old.{pid}.{stamp}.dll"));
            // Ignore rename failure if the file vanished; rename below reports any real error.
            let _ = std::fs::rename(&dst, &backup);
        }
        if let Err(err) = std::fs::rename(&tmp, &dst) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
    }
    let sidecar = stage_dir.join(SIDECAR_NAME);
    let exe_line = format!("{}\n", exe.display());
    if std::fs::read_to_string(&sidecar).ok().as_deref() != Some(exe_line.as_str()) {
        std::fs::write(&sidecar, exe_line)?;
    }
    Ok(dst)
}

/// Copies `arke_dialog.dll` from beside `exe` into `stage_dir` and writes `arke-exe.txt`.
pub fn stage_dll(exe: &Path, stage_dir: &Path) -> std::io::Result<PathBuf> {
    let src = exe
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "exe has no parent"))?
        .join(DLL_NAME);
    if !src.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} not found next to {}", DLL_NAME, exe.display()),
        ));
    }
    let bytes = std::fs::read(&src)?;
    stage_bytes(&bytes, exe, stage_dir)
}

/// Path to `arke_dialog.dll` next to the running `arke.exe`, if present.
pub fn bundled_dll() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dll = exe.parent()?.join(DLL_NAME);
    dll.is_file().then_some(dll)
}

/// Whether `arke_dialog.dll` is present next to the running `arke.exe` (cached once per process
/// so Settings `render()` never performs filesystem syscalls).
pub fn dll_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| bundled_dll().is_some())
}

/// Default staging folder `%LOCALAPPDATA%\Arke\dialog`.
pub fn stage_dir() -> Option<PathBuf> {
    crate::paths::local_dir().map(|dir| dir.join("dialog"))
}

/// Path to `%LOCALAPPDATA%\Arke\dialog-windows-apps.txt` through [`crate::paths::local_dir`]
/// (or `ARKE_DIALOG_DIR` in tests).
pub fn windows_apps_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("ARKE_DIALOG_DIR") {
        return Some(PathBuf::from(dir).join(WINDOWS_APPS_FILE));
    }
    crate::paths::local_dir().map(|dir| dir.join(WINDOWS_APPS_FILE))
}

/// Path to `%LOCALAPPDATA%\Arke\dialog.log` through [`crate::paths::local_dir`].
pub fn dialog_log_path() -> Option<PathBuf> {
    crate::paths::local_dir().map(|dir| dir.join(DIALOG_LOG_FILE))
}

/// Whether modifying the per-user dialog registration is permitted in this environment.
pub fn registration_allowed() -> bool {
    std::env::var_os("ARKE_NO_FOLDER_HANDLER").is_none()
        && std::env::var_os("ARKE_UNINSTALL_SANDBOX").is_none()
        && !crate::paths::is_portable()
}

/// Stages `arke_dialog.dll` from `embedded` bytes when present, otherwise from a sibling DLL
/// sitting next to `exe`. Preferring `embedded` guarantees an auto-updated `arke.exe` never keeps
/// staging a stale sibling DLL left over from an older installer.
fn stage_for_exe(
    exe: &Path,
    embedded: Option<&[u8]>,
    stage: Option<&Path>,
) -> std::io::Result<PathBuf> {
    if let Some(bytes) = embedded {
        let dir = stage.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "cannot stage embedded arke_dialog.dll: LOCALAPPDATA unavailable",
            )
        })?;
        return stage_bytes(bytes, exe, dir);
    }
    if let Some(dir) = stage {
        stage_dll(exe, dir)
    } else {
        let sibling = exe
            .parent()
            .map(|dir| dir.join(DLL_NAME))
            .filter(|p| p.is_file());
        sibling.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{DLL_NAME} not found"),
            )
        })
    }
}

/// Synchronizes Windows' per-user Open/Save COM registration with `wanted`, preferring `embedded`
/// DLL bytes over a sibling file when supplied.
pub fn sync_with_embedded(wanted: bool, embedded: Option<&[u8]>) -> std::io::Result<()> {
    if !registration_allowed() {
        return Ok(());
    }
    if !wanted {
        disable(CLASSES)?;
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let stage = stage_dir();
    let staged = stage_for_exe(&exe, embedded, stage.as_deref())?;
    enable(&staged, CLASSES)
}

/// Synchronizes Windows' per-user Open/Save COM registration with `wanted`.
///
/// When `wanted` is `true`, stages `arke_dialog.dll` from next to `arke.exe` and registers both
/// CLSIDs. When `wanted` is `false`, removes Arke's registrations (if any).
pub fn sync(wanted: bool) -> std::io::Result<()> {
    sync_with_embedded(wanted, None)
}

/// Startup health check using optional `embedded` DLL bytes: removes dangling registration when
/// off; stages/updates the DLL and heals COM registration when on.
pub fn startup_check_with_embedded(wanted: bool, embedded: Option<&[u8]>) {
    if !registration_allowed() {
        return;
    }
    if wanted {
        if let Err(err) = sync_with_embedded(true, embedded) {
            log::warn!("dialog proxy: cannot register {DLL_NAME}: {err}");
            if drop_dangling(CLASSES) {
                log::warn!("dialog proxy: removed dangling COM registration");
            }
        }
    } else if drop_dangling(CLASSES) {
        log::info!("dialog proxy: removed dangling COM registration");
    }
}

/// Startup health check: when the feature is off, removes any dangling registration; when on,
/// heals or updates the staged DLL and registration.
pub fn startup_check(wanted: bool) {
    startup_check_with_embedded(wanted, None);
}

/// Unregisters Arke from `HKCU\Software\Classes\CLSID` unconditionally (used by `--restore-dialogs`
/// and `--uninstall`). Skipped under `ARKE_NO_FOLDER_HANDLER` or `ARKE_UNINSTALL_SANDBOX`.
pub fn restore_default() -> std::io::Result<()> {
    if std::env::var_os("ARKE_NO_FOLDER_HANDLER").is_some()
        || std::env::var_os("ARKE_UNINSTALL_SANDBOX").is_some()
    {
        return Ok(());
    }
    disable(CLASSES)
}

#[cfg(test)]
mod tests {
    use arke_core::folder_handler::MemoryRegistry;

    use super::*;

    #[test]
    fn enable_disable_heal_ownership_and_stage_in_memory_registry() {
        let reg = MemoryRegistry::default();
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("arke.exe");
        let other_exe = tmp.path().join("other").join("arke.exe");
        let bundled = tmp.path().join(DLL_NAME);
        std::fs::write(&exe, b"exe").unwrap();
        std::fs::create_dir_all(other_exe.parent().unwrap()).unwrap();
        std::fs::write(&other_exe, b"other").unwrap();
        std::fs::write(&bundled, b"dll-v1").unwrap();

        let stage = tmp.path().join("stage");
        let staged = stage_dll(&exe, &stage).unwrap();
        assert!(staged.is_file());
        assert_eq!(
            std::fs::read_to_string(stage.join(SIDECAR_NAME))
                .unwrap()
                .trim(),
            exe.to_string_lossy()
        );

        assert!(!is_enabled_in(&reg, CLASSES));
        assert!(!handled_by_this_exe_in(&reg, CLASSES, &exe));
        enable_in(&reg, &staged, CLASSES).unwrap();
        assert!(is_enabled_in(&reg, CLASSES));
        assert!(any_ours_in(&reg, CLASSES));
        assert!(handled_by_this_exe_in(&reg, CLASSES, &exe));
        assert!(!handled_by_this_exe_in(&reg, CLASSES, &other_exe));

        let desc = describe_registration_in(&reg, CLASSES);
        assert_eq!(desc.len(), 2);
        assert!(desc[0].contains("FileOpenDialog") && desc[0].contains(DLL_NAME));

        // Update DLL content: staging replaces it cleanly.
        std::fs::write(&bundled, b"dll-v2-longer").unwrap();
        let staged2 = stage_dll(&exe, &stage).unwrap();
        assert_eq!(std::fs::read(&staged2).unwrap(), b"dll-v2-longer");

        // Moved DLL: heal updates registration.
        let moved = tmp.path().join("moved").join(DLL_NAME);
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&staged, &moved).unwrap();
        assert!(heal_in(&reg, &moved, CLASSES));
        assert_eq!(
            registered_in(&reg, CLASSES, CLSIDS[0].1).as_deref(),
            Some(moved.to_string_lossy().as_ref())
        );
        assert!(!heal_in(&reg, &moved, CLASSES));

        // Vanished DLL: drop_dangling cleans it up.
        assert!(!drop_dangling_in(&reg, CLASSES));
        std::fs::remove_file(&moved).unwrap();
        assert!(drop_dangling_in(&reg, CLASSES));
        assert!(!any_ours_in(&reg, CLASSES));
        assert!(registered_paths_in(&reg, CLASSES).is_empty());

        // Third-party registration is left untouched by disable.
        reg.write(
            &server_key(CLASSES, CLSIDS[0].1),
            "",
            &RegValue::sz(r"C:\Other\custom.dll"),
        )
        .unwrap();
        disable_in(&reg, CLASSES).unwrap();
        assert_eq!(
            registered_in(&reg, CLASSES, CLSIDS[0].1).as_deref(),
            Some(r"C:\Other\custom.dll")
        );
    }

    #[test]
    fn embedded_bytes_override_stale_sibling_and_sweep_leftovers() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("arke.exe");
        let stale_sibling = tmp.path().join(DLL_NAME);
        let stage = tmp.path().join("stage");
        std::fs::write(&exe, b"exe").unwrap();
        std::fs::write(&stale_sibling, b"stale-installer-dll").unwrap();
        std::fs::create_dir_all(&stage).unwrap();
        let leftover_old = stage.join("arke_dialog.old.1.0.dll");
        let leftover_new = stage.join("arke_dialog.new.1.0.dll");
        std::fs::write(&leftover_old, b"old").unwrap();
        std::fs::write(&leftover_new, b"partial").unwrap();

        let staged = stage_for_exe(&exe, Some(b"embedded-v2"), Some(&stage)).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"embedded-v2");
        assert!(!leftover_old.exists());
        assert!(!leftover_new.exists());

        // Subsequent update rotates the previous staged DLL out of the way and swaps atomically.
        let staged2 = stage_for_exe(&exe, Some(b"embedded-v3-newer"), Some(&stage)).unwrap();
        assert_eq!(std::fs::read(&staged2).unwrap(), b"embedded-v3-newer");
        let backups: Vec<_> = std::fs::read_dir(&stage)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("arke_dialog.old.")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(backups[0].path()).unwrap(), b"embedded-v2");

        // Next stage call sweeps the unlocked backup cleanly.
        let _ = stage_for_exe(&exe, Some(b"embedded-v3-newer"), Some(&stage)).unwrap();
        assert!(!backups[0].path().exists());
    }
}
