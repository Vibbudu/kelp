<div align="center">
  <img src="assets/logo.png" alt="Kelp Logo" width="88" />

  <h1>Kelp</h1>

  <p>
    A fast, minimal, keyboard-first launcher for Windows.
    <br />
    Find any app, file, folder, or snippet in milliseconds.
  </p>

  <p>
    <a href="https://kelp-launcher.vercel.app/">Website</a>
    &nbsp; · &nbsp;
    <a href="https://github.com/Vibbudu/kelp/releases">Download</a>
    &nbsp; · &nbsp;
    <a href="https://youtu.be/buaemA1Ilvk">Demo</a>
    &nbsp; · &nbsp;
    <a href="https://github.com/Vibbudu/kelp/issues">Issues</a>
  </p>

  <p>
    <img src="https://img.shields.io/badge/version-2.4.0-18181b?style=flat-square" alt="Version 2.4.0" />
    <img src="https://img.shields.io/badge/platform-Windows%2010%2F11-18181b?style=flat-square" alt="Windows 10/11" />
    <img src="https://img.shields.io/badge/license-MIT-18181b?style=flat-square" alt="MIT License" />
  </p>

  <br />

  <a href="https://youtu.be/buaemA1Ilvk">
    <img src="assets/preview.jpg" alt="Kelp Launcher" width="760" />
  </a>
</div>

---

## Overview

**Kelp** is a lightweight desktop launcher for Windows built in Rust, `tao`, `wry`, and SQLite. Press `Alt + Space`, type what you're looking for, and hit `Enter`.

### Highlights
- **Comprehensive project & file discovery** — Auto-discovers apps, Microsoft Store / UWP apps, Known Folders, OneDrive, user profile folders, and top-level drive project directories (e.g. `C:\Projects`, `C:\Antigravity_projects`, `C:\dev`) while skipping OS/build junk (`node_modules`, Cargo `target`, compiler intermediates).
- **Sub-millisecond search engine** — Precomputed bitmask & popcount candidate filtering, zero-allocation scratch buffers, `O(N + K log K)` top-K partial ranking, parallel incremental delta indexing, and path-aware multi-term matching (e.g. `kelp cargo`).
- **Direct path & folder navigation** — Type any Windows path (`C:\Projects`, `%APPDATA%`, `~\Desktop`) to jump straight there. Press `→` to step into any folder from results, and `←` (or `Backspace`) to step back while restoring your search query, results, and scroll position.
- **Developer & power shortcuts** — `Shift + Enter` reveals in File Explorer, `Ctrl + Enter` opens folders in Windows Terminal or runs apps as Administrator, `Tab` opens actions (including Open in Terminal & Open in Code), `Ctrl + C` copies the actual file (`CF_HDROP`), and `Ctrl + Shift + C` copies the path.
- **Crisp HiDPI icons & live previews** — Serves native 96×96 shell icons and thumbnails asynchronously over a local custom protocol with Per-Monitor V2 DPI scaling and native Windows 11 DWM rounded corners & shadows.
- **2-pane Clipboard History** — Zero-polling `WM_CLIPBOARDUPDATE` background listener with date grouping, live preview for links/code/colors/text, and instant copy (`Alt + C`).
- **Built-in utilities** — Calculator, unit/base conversion, window switcher (`win`), process killer (`kill`), quick dev tools (`uuid`, `base64`, `url`, color conversion, `pw`, `epoch`, `count`), Windows settings/actions, media controls, web shortcuts, and bang search (`!b`).
- **Minimal, focused UI** — Single neutral dark interface with bundled offline **Inter** variable typography, smart Pinned/Recent Home cards, and zero clutter.

## Keyboard Shortcuts

| Shortcut | Action |
| --- | --- |
| `Alt + Space` | Show / hide Kelp (customizable in Settings) |
| `↑` `↓` | Navigate results or clipboard entries |
| `Enter` | Open / run / copy selected item |
| `Shift + Enter` | Reveal selected file or folder in File Explorer |
| `Ctrl + Enter` | Open folder in Terminal, or run app as Administrator |
| `→` | Step into the selected folder |
| `←` / `Backspace` | Step back up a folder (restores your previous search query & results) |
| `Tab` | Open contextual actions menu |
| `Ctrl + K` | Pin or unpin selected item to Home |
| `Ctrl + 1`..`9` | Quick-launch top results or pinned Home cards |
| `Ctrl + C` | Copy selected item (actual file/folder via `CF_HDROP`, or value/URL) |
| `Ctrl + Shift + C` | Copy selected item path (or URL/value) as text |
| `Alt + C` | Open 2-pane Clipboard History |
| `Ctrl + ,` | Open Settings & System Diagnostics |
| `Esc` | Clear query, go back, or dismiss Kelp |

## Architecture

- **`src/main.rs`** — Single-instance Win32 host, Per-Monitor V2 DPI positioning, global hotkey with conflict rollback, tray integration, and async `kelp://localhost/` protocol serving the UI, bundled Inter font, icons (`/icon`), and thumbnails (`/thumb`).
- **`src/utilities.rs`** — High-DPI `IShellItemImageFactory` & `SHGetImageList` icon extraction, 512-entry LRU icon cache, unified case-insensitive path & junk filtering.
- **`src/indexer.rs` & `src/watcher.rs`** — Background filesystem crawler, OneDrive + user profile discovery, UWP app refresh with timeout guard, and serialized debounced `notify` watcher.
- **`src/memory_index.rs`, `src/search.rs`, `src/result_cache.rs`** — Cooperative cancellable search, path-aware multi-term matching, boundary-safe prefix removal, and bounded Unicode-safe caching.
- **`src/clipboard.rs`** — Event-driven `WM_CLIPBOARDUPDATE` background listener.
- **`src/logger.rs`** — Non-blocking buffered rotating file logger (`%LOCALAPPDATA%\Kelp\logs`).
- **`src/ui.html`** — Zero-CDN embedded frontend with offline Inter variable font (`assets/fonts/Inter-Variable.woff2`) and inline SVG icons.

## Build from Source

### Requirements
- Windows 10 or Windows 11 (x64)
- Rust (stable toolchain) & Cargo
- WebView2 Runtime (preinstalled on Windows 11 and modern Windows 10)

### Commands

```powershell
git clone https://github.com/Vibbudu/kelp.git
cd kelp

# Run unit tests
cargo test

# Run in release mode
cargo run --release

# Build standalone binary (target/release/kelp.exe)
cargo build --release
```

## Contributing & Security
- See [CONTRIBUTING.md](CONTRIBUTING.md) for guidelines on pull requests and bug reports.
- See [SECURITY.md](SECURITY.md) for reporting security issues.
- See [CHANGELOG.md](CHANGELOG.md) for release notes.

## License

Kelp is released under the [MIT License](LICENSE).
The bundled **Inter** font (`assets/fonts/Inter-Variable.woff2`) is licensed under the SIL Open Font License 1.1.

### Built-in Calculator Examples

- `25% of 200`
- `100 c to f`
- `0xff in dec`
