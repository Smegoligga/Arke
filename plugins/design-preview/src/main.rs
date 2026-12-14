//! Arke Design Preview — optional companion app & isolated preview plugin for Arke.
//!
//! Modes:
//! - `arke-design-preview` (no args): launches the dark-mode configuration & testing GUI.
//! - `arke-design-preview --serve`: headless persistent stdio JSON-lines worker invoked by Arke.
//! - `arke-design-preview --test <file> [--page N] [--out path.png]`: CLI render test.
//! - `arke-design-preview --install` / `--uninstall`: CLI plugin registration into Arke.
//! - `arke-design-preview --pick-file`: internal isolated Windows file dialog helper.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        clippy::expect_used,
        reason = "a failing test should stop right there"
    )
)]

mod decoders;
mod gui;
mod protocol;
mod worker;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--serve") => {
            worker::serve();
            ExitCode::SUCCESS
        }
        #[cfg(windows)]
        Some(arg) if arg == arke_platform::windows::picker::PICK_ARG => {
            arke_platform::windows::picker::run();
            ExitCode::SUCCESS
        }
        Some("--test") => {
            attach_console_if_windows();
            let Some(file) = args.get(2) else {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "Usage: arke-design-preview --test <file> [--page N] [--out output.png]"
                );
                return ExitCode::FAILURE;
            };
            let mut page = 0u32;
            let mut out_png: Option<PathBuf> = None;
            let mut i = 3;
            while i < args.len() {
                match args[i].as_str() {
                    "--page" if i + 1 < args.len() => {
                        page = args[i + 1].parse::<u32>().unwrap_or(0);
                        i += 2;
                    }
                    "--out" if i + 1 < args.len() => {
                        out_png = Some(PathBuf::from(&args[i + 1]));
                        i += 2;
                    }
                    _ => i += 1,
                }
            }
            worker::test_cli(&PathBuf::from(file), page, out_png.as_deref())
        }
        Some("--install") => {
            attach_console_if_windows();
            cli_install()
        }
        Some("--uninstall") => {
            attach_console_if_windows();
            cli_uninstall()
        }
        Some("--version" | "-V") => {
            attach_console_if_windows();
            let _ = writeln!(
                std::io::stdout().lock(),
                "{} {}",
                protocol::PLUGIN_NAME,
                env!("CARGO_PKG_VERSION")
            );
            ExitCode::SUCCESS
        }
        _ => {
            gui::run();
            ExitCode::SUCCESS
        }
    }
}

fn cli_install() -> ExitCode {
    let Some(dir) = protocol::plugin_install_dir() else {
        let _ = writeln!(
            std::io::stderr().lock(),
            "Could not resolve Arke plugins directory."
        );
        return ExitCode::FAILURE;
    };
    let cfg = protocol::load_config_in(&dir);
    match protocol::install_into(&dir, &cfg) {
        Ok(path) => {
            let _ = writeln!(
                std::io::stdout().lock(),
                "Installed {} into {}",
                protocol::PLUGIN_NAME,
                path.display()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "Install failed: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cli_uninstall() -> ExitCode {
    let Some(dir) = protocol::plugin_install_dir() else {
        return ExitCode::FAILURE;
    };
    match protocol::uninstall_from(&dir) {
        Ok(()) => {
            let _ = writeln!(
                std::io::stdout().lock(),
                "Uninstalled {} from {}",
                protocol::PLUGIN_NAME,
                dir.display()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "Uninstall failed: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn attach_console_if_windows() {
    arke_platform::windows::process::attach_parent_console();
}

#[cfg(not(windows))]
fn attach_console_if_windows() {}
