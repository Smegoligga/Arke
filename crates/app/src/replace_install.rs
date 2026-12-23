//! Fork satellite module (Windows): a copy of Arke started from another place offers to take the
//! installed one's place, and the shortcuts of an Arke that is gone are pointed at this one.
//!
//! The installer replaces what it installed before by itself (`installer/arke.iss`, the same
//! `AppId`). A downloaded `arke.exe` started by hand would leave the installed one beside it, and
//! with that one in the background it wouldn't even get a window of its own. So a plain start
//! (no arguments) of a copy that isn't the installed one asks first ([`offer`]), before anything
//! else runs, and once per build and place: a "No" is remembered.
//!
//! On "Yes" the installed Arke quits and this program file takes the place of its own, as an
//! update of a portable copy does (`update::replace`, rolled back when it fails). Nothing is
//! uninstalled, so nothing is lost: the settings in `%APPDATA%\Arke`, "Open folders in Arke", the
//! Start menu and taskbar shortcuts and the entry in Settings > Apps all name a path that stays.
//! For an install for all users only the swap runs as administrator ([`REPLACE_ARG`]), and only
//! into the folder Windows lists for it.
//!
//! Left alone: portable mode (it keeps its own settings), copies of a package manager, a debug
//! build, and an installed Arke newer than this one.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rust_i18n::t;

use crate::instance::{Quit, same_file};
use crate::update::{self, Version};

/// `arke --replace-installed <arke.exe>`: the swap alone, run as administrator by [`replace`].
const REPLACE_ARG: &str = "--replace-installed";
/// `arke --repair-shortcuts`: [`repair_shortcuts`] and nothing else, for the installer.
const REPAIR_ARG: &str = "--repair-shortcuts";
/// In Arke's local folder: which offers were answered, one [`offer_key`] a line.
const ANSWERED_FILE: &str = "replace-answered.txt";
/// The answers kept; older ones go.
const ANSWERS_KEPT: usize = 50;

/// An Arke on this PC that this copy could replace.
struct Installed {
    exe: PathBuf,
    /// The version Windows lists for it; none for one that was only copied there.
    version: Option<String>,
    /// Installed for all users: its folder takes an administrator.
    all_users: bool,
}

/// What runs instead of Arke: the one-shot commands above, or, for a plain start, the installed
/// Arke this copy just replaced ([`offer`]). `None` when this copy goes on.
pub(crate) fn run_first(args: &[String]) -> Option<std::process::ExitCode> {
    if args.len() > 1 {
        return run_helper(args);
    }
    offer().then_some(std::process::ExitCode::SUCCESS)
}

/// The one-shot commands above; `None` for any other command line.
fn run_helper(args: &[String]) -> Option<std::process::ExitCode> {
    let ok = match args.get(1).map(String::as_str)? {
        REPAIR_ARG => {
            !crate::paths::is_portable()
                && crate::platform::windows::repair_pinned_shortcuts().is_ok()
        }
        REPLACE_ARG => replace_elevated(Path::new(args.get(2)?)),
        _ => return None,
    };
    Some(if ok {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    })
}

/// Points the user's pins and Start menu shortcut that start an Arke that is gone at this one, on
/// a thread of its own. Not in portable mode, which changes nothing on the PC, nor in a debug
/// build, which isn't the Arke anyone pinned.
pub(crate) fn repair_shortcuts() {
    if cfg!(debug_assertions) || crate::paths::is_portable() {
        return;
    }
    crate::explorer::spawn_thread("taskbar-pins-repair", || {
        if let Err(err) = crate::platform::windows::repair_pinned_shortcuts() {
            log::warn!("taskbar pins not checked: {err}");
        }
    });
}

