# Changelog

All notable changes to **Kelp** are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [2.3.0] - 2026-12-27

### Added
- **Project Root Auto-Discovery & Migration**: Automatically discovers non-system top-level project folders on the system drive (e.g. `C:\Antigravity_projects`, `C:\Projects`, `C:\dev`) alongside OneDrive and user profile directories, and merges them cleanly via `config_version = 3` migration without overwriting user exclusions.
- **Developer & Quality-of-Life Actions**: Added **Open in Terminal** (Windows Terminal `wt.exe` with PowerShell fallback), **Open in Code** (`code`), `Shift + Enter` to reveal in File Explorer, `Ctrl + Enter` to open folders in Terminal or run apps as Administrator, direct Windows path navigation (`C:\...`, `%APPDATA%`, `~\...`), and smart **Recent** Home cards when no items are pinned.
- **Native Windows 11 DWM Shadows & Corners**: Switched from transparent CSS shadow gutters to native Windows 11 DWM rounded corners (`DWMWCP_ROUND`), dark border/caption styling, and hardware-accelerated window shadows.
- **Native File & Path Copy Shortcuts**: `Ctrl + C` copies the actual selected file/folder item to the Windows clipboard (`CF_HDROP`) so `Ctrl + V` pastes it into File Explorer, Discord, Slack, or Email; `Ctrl + Shift + C` copies the plain-text path or URL.
- **Offline Inter Variable Typography**: Bundled `assets/fonts/Inter-Variable.woff2` (OFL 1.1) and served locally via `kelp://localhost/fonts/Inter-Variable.woff2` so the UI looks crisp and works 100% offline.
- **Everything-Style File Indexing**: Switched default discovery from a strict extension whitelist to an `index_all_extensions` blocklist mode (indexes all user file types while skipping OS binaries and junk files like `desktop.ini`, `Thumbs.db`, `~$*`, `.tmp`, `.sys`, `.dll`).
- **Expanded Auto-Discovery**: Automatically scans OneDrive folders and additional top-level user directories (e.g., `~/Projects`, `~/Code`, `~/Games`) alongside Known Folders and Start Menu.
- **Path-Aware Multi-Term Search**: Queries with multiple terms or path fragments (e.g., `kelp cargo` or `docs/report`) now match across both filename and parent folder path.
- **Quick-Add Drives**: Settings → Search & Index and Onboarding now detect local drives (`C:\`, `D:\`, etc.) for one-click indexing.
- **Redesigned 2-Pane Clipboard History**: Event-driven `WM_CLIPBOARDUPDATE` background listener with date buckets, live preview for links/code/colors/text, and instant copy (`Alt + C`).
- **Redesigned Onboarding & Settings**: Clean single neutral dark interface tailored to Kelp with hotkey setup, optional drive selection, and keyboard navigation overview.
- **Single-Instance Guard & Per-Monitor V2 DPI**: Prevents duplicate processes, centers accurately across mixed-DPI monitors (`GetDpiForMonitor`), and clamps window height to the active work area.

### Changed
- **Backend Performance & Efficiency Overhaul**: Added parallel multi-threaded root indexing with incremental `(mtime, size)` delta skipping, smart Cargo `target` directory pruning and compiler intermediate filtering, SQLite `mmap_size`/`cache_size`/`temp_store=MEMORY` tuning, precomputed 36-bit ASCII bitmask & popcount candidate filtering, zero-allocation `SearchScratch` buffers, `O(N + K log K)` partial top-K ranking, O(1) watcher index updates (removing dead `O(N log N)` sorts), live indexing status updates, and `requestAnimationFrame` search input coalescing.
- **Minimal UI Cleanup**: Trimmed filler placeholder text, removed redundant hint copy and cluttered footer badges, and preserved search query, results, tab, selection, and scroll position when stepping back (`←`/`Backspace`) out of folders.
- **Unified Neutral Dark UI**: Removed multi-theme switching and standardized on a single minimal, high-contrast dark neutral interface with crisp inline monochrome SVG icons and clean pill switches.
- **Async Custom Protocol for Icons & Previews**: Replaced inline base64 icon payloads in IPC JSON with `kelp://localhost/icon` and `kelp://localhost/thumb`, eliminating search jank and reducing cache memory usage.
- **High-DPI Icon Pipeline**: Upgraded extraction to `IShellItemImageFactory` (96×96) with proper premultiplied-alpha conversion, `SHIL_EXTRALARGE` (48×48) fallback, legacy `hbmMask` handling, custom folder icons, and a bounded 512-entry LRU cache.
- **Non-Blocking Rotating Logger**: Replaced synchronous per-event disk writes with a bounded background writer channel gated by `debug_logging`.

### Fixed
- **Invisible-but-Clickable Launch Bug**: Window now stays hidden until WebView2 signals `Ready`, tracks generation-stamped `show_gen` tokens to ignore stale `hide_window` IPCs, suppresses spurious Windows blur events for 320ms after showing, forces a DWM/GDI repaint (`RedrawWindow`), removes problematic `will-change` compositor layer hints, and defaults `#launcher` to visible `opacity: 1`.
- **Folder Browser `←` Navigation**: Pressing `ArrowLeft` when browsing folders (with an empty filter or cursor at start) now cleanly steps back up the folder hierarchy.
- **Settings Visual Glitches**: Fixed `+ Pin Folder` button wrapping onto two lines (`white-space: nowrap; flex-shrink: 0`) and widened the website shortcut `Alias` input in a CSS Grid layout so placeholders no longer clip.
- **Index & Database Safety**: Fixed missing path-separator boundary in `MemoryIndex::remove_prefix*`, escaped SQLite `LIKE` wildcards (`ESCAPE '!'`) in `Storage::delete_folder_recursive`, and unified case-insensitive exclusions between indexer and watcher.
- **Hotkey Conflict Rollback & Picker Focus**: Restores the previous global hotkey if rebinding fails, passes Kelp's `HWND` to native file/folder pickers so Kelp stays visible, and frees `PWSTR` allocations via `CoTaskMemFree`.
- **Cache Consistency & CSPRNG**: Fixed Unicode case mismatch in `ResultCache`, serialized watcher batch updates, replaced non-cryptographic RNG in `quick_tools` with `BCryptGenRandom`, and prevented silent symlink deletion during cross-volume folder moves.

---

## [0.1.0-alpha] - 2026-07-08

Initial public alpha release of **Kelp**.
