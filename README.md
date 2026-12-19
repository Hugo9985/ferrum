# Ferrum

A lightweight, hardened browser shell in Rust. It uses the system WebView
through `wry` + `tao` (WebKitGTK on Linux, WebView2 on Windows, WKWebView on
macOS) behind a Proton-style UI.

## Download

Prebuilt binaries are on the [Releases page](https://github.com/Hugo9985/ferrum/releases).

Each release has archives for Windows x64, Linux x64 and macOS (Apple
silicon), built by GitHub Actions (`.github/workflows/release.yml`), plus
`SHA256SUMS`.

- **Windows:** unzip and run `ferrum.exe`. If the folder contains
  `WebView2Loader.dll`, keep it next to the exe. Needs the WebView2 runtime
  (included in Windows 11).
- **Linux:** extract and run `ferrum`. Needs WebKitGTK 4.1
  (`libwebkit2gtk-4.1-0`).
- **macOS:** extract and run `ferrum`. The binary is unsigned, so macOS asks
  for confirmation on first launch (right-click, then Open).

## Build

Linux (Debian/Ubuntu) system libraries:

```bash
sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libxdo-dev
```

Windows needs the MSVC build tools and the WebView2 runtime (preinstalled on
Windows 11). macOS needs the Xcode command-line tools.

```bash
cargo build --release
```

```bash
./target/release/ferrum
```

An optional first argument opens an http(s) URL:

```bash
./target/release/ferrum https://example.org
```

```bash
cargo test
```

## Layout

| File | Role |
|---|---|
| `src/main.rs` | Startup: crypto provider, profile, proxy, event loop |
| `src/browser.rs` | Windows, views (chrome / tabs / overlay / sidebar), event dispatch |
| `src/security.rs` | URL resolution, navigation gate, typed IPC parsing, filename sanitizing |
| `src/net.rs` | Loopback filtering proxy, DNS-over-HTTPS resolver, HTTPS-only policy |
| `src/adblock.rs` | EasyList/EasyPrivacy engine, built-in rules, tracking-parameter stripping |
| `src/storage.rs` | SQLite history, bookmarks, top sites, per-site shield exceptions |
| `src/config.rs` | Settings, Proton theme tokens, atomic file writes, profile paths |
| `src/state.rs` | Tab model: lazy loading, suspension, pinning, reopen-closed |
| `src/downloads.rs` | Quarantined downloads that need an explicit Keep |
| `src/shortcuts.rs` | Keyboard shortcut table |
| `src/content_scripts.rs` | Status pill, link cleaner, cosmetic filtering, reader view |
| `src/ui/` | Browser chrome, popups, icons and `about:` pages (served with strict CSP) |

## Profile location

- Linux: `~/.local/share/ferrum`
- Windows: `%APPDATA%\Ferrum\Ferrum\data`
- macOS: `~/Library/Application Support/org.Ferrum.Ferrum`

Private windows write nothing to disk.
