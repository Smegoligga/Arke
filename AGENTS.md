---
description: Engineering guardrails, security invariants, performance rules, and fork conventions for the Arke workspace.
---

# Arke Fork Engineering Rules

These mandatory rules supplement `CONTRIBUTING.md`, `docs/architecture.md`, and `docs/design.md`. Apply them on every code change.

## 1. Architecture & Fork Hygiene
- Keep dependency direction strictly downward (`arke-formats` -> `arke-core` -> `arke-platform`/`arke-ui`/`arke-catalog` -> `arke-app`). Never add heavy optional decoders or external crates to `arke-app` when an out-of-process plugin or existing workspace crate suffices.
- Keep fork features isolated in satellite modules (e.g., `preview/catalog.rs`, `preview/plugins.rs`, `menu/catalog.rs`, `plugins/design-preview/`) with thin hooks in upstream files to minimize merge conflicts.
- Reuse core helpers instead of duplicating: `arke_core::wide`, `arke_core::path::{validate_file_name, same}`, `arke_platform::spawn_thread`, `arke_platform::paths`, `windows::core::Owned<T>`, and `arke_ui::components`.
- Modules are `foo.rs` beside `foo/` (never `mod.rs`). Use `#[expect(..., reason = "...")]`, never `#[allow]`. Use `parking_lot` locks, never `std::sync::{Mutex, RwLock, Condvar}`.

## 2. UI Thread, Rendering & GPU Resource Rules
- **Zero blocking I/O or syscalls on the UI thread or inside `render()`**: never call `std::fs::*`, `Command::spawn`, registry reads, or `discover_plugins()` inside `render()` or `View::new()`. Load asynchronously on a background thread and update state via `cx.notify()`.
- **Bounded concurrency & generation guards**: every async background loader/scanner/hasher/pager must carry a generation or sequence ID (dropping stale results) and cancel on `Drop`. Never spawn unbounded OS threads on scroll or keystroke events.
- **No GPU VRAM leaks**: whenever replacing or clearing a `RenderImage` (`PreviewBody::Image`, companion GUI previews), schedule cleanup via `drop_image_later` / `drop_image`.
- **Accessibility & Design Tokens**: use `theme::*` tokens only (never raw colors/px shortcuts, never opacity for hover states). Every interactive button/chip/input/row must provide `.key_stop()` and `a11y(...)` roles/labels; modals must handle `Esc` regardless of which child has focus; error text must include an icon and `a11y_live`.
- **11-language i18n**: every `t!("...")` key in `crates/app` must exist in all 11 locales (`en`, `zh-TW`, `zh-CN`, `de`, `es`, `pt-BR`, `ja`, `ru`, `fr`, `ko`, `th`).

## 3. Security, Unsafe & Parser Hardening
- **One unsafe operation per block** with an explicit `// SAFETY:` comment explaining the exact invariant. Never panic across FFI boundaries.
- **Win32 DLL safety**: load Windows system DLLs exclusively via `LoadLibraryExW(..., None, LOAD_LIBRARY_SEARCH_SYSTEM32)` — never bare `LoadLibraryW`.
- **Registry & Uninstall completeness**: never delete built-in Windows `HKLM` COM CLSIDs; always back up original value + type (`REG_EXPAND_SZ`/`REG_SZ`) and restore them on disable. Every system change, DLL, or directory created by Arke must be cleanly undone by `crates/app/src/uninstall.rs`.
- **Untrusted input bounds**:
  - Always cap file reads, line lengths (`take(cap)` BEFORE `read_until`), archive staging streams (stream to disk, never buffer `u64::MAX` in RAM), image decode dimensions/memory (`image::Limits`), channel/entity counts, and wildcard/regex backtracking.
  - Validate UTF-8 boundaries (`is_ascii()` / `is_char_boundary()`) before any byte-index string slicing.
  - Reject path traversal (`..`, `.`, `\0`, drive prefixes, unexpected `\`), zip-slip entries, NTFS reparse/junction cycles, CRLF injection in `.ini` files, and untrusted remote UNC auto-navigation from external `.library-ms` files.
  - Temp files and staging directories must include a unique monotonic counter or `tempfile::tempdir()` — never PID-only shared paths.
- **Never print, log, or commit secrets** (`MINISIGN_SECRET_KEY`, `*.key`, credentials, file contents).

## 4. Cross-Platform CI & Windows Shell Hygiene
- Every workspace change must stay clean for BOTH Windows AND Linux CI (`ARKE_UNPORTED=1 cargo clippy --locked --workspace --all-targets -- -D warnings`): audit every `#[cfg(windows)]` / `#[cfg(not(windows))]` branch for unused imports, dead code, and Windows-only path assumptions in tests.
- In GitHub Actions, pin third-party actions to commit SHAs, default `permissions: contents: read`, and pass `${{ ... }}` via `env:` (never interpolated in `run:`).
- On Windows PowerShell 5.1, never chain with `&&`/`||`, and never rewrite UTF-8 source files via `Get-Content` without `-Encoding UTF8` (prevents UTF-8 mojibake on `×`, `·`, `—`, `…`).
