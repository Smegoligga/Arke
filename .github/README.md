<p align="center"><img src="../crates/app/assets/brand/arke.svg" width="96" alt="Arke logo"></p>

<h1 align="center">Arke (Enhanced Fork)</h1>

<p align="center">
  <b>GPU-rendered Rust file explorer for Windows — extended with native Open/Save dialog replacement and a Spacedrive-inspired file catalog suite.</b>
</p>

<p align="center">
  <a href="https://github.com/Smegoligga/Arke/actions/workflows/ci.yml"><img src="https://github.com/Smegoligga/Arke/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-c2410c" alt="Windows 10 and 11">
  <a href="../LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-c2410c" alt="AGPL-3.0"></a>
  <a href="https://github.com/Koimsurai/Arke"><img src="https://img.shields.io/badge/upstream-Koimsurai%2FArke-52525b" alt="Upstream Koimsurai/Arke"></a>
</p>

<p align="center">
  <b><a href="#english">English</a></b> · <b><a href="#tieng-viet">Tiếng Việt</a></b> · <a href="../README.md">Upstream README</a> · <a href="../docs/features.md">Upstream Docs</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/hero-dark.webp">
  <img src="assets/hero.webp" alt="Arke showing a folder with the preview pane and its context menu">
</picture>

---

<a id="english"></a>

## English

