<div align="center">
  <img src="assets/logo.png" alt="Kelp Logo" width="96" />

  <h1>Kelp</h1>

  <p>
    A fast, lightweight launcher for Windows.
    <br />
    Find anything. Open anything. Get out of the way.
  </p>

  <p>
    <a href="https://kelp-launcher.vercel.app/">Website</a>
    &nbsp; · &nbsp;
    <a href="https://github.com/Vibbudu/kelp/releases">Download</a>
    &nbsp; · &nbsp;
    <a href="https://youtu.be/buaemA1Ilvk">Watch Demo</a>
    &nbsp; · &nbsp;
    <a href="https://github.com/Vibbudu/kelp/issues">Issues</a>
  </p>

  <p>
    <img src="https://img.shields.io/badge/version-2.2.0-blue" alt="Version 2.2.0" />
    <img src="https://img.shields.io/badge/platform-Windows-brightgreen" alt="Windows" />
    <img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT" />
  </p>

  <br />

  <a href="https://youtu.be/buaemA1Ilvk">
    <img src="assets/preview.jpg" alt="Kelp Demo Video" width="760" />
  </a>
  <br />
  <sub><a href="https://youtu.be/buaemA1Ilvk">Watch "windows is way too slow... so I built kelp" on YouTube</a></sub>
</div>

---

## About

Kelp is a keyboard-driven launcher for Windows written in Rust.

Press `Alt + Space`, type what you need, and hit `Enter`. It indexes your apps and files in real time, learns from what you open, and stays out of your way when you're done.

## Downloads

Grab the latest Windows installer from the [Releases](https://github.com/Vibbudu/kelp/releases) page.

## Features

* Fast fuzzy, acronym, prefix, and typo-tolerant search
* Application, UWP/Store app, and file indexing with real-time file watching
* Extension and category filters (`.pdf`, `images`, `music`, `code`)
* Usage-based result ranking
* Built-in calculator, percentage math, base conversion, and unit conversion
* Clipboard history (`clip`, `cb`, `clip clear`)
* Window switcher (`win`) and process killer (`kill`)
* Quick developer tools (`uuid`, `now`/`epoch`, `base64`, `url`, color conversion, `pw`, `count`)
* Windows settings, theme switching, media transport controls, and power timers
* Customizable hotkey, web shortcuts, bang search (`!b`), search paths, and exclusions
* System tray integration and low memory footprint

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| `Alt + Space` | Toggle Kelp (customizable in Settings) |
| `↑` `↓` | Navigate results |
| `Enter` | Open / run selected item |
| `Ctrl + 1`..`9` | Quick-launch top results |
| `Ctrl + C` | Copy selected result value or path |
| `→` | Open file actions / preview / timer panel |
| `←` | Go back from actions or folder view |
| `Ctrl + Space` / `←` / `→` | Control media playback (when search bar is empty) |
| `Esc` | Clear query, go back, or close Kelp |

## Development

Kelp is built for Windows using Rust, `tao`, `wry`, and SQLite.

### Requirements

* Windows 10 or later
* Rust and Cargo

### Build

```bash
git clone https://github.com/Vibbudu/kelp.git
cd kelp
cargo run
```

For a release build:

```bash
cargo build --release
```

## Contributing

Contributions, ideas, and bug reports are welcome.

Open an issue or submit a pull request to get involved.

## License

Kelp is released under the MIT License.
