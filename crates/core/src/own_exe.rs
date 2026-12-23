//! Which Windows shortcuts start an Arke that isn't there any more: a copy that was moved,
//! deleted or replaced, and the names an update gives the program file it takes out
//! (`arke.exe.old`, the installer's `arke.exe.kept`), which Windows follows a shortcut to when it
//! sees the rename. Text only: a target is compared as Windows wrote it, on any system.

/// The words before a number an update puts after `arke.exe` (`app/src/update.rs`,
/// `installer/arke.iss`).
const TAKEN_OUT: [&str; 3] = [".old", ".kept", ".new"];

/// Programs that come with Arke but aren't it.
const HELPERS: [&str; 3] = ["arke-indexd", "arke-video-host", "arke-design-preview"];

/// How a shortcut's target reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Not Arke's program file: the shortcut is someone else's.
    Other,
    /// Arke's program file, under a name it can be started by.
    Program,
    /// A name only an update leaves behind: gone, or about to be.
    TakenOut,
}

/// What the file `target` is, by its name.
pub fn target(target: &str) -> Target {
    let name = target
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    let whole = name.trim_end_matches(|c: char| c.is_ascii_digit());
    if let Some(program) = TAKEN_OUT.iter().find_map(|s| whole.strip_suffix(s)) {
        return if is_program(program) {
            Target::TakenOut
        } else {
            Target::Other
        };
    }
    if is_program(&name) {
        Target::Program
    } else {
        Target::Other
    }
}

/// `arke.exe`, a download under its own name (`arke-0.14.0-arm64.exe`) or a second one
/// (`arke (1).exe`); not the installer or a helper. `name` is lower case.
fn is_program(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".exe") else {
        return false;
    };
    let Some(rest) = stem.strip_prefix("arke") else {
        return false;
    };
    (rest.is_empty() || rest.starts_with(['-', ' ']))
        && !rest.contains("setup")
        && !HELPERS.iter().any(|h| stem.starts_with(h))
}

/// Whether a shortcut to `path` starts an Arke that isn't there any more. `exists` says whether a
/// file or folder is there. A program on a network share or on a drive that isn't connected is
/// only away, and nothing is asked of the network.
pub fn is_gone(path: &str, exists: impl Fn(&str) -> bool) -> bool {
    let mut start = path.chars();
    let on_drive = start.next().is_some_and(|c| c.is_ascii_alphabetic())
        && start.next() == Some(':')
        && start.next().is_some_and(|c| matches!(c, '\\' | '/'));
    if !on_drive {
        return false;
    }
    match target(path) {
        Target::Other => false,
        Target::TakenOut => true,
        // The three characters are ASCII: a drive's root.
        Target::Program => path.get(..3).is_some_and(&exists) && !exists(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arkes_program_is_told_by_its_name() {
        for name in [
            r"C:\Programs\Arke\arke.exe",
            r"D:\Downloads\Arke-0.14.0.exe",
            r"D:\Downloads\arke (1).exe",
            "C:/tools/arke-arm64.exe",
        ] {
            assert_eq!(target(name), Target::Program, "{name}");
        }
        for name in [
            r"C:\A\arke.exe.old",
            r"C:\A\arke.exe.old3",
            r"C:\A\ARKE.EXE.KEPT",
            r"C:\A\arke.exe.kept12",
        ] {
            assert_eq!(target(name), Target::TakenOut, "{name}");
        }
        for name in [
            "",
            r"C:\Windows\explorer.exe",
            r"C:\A\arkenstone.exe",
            r"C:\A\arke-setup.exe",
            r"C:\A\arke-0.14.0-arm64-setup.exe",
            r"C:\A\arke-indexd.exe",
            r"C:\A\arke-video-host.exe",
            r"C:\arke.exe\notes.txt",
            r"C:\A\notes.exe.old",
            r"C:\A\arke",
        ] {
            assert_eq!(target(name), Target::Other, "{name}");
        }
    }

    #[test]
    fn only_an_arke_that_is_really_gone_counts() {
        let there = |p: &str| [r"C:\", r"C:\new\arke.exe", r"C:\A\arke.exe.kept"].contains(&p);
        assert!(is_gone(r"C:\old\arke.exe", there));
        assert!(!is_gone(r"C:\new\arke.exe", there));
        // Followed there by Windows while an update ran: still a file for a moment.
        assert!(is_gone(r"C:\A\arke.exe.kept", there));
        // An unplugged drive and a share are only away.
        assert!(!is_gone(r"E:\arke.exe", there));
        assert!(!is_gone(r"\\nas\tools\arke.exe", there));
        assert!(!is_gone(r"C:\old\other.exe", there));
        assert!(!is_gone("arke.exe", there));
        assert!(!is_gone("é:\\arke.exe", there));
    }
}
