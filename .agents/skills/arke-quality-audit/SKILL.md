---
name: arke-quality-audit
description: >-
  Run a full professional security, portability, performance, accessibility, and CI audit
  on the Arke workspace before committing, refactoring, or publishing a release.
---

# Arke Quality & Security Audit

Use this runbook after implementing features or before committing/releasing in `e:\Arke`.

## 1. Static & Cross-Platform Code Review Checklist
Inspect modified and newly added files (`git status --short`, `git diff --stat`) against:
1. **Linux CI parity (`ARKE_UNPORTED=1`)**: check every `#[cfg(windows)]` / `#[cfg(not(windows))]` import, helper, and unit test (guard `C:\...` paths with `cfg!(windows)`).
2. **UI thread & `render()` purity**: grep new UI code for `std::fs`, `Command::new`, `read_dir`, `metadata`, `discover_plugins`, or unbounded `spawn_thread`.
3. **Win32 / COM / Uninstall safety**:
   - Verify `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` (no bare `LoadLibraryW`).
   - Verify `HKCU`/`HKLM` changes back up and restore original values/types and are undone in `crates/app/src/uninstall.rs`.
   - Verify `running_copies()` in `uninstall.rs` does not misclassify helper/plugin binaries.
4. **Parser, Archive & IPC DoS bounds**:
   - Check `read_until` uses `.take(cap)` first.
   - Check `image::load_from_memory*` uses `image::ImageReader` with `image::Limits`.
   - Check `Vec::with_capacity`, seek offsets (`checked_add`), UTF-8 slices (`is_char_boundary`/`is_ascii`), loop termination (`rem_euclid`), and zip/tar symlink & conflict handling.
5. **UTF-8 & Mojibake scan**: verify no corrupted `Ã—`, `Â·`, `â€”`, `â€¦` sequences slipped into source files.
6. **A11y & Design**: check `.key_stop()`, `a11y(...)`, `Esc` handling on modals, `drop_image_later` on `RenderImage` replacement, and 11-locale parity.

## 2. Full Local CI Verification (Windows PowerShell 5.1)
Run all workspace gates before declaring work complete:

```powershell
cargo fmt --all --check
typos
cargo shear
cargo deny check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo nextest run --locked --workspace
```

If `.github/workflows/*.yml` changed, also run:

```powershell
actionlint .github/workflows/release.yml
zizmor .github/workflows/release.yml
```

## 3. Verification Criteria
- Exit code `0` on every gate above (0 Clippy warnings, 0 unused deps, 0 typos, 0 workflow findings).
- Zero new regressions in `tests::source_checks::*` and `tests::keyboard_reach::*`.
- Report concrete metrics (tests passed, warnings, and any fixes applied) cleanly to the user.