/// Asks to replace the installed Arke with this copy, if there is one to replace and it wasn't
/// asked before. Returns whether it was replaced and started: this copy then only has to exit.
/// Before any window, on the main thread; it shows Windows' own message box.
fn offer() -> bool {
    if cfg!(debug_assertions)
        || update::installed_by_setup()
        || crate::paths::is_portable()
        || update::package_manager().is_some()
    {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(installed) = installed(&exe) else {
        return false;
    };
    if !takes_over(crate::build_info::VERSION, installed.version.as_deref()) {
        return false;
    }
    let Some(key) = offer_key(&exe, &installed.exe) else {
        return false;
    };
    // Remembered before it is asked: a second start meanwhile, or a "No" by closing the box,
    // doesn't ask again. When it can't be remembered nothing is asked, or it would be every time.
    if !remember(&key) || same_content(&exe, &installed.exe) {
        return false;
    }
    rust_i18n::set_locale(&crate::platform::sys::ui_locale());
    let question = format!(
        "{}\n\n{}",
        t!(
            "fork.replace_ask",
            path = installed.exe.display().to_string()
        ),
        t!("fork.replace_keeps")
    );
    if !crate::uninstall::message_box(&question, true, false) {
        return false;
    }
    match replace(&exe, &installed) {
        Ok(()) => true,
        Err(err) => {
            crate::uninstall::message_box(&t!("fork.replace_failed", error = err), false, true);
            false
        }
    }
}

/// The installed Arke that isn't `exe`: the installer's for this user, then for all users, then a
/// copy in the usual per-user folder. Only reads.
fn installed(exe: &Path) -> Option<Installed> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let listed = [(HKEY_CURRENT_USER, false), (HKEY_LOCAL_MACHINE, true)]
        .into_iter()
        .filter_map(|(root, all_users)| {
            let read = |name| {
                crate::platform::windows::read_reg_string(
                    root,
                    crate::uninstall::SETUP_UNINSTALL_KEY,
                    name,
                )
            };
            Some(Installed {
                exe: PathBuf::from(read("InstallLocation")?).join("arke.exe"),
                version: read("DisplayVersion"),
                all_users,
            })
        });
    let copied = std::env::var_os("LOCALAPPDATA").map(|local| Installed {
        exe: PathBuf::from(local).join(r"Programs\Arke\arke.exe"),
        version: None,
        all_users: false,
    });
    listed
        .chain(copied)
        .find(|i| i.exe.is_absolute() && i.exe.is_file() && !same_file(&i.exe, exe))
}

/// Whether a copy of version `mine` may take the place of an installed one of version `theirs`:
/// never of a newer one. One whose version isn't known may be asked about.
fn takes_over(mine: &str, theirs: Option<&str>) -> bool {
    match (Version::parse(mine), theirs.and_then(Version::parse)) {
        (Some(mine), Some(theirs)) => theirs <= mine,
        _ => true,
    }
}

/// What an answer is remembered for: this build (its file's size and time) in this place, and the
/// installed one it would replace.
fn offer_key(exe: &Path, installed: &Path) -> Option<String> {
    let meta = std::fs::metadata(exe).ok()?;
    let written = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    let text = format!(
        "{}|{}|{}|{}",
        exe.display(),
        meta.len(),
        written.as_secs(),
        installed.display()
    )
    .to_lowercase();
    Some(format!("{:016x}", arke_core::hash::fnv1a(text.as_bytes())))
}

/// Adds `key` to the answered offers. `false` when it is there already, or can't be kept.
fn remember(key: &str) -> bool {
    let Some(dir) = crate::paths::local_dir() else {
        return false;
    };
    let file = dir.join(ANSWERED_FILE);
    let before = std::fs::read_to_string(&file).unwrap_or_default();
    let Some(after) = with_answer(&before, key) else {
        return false;
    };
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&file, after))
        .is_ok()
}

/// The file `before` with `key` added, its latest [`ANSWERS_KEPT`] lines; `None` when it has it.
fn with_answer(before: &str, key: &str) -> Option<String> {
    let lines: Vec<&str> = before.lines().filter(|l| !l.is_empty()).collect();
    if lines.contains(&key) {
        return None;
    }
    let old = &lines[(lines.len() + 1).saturating_sub(ANSWERS_KEPT)..];
    let mut out = String::new();
    for line in old.iter().copied().chain([key]) {
        out.push_str(line);
        out.push('\n');
    }
    Some(out)
}