This repository is a personal fork of [**Koimsurai/Arke**](https://github.com/Koimsurai/Arke) (licensed under [AGPL-3.0](../LICENSE)). It starts from [**hoagio107/Arke**](https://github.com/hoagio107/Arke), which added the Open/Save dialog replacement and the file catalog. All core explorer capabilities—instant indexing, zero-freeze async UI, split view, Quick Look, Photos view, fast Recycle Bin, and shell extension isolation—come from upstream Arke (see the [original README](../README.md)).

### Download

Windows builds are on the [releases page](https://github.com/Smegoligga/Arke/releases). The `-setup.exe` file installs Arke, the other one runs by itself. This fork does not update itself, so new builds are downloaded by hand.

### What This Fork Adds Over Upstream Arke

| Area | Upstream Arke | This Fork (`Smegoligga/Arke`) |
| --- | --- | --- |
| **Windows Open / Save Dialogs** | Not replaced (uses default Windows dialog) | Per-user COM proxy (`arke-dialog`) with custom control support & embedded DLL |
| **Tags & Notes** | Not included | 8-color tags, Tag Picker modal, drag-and-drop sidebar tagging, per-file notes, `tag:` / `note:` search |
| **Collections** | Favorites & Workspaces | Manual cross-drive Collections + live query Smart Collections |
| **Design / Media Inspector** | Basic preview metadata | Dominant color palette extraction + PSD layer/dimensions/color-mode & EXIF info |
| **Duplicate Finder** | Not included | Multi-threaded 3-stage BLAKE3 scanner with NTFS hardlink & cloud-placeholder safety |
| **Offline Drives** | Online drives only | Compressed offline drive snapshots with instant offline browse & search |
| **Sidebar & Chrome** | Separate Edit Layout & Settings buttons | Unified Arke logo menu (`Edit layout…` + `Settings`) and catalog sections that collapse or can be hidden |
| **Search Box** | Behind a magnifier in the path box while tabs are in the title bar | A box of its own beside a path that leaves room, there and in Open / Save windows |
| **Replacing an Install** | Installer only, for the same install mode | A downloaded `arke.exe` offers to take the installed one's place; the installer also replaces the other install mode's; broken taskbar pins are repaired |
| **File List** | A few pixels between rows; pasted text becomes a file | Rows touch, as in File Explorer, and pasted text is left alone; both can be switched in Settings |
| **Settings** | — | **New** badges on the fork's settings and a **Fork features** page |

### 1. Native Windows Open / Save File Dialog Replacement (`arke-dialog`)

- **Per-user COM proxy, zero system modification:** Registers `arke_dialog.dll` under `HKCU\Software\Classes\CLSID` for `CLSID_FileOpenDialog` and `CLSID_FileSaveDialog`—no administrator privileges and no patching of Windows system files.
- **Supports third-party custom controls (`IFileDialogCustomize`):** Renders app-defined checkboxes, combo boxes, edit boxes, and open dropdowns (such as CorelDRAW Export, Photoshop, Chromium, Qt, and WPF) and relays live `OnTypeChange` / `OnFileOk` callbacks back to the host application.
- **Customizable compact Dialog UI:** Independently toggle sidebar, tab strip, full toolbar, and preview pane for file dialogs in **Settings → Integration**, with smart file-type popovers, wrapped tooltips for long extension filters, and per-app last/pinned folder memory.
- **Single-exe deployment:** Release builds embed zlib-compressed `arke_dialog.dll` inside `arke.exe` and automatically stage/update `%LOCALAPPDATA%\Arke\dialog\arke_dialog.dll` on startup.
- **Safe opt-out & instant rollback:** Exclude individual apps in Settings, pass `ARKE_WINDOWS_DIALOG=1` for a single process, or run `arke.exe --restore-dialogs` to immediately restore Windows' default dialogs.

### 2. File Catalog & Asset Suite (`arke-catalog`)

- **Color Tags & Tag Picker:** Create color-coded tags, assign existing tags via clickable pills in the Tag Picker modal or by dragging files directly onto tags in the sidebar, see live tag badges in list/grid views, and search with `tag:<name>`. Renaming or moving files/folders automatically remaps catalog metadata.
- **Per-File Notes:** Attach Markdown/plain notes to any file or folder, edit them directly in the Preview Pane or context menu, and filter with `note:<text>`.
- **Manual & Smart Collections:** Collect files from different folders or drives into a single manual collection, or save dynamic search queries (e.g., `ext:psd dm:7d`) as Smart Collections.
- **Rich Media & Design Inspector:** Inspect dominant color palettes (click to copy hex) and Photoshop `.psd` metadata (dimensions, color mode, bit depth, layer count) alongside image EXIF details inside the Preview Pane.
- **Multi-Threaded BLAKE3 Duplicate Finder:** Fast 3-stage pipeline (file size → 32 KiB sampled BLAKE3 → full BLAKE3) across worker threads. Automatically collapses NTFS hardlinks so linked copies are never flagged as wasted space, skips cloud-only placeholders (OneDrive/pCloud/iCloud) without triggering downloads, filters by file category, and offers one-click keep rules (*Keep newest*, *Keep oldest*, *Keep shortest path*) with safe Recycle Bin deletion.
- **Offline Drive Snapshots:** Save compressed directory snapshots of USB drives, external HDDs, or network shares so you can browse folder trees and search filenames even when the drive is disconnected.

### 3. Architecture & Upstream Sync

- Fork code is isolated into dedicated crates (`crates/dialog`, `crates/catalog`) and thin satellite modules with separate locale files (`dialog.yml`, `catalog.yml`), keeping diffs against upstream minimal.
- Includes `.github/workflows/sync-upstream.yml` and `.github/scripts/merge-upstream.sh` to check, merge (including automatic `Cargo.lock` regeneration), and CI-verify updates from `Koimsurai/Arke`.

### Build From Source (Windows Release, Embedded Dialog DLL)

Requires Rust (`rust-version` in `Cargo.toml`) and the Windows MSVC toolchain.

```powershell
# 1. Build the release COM proxy DLL
cargo build --release -p arke-dialog --lib

# 2. Build release arke.exe with arke_dialog.dll embedded inside
$env:ARKE_EMBED_DIALOG_DLL = (Resolve-Path 'target\release\arke_dialog.dll').Path
cargo build --release -p arke-app --bin arke
```

The resulting `target\release\arke.exe` is self-contained (no console window, DLL embedded). Copy it anywhere (e.g., `%LOCALAPPDATA%\Programs\Arke\arke.exe`) and enable **Use Arke for Open and Save dialogs** under **Settings → Integration**.

---

<a id="tieng-viet"></a>

## Tiếng Việt

Repository này là bản fork cá nhân từ [**Koimsurai/Arke**](https://github.com/Koimsurai/Arke) (giấy phép [AGPL-3.0](../LICENSE)). Toàn bộ nền tảng tốc độ cao của Arke gốc—chỉ mục tìm kiếm tức thì, giao diện GPU không bao giờ đơ, Split View, Quick Look, Photos view, Recycle Bin siêu nhanh, và tách tiến trình shell extension—đều được kế thừa trọn vẹn (xem chi tiết tại [README gốc](../README.md)).

### So sánh nhanh với Arke gốc

| Nhóm tính năng | Arke gốc (`Koimsurai/Arke`) | Bản fork này (`Smegoligga/Arke`) |
| --- | --- | --- |
| **Cửa sổ Open / Save Windows** | Chưa hỗ trợ (dùng hộp thoại mặc định của Windows) | COM proxy theo từng user (`arke-dialog`), hỗ trợ custom controls, nhúng sẵn DLL |
| **Tags & Notes** | Chưa có | Tag 8 màu, hộp thoại Tag Picker, kéo-thả gắn tag vào sidebar, ghi chú file, lọc `tag:` / `note:` |
| **Collections** | Favorites & Workspaces | Manual Collections (gom file nhiều ổ đĩa) + Smart Collections (lưu truy vấn động) |
| **Inspector thiết kế & ảnh** | Thông tin cơ bản | Trích xuất bảng màu chủ đạo + thông số `.psd` (layer, hệ màu, kích thước) & EXIF |
| **Tìm file trùng lặp** | Chưa có | Quét BLAKE3 3 giai đoạn đa luồng, tự bỏ qua hardlink NTFS & file cloud chưa tải |
| **Ổ đĩa ngoại tuyến (Offline)** | Chỉ duyệt ổ đang kết nối | Lưu ảnh chụp nén (snapshot) ổ USB/ổ ngoài/NAS để duyệt và tìm kiếm khi rút ổ |
| **Giao diện & Sidebar** | Nút Edit Layout & Settings tách rời | Gom gọn vào menu logo Arke (`Edit layout…` + `Settings`), thanh sidebar thu gọn mượt mà, ẩn được Tags, Collections và hàng công cụ |
| **Ô tìm kiếm** | Ẩn sau kính lúp trong ô đường dẫn khi thẻ nằm trên thanh tiêu đề | Ô riêng bên cạnh đường dẫn khi còn chỗ, cả trong cửa sổ Open / Save |
| **Thay bản đã cài** | Chỉ bằng bộ cài, cùng kiểu cài đặt | `arke.exe` tải về đề nghị thay bản đã cài; bộ cài thay cả bản cài kiểu khác; tự sửa ghim taskbar bị hỏng |
| **Danh sách tệp** | Có khoảng hở giữa các hàng; văn bản dán thành tệp | Các hàng nằm sát nhau như File Explorer, văn bản dán được bỏ qua; đổi lại được trong Cài đặt |
| **Cài đặt** | — | Nhãn **Mới** cạnh cài đặt của fork và trang **Tính năng của bản fork** |

### 1. Dùng Arke cho cửa sổ Open / Save của Windows (`arke-dialog`)

- **COM proxy theo từng người dùng, an toàn tuyệt đối:** Đăng ký `arke_dialog.dll` tại `HKCU\Software\Classes\CLSID` cho `CLSID_FileOpenDialog` và `CLSID_FileSaveDialog`—không cần quyền Administrator, không can thiệp file hệ thống Windows.
- **Hỗ trợ điều khiển tùy biến (`IFileDialogCustomize`):** Hiển thị và đồng bộ trực tiếp checkbox, combobox, ô nhập liệu và menu mở rộng của ứng dụng ngoài (như hộp thoại Export của CorelDRAW, Photoshop, trình duyệt Chromium, app Qt/WPF), kèm callback `OnTypeChange` / `OnFileOk` theo thời gian thực.
- **Giao diện Dialog gọn, tùy biến riêng:** Bật/tắt độc lập Sidebar, thanh Tab, thanh công cụ đầy đủ và Preview Pane riêng cho cửa sổ chọn file trong **Settings → Integration**; danh sách định dạng gọn kèm tooltip tự xuống dòng khi bộ lọc dài; nhớ thư mục gần nhất/ghim theo từng ứng dụng.
- **Đóng gói 1 file duy nhất:** Bản `release` nén và nhúng sẵn `arke_dialog.dll` vào ngay trong `arke.exe`, tự động giải nén và cập nhật `%LOCALAPPDATA%\Arke\dialog\arke_dialog.dll` khi khởi chạy.
- **Loại trừ & khôi phục tức thì:** Thêm app cần dùng hộp thoại Windows gốc trong Settings, đặt biến `ARKE_WINDOWS_DIALOG=1` để bỏ qua cho một tiến trình, hoặc chạy `arke.exe --restore-dialogs` để hoàn tác ngay lập tức.

### 2. Bộ quản lý file & tài nguyên sáng tạo (`arke-catalog`)

- **Color Tags & Tag Picker:** Tạo nhãn màu, chọn nhanh từ danh sách tag có sẵn trong modal Tag Picker hoặc kéo-thả trực tiếp file/thư mục vào tag ở sidebar, hiện badge màu trực tiếp trên danh sách file, và tìm nhanh bằng `tag:<tên>`. Khi đổi tên hoặc di chuyển file/thư mục, dữ liệu tag và ghi chú tự động cập nhật theo đường dẫn mới.
- **Ghi chú theo file (Notes):** Gắn ghi chú cho bất kỳ file hoặc thư mục nào, chỉnh sửa trực tiếp trong Preview Pane hoặc menu chuột phải, tìm kiếm nhanh với `note:<nội dung>`.
- **Manual & Smart Collections:** Gom các file rời rạc ở nhiều ổ đĩa vào một bộ sưu tập thủ công, hoặc tạo bộ sưu tập thông minh tự cập nhật theo điều kiện tìm kiếm (ví dụ `ext:psd dm:7d`).
- **Inspector nâng cao cho ảnh & file thiết kế:** Tự trích xuất bảng màu chủ đạo (bấm để copy mã màu hex), đọc kích thước, hệ màu, độ sâu bit, số layer của file `.psd` và thông tin EXIF ngay tại Preview Pane.
- **Tìm file trùng lặp đa luồng (BLAKE3):** Quét nhanh qua 3 tầng (kích thước → băm mẫu 32 KiB → băm toàn phần BLAKE3) song song nhiều luồng. Tự loại trừ hardlink NTFS để không tính nhầm dung lượng, bỏ qua file cloud placeholder (OneDrive/pCloud/iCloud) để không tự kích hoạt tải về, phân loại theo nhóm định dạng, chọn nhanh theo quy tắc (*Giữ bản mới nhất / cũ nhất / đường dẫn ngắn nhất*) và dọn an toàn vào Recycle Bin.
- **Offline Drive Snapshots:** Chụp nhanh cấu trúc thư mục dạng nén cho USB, ổ cứng rời hoặc ổ mạng; vẫn có thể duyệt cây thư mục và tìm tên file ngay cả khi đã tháo ổ đĩa.

### 3. Kiến trúc thân thiện khi đồng bộ upstream

- Toàn bộ code riêng của fork được tách thành crate độc lập (`crates/dialog`, `crates/catalog`), các module vệ tinh mỏng và file ngôn ngữ riêng (`dialog.yml`, `catalog.yml`), giúp giảm tối đa xung đột khi gộp bản mới từ `Koimsurai/Arke`.
- Tích hợp sẵn workflow `.github/workflows/sync-upstream.yml` cùng script `.github/scripts/merge-upstream.sh` để tự động kiểm tra, gộp nhánh (tự xử lý conflict `Cargo.lock`) và chạy kiểm thử Windows CI.

### Tự build bản Release (Windows, nhúng sẵn DLL)

Cần Rust (phiên bản trong `Cargo.toml`) và bộ công cụ Windows MSVC:

```powershell
# 1. Build bản release của COM proxy DLL
cargo build --release -p arke-dialog --lib

# 2. Build bản release arke.exe kèm nhúng sẵn arke_dialog.dll bên trong
$env:ARKE_EMBED_DIALOG_DLL = (Resolve-Path 'target\release\arke_dialog.dll').Path
cargo build --release -p arke-app --bin arke
```

File `target\release\arke.exe` sau khi build là bản độc lập hoàn chỉnh (ẩn cửa sổ console, đã nhúng DLL). Chỉ cần copy sang thư mục cố định (ví dụ `%LOCALAPPDATA%\Programs\Arke\arke.exe`) rồi bật **Use Arke for Open and Save dialogs** trong **Settings → Integration**.