/// Whether two program files are the same, byte for byte: then there is nothing to replace. Read
/// in pieces, and only when their sizes are equal.
fn same_content(a: &Path, b: &Path) -> bool {
    let same = || -> std::io::Result<bool> {
        use std::io::BufRead as _;
        let (a, b) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
        if a.metadata()?.len() != b.metadata()?.len() {
            return Ok(false);
        }
        let mut a = std::io::BufReader::with_capacity(1 << 20, a);
        let mut b = std::io::BufReader::with_capacity(1 << 20, b);
        loop {
            let (left, right) = (a.fill_buf()?, b.fill_buf()?);
            let n = left.len().min(right.len());
            if n == 0 {
                return Ok(left.len() == right.len());
            }
            if left[..n] != right[..n] {
                return Ok(false);
            }
            a.consume(n);
            b.consume(n);
        }
    };
    same().unwrap_or(false)
}

/// Quits the installed Arke, puts this program file in its place and starts it there; what went
/// wrong, in words, with the installed one still in place.
fn replace(exe: &Path, installed: &Installed) -> Result<(), String> {
    // Windows' administrator prompt and the wait for the other Arke belong to no UI thread.
    if crate::instance::quit_resident_of(&installed.exe, Duration::from_secs(15))
        == Quit::StillRunning
    {
        return Err(t!("uninstall.still_running").into_owned());
    }
    let swapped = if installed.all_users {
        let args = format!("{REPLACE_ARG} \"{}\"", installed.exe.display());
        match crate::platform::windows::run_elevated(exe, &args) {
            Ok(0) => Ok(()),
            Ok(code) => Err(t!("uninstall.exit_code", code = code).into_owned()),
            Err(err) => Err(err.to_string()),
        }
    } else {
        update::replace(exe, &installed.exe).map_err(|err| err.to_string())
    };
    // The installed Arke starts again either way: the new one, or the one that was running.
    let started = std::process::Command::new(&installed.exe)
        .arg(update::AFTER_UPDATE_ARG)
        .arg(std::process::id().to_string())
        .current_dir(std::env::temp_dir())
        .spawn();
    swapped?;
    started.map(drop).map_err(|err| err.to_string())
}

/// [`REPLACE_ARG`], as administrator: puts this program file at `target`, which must be the one
/// Windows lists as installed for all users.
fn replace_elevated(target: &Path) -> bool {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    let listed = crate::platform::windows::read_reg_string(
        HKEY_LOCAL_MACHINE,
        crate::uninstall::SETUP_UNINSTALL_KEY,
        "InstallLocation",
    )
    .map(|dir| PathBuf::from(dir).join("arke.exe"));
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    listed.is_some_and(|listed| {
        listed.is_file()
            && same_file(&listed, target)
            && !same_file(&listed, &exe)
            && update::replace(&exe, &listed).is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_installed_arke_is_left_alone() {
        assert!(takes_over("0.14.0", Some("0.14.0")));
        assert!(takes_over("0.14.0", Some("0.13.2")));
        assert!(takes_over("0.14.0", Some("0.14.0-rc.1")));
        assert!(!takes_over("0.14.0", Some("0.15.0")));
        assert!(!takes_over("0.14.0-rc.1", Some("0.14.0")));
        assert!(takes_over("0.14.0", None));
    }

    #[test]
    fn an_offer_is_asked_once() {
        let first = with_answer("", "aa").expect("a new answer");
        assert_eq!(first, "aa\n");
        assert_eq!(with_answer(&first, "aa"), None);
        assert_eq!(with_answer(&first, "bb").as_deref(), Some("aa\nbb\n"));
        let mut long = String::new();
        for n in 0..ANSWERS_KEPT + 5 {
            long = with_answer(&long, &n.to_string()).expect("a new answer");
        }
        assert_eq!(long.lines().count(), ANSWERS_KEPT);
        assert!(long.ends_with(&format!("{}\n", ANSWERS_KEPT + 4)));
    }

    #[test]
    fn the_same_program_is_not_offered() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, content: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, content).unwrap();
            path
        };
        let big = vec![7u8; (1 << 20) + 3];
        let mut other = big.clone();
        other[1 << 20] = 8;
        let (a, b, c) = (file("a", &big), file("b", &big), file("c", &other));
        assert!(same_content(&a, &b));
        assert!(!same_content(&a, &c));
        assert!(!same_content(&a, &file("d", b"7")));
        assert!(!same_content(&a, &dir.path().join("gone")));
    }
}
