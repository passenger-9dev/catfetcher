<p align="center">
  <img src="assets/catfetcher-icon.png" width="128" alt="CatFetcher icon">
</p>

<h1 align="center">CatFetcher</h1>

<p align="center">
  A fast, native download manager for macOS (and Linux), written in Rust with <a href="https://github.com/emilk/egui">egui</a>.
</p>

<p align="center">
  <img src="docs/screenshots/main.png" width="720" alt="CatFetcher main window">
</p>

<p align="center">
  <img src="docs/screenshots/demo-paste.gif" width="49%" alt="Pasting three links and downloading them">
  <img src="docs/screenshots/demo-grab-links.gif" width="49%" alt="Grab Links collecting files from a web page">
</p>

## Features

**Downloading**
- Split downloads: up to 20 threads per file, with dynamic re-splitting when a part finishes early
- Pause, resume and automatic retry with back-off (1, 2, 4 … 60 s)
- Global and per-download speed limits, plus a smart speed schedule (weekdays and time window)
- Scheduler: start and stop downloads at set times, optionally quit when everything finishes
- Checksum verification (SHA-256 / MD5)
- HTTP proxy support and selectable user agent
- Continue a stopped download from a replacement link (only the file size is compared)
- Disk space check before downloading
- Optional "keep the Mac awake" while downloading, with a notification when done

**Torrents**
- Magnet links and `.torrent` files (`⌘O`, drag and drop, or a watched folder), with a choice of files
- Pause and resume, peer and upload limits, and sharing up to a ratio you set (1.0 by default)
- Create torrents from a file or folder (hidden files are included; the window warns you)

**Adding links**
- Numbered links: `photo[01-20].jpg` adds 20 downloads
- Paste one or many links at once, or drag and drop
- Clipboard link watching
- **Grab Links**: give it a web page and it collects every file link, sorted into Video, Music, Pictures, Archives & apps, Documents and Pages
- Import links from `.txt`, `.html`, `.csv` or `.md`, and export the list

**When a download finishes**
- Extract zip files, or open the file (both off until you turn them on)

**Organising**
- Sidebar with status filters (Downloading, Paused, Scheduled, Finished, Failed)
- Automatic tags by file type (application, movie, music, picture, other) and your own tags
- Favourites and saved views (filter + tag + search)
- Command palette (`⌘K`) with fuzzy search over every action, view, tag and download
- Activity history (bell) and undo for removing downloads (`⌘Z`)
- **Insights** (`⌘2`): total downloaded, average speed, success rate, files per day, space by type, top websites

**Look and accessibility**
- Light, Dark, or Match system appearance; compact or comfortable rows; reduce motion
- Main text colours tested for 4.5:1 contrast, visible focus rings, screen-reader labels on custom controls
- Full keyboard control

<p align="center">
  <img src="docs/screenshots/insights.png" width="49%" alt="Insights view">
  <img src="docs/screenshots/dark.png" width="49%" alt="Dark mode">
</p>

## Install

### Download (macOS 11+, Apple Silicon and Intel)

Get `CatFetcher-<version>-macOS-universal.dmg` (or `.zip`) from the [latest release](https://github.com/passenger-9dev/catfetcher/releases/latest) and drag **CatFetcher** to Applications.

The app is not notarized by Apple yet, so the first time macOS will block it. Either right-click the app → **Open** → **Open**, or run:

```sh
xattr -dr com.apple.quarantine /Applications/CatFetcher.app
```

### Build from source

You need a recent Rust toolchain ([rustup.rs](https://rustup.rs)).

```sh
git clone https://github.com/passenger-9dev/catfetcher.git
cd catfetcher
cargo build --release
./target/release/catfetcher
```

On Linux, egui needs the usual X11/Wayland development libraries for your distribution.

## Keyboard shortcuts

| Keys | Action |
|---|---|
| `⌘K` | Command palette |
| `⌘V` | Add links from the clipboard |
| `⌘F` | Filter the list |
| `⌘\` | Show / hide the sidebar |
| `⌘2` | Insights |
| `↑` `↓` | Move selection |
| `Space` | Start / stop selected |
| `⌘I` | Get info |
| `Delete` | Remove from list |
| `⌘Z` | Undo remove |
| `⌘A` | Select all |
| `Esc` | Clear selection |

## Data

Your download list, settings, tags and activity history are stored locally in the app's data folder (`CatFetcher` under your system's application data directory). Nothing is sent anywhere except for the downloads and torrents you start.

On macOS, passwords entered for protected downloads are kept in your Keychain; ones saved by an older version are moved there the first time you open this one. After an update macOS may ask you to allow access again. If access is refused, a new password is only kept until you quit. On Linux, passwords are still saved in the local list without encryption (readable only by your account).

A user name and password written inside a link or a proxy address are saved as part of it, without encryption.

### Torrents and privacy

Other people in a torrent can see your IP address, and CatFetcher's HTTP proxy setting does **not** apply to torrents. Sharing (seeding) is on by default, as are DHT and local peer discovery. You can change these in Preferences › Torrents.

## Development

```sh
cargo test      # unit tests + a local split-download integration test
cargo clippy
```

`scripts/package-macos.sh` builds the universal `CatFetcher.app` plus `.dmg`/`.zip` into `target/dist`.

`catfetcher --screenshot out.png` renders one frame with demo data and exits. `catfetcher --write-icon icon.png` writes the 1024 px app icon.

## Limitations

- No torrent search, and `.torrent` files cannot be opened from Finder yet
- Only zip files can be extracted
- The smart speed schedule doesn't watch which other apps are running
- Not notarized by Apple yet (see Install)

## Disclaimer

- **Lawful use & copyright:** CatFetcher is a general-purpose download manager and BitTorrent client intended strictly for lawful use (such as open-source software, public-domain media, or files you have the right to download and share). Users are solely responsible for complying with applicable copyright laws, website terms of service, and local regulations.
- **Third-party links & downloaded files:** CatFetcher does not host, index, verify, or endorse any external files or links. Always verify checksums and trust the source before running or extracting downloaded archives or executables.
- **BitTorrent privacy & network exposure:** As noted above, BitTorrent peers can see your IP address, HTTP proxy settings do not apply to BitTorrent traffic, and seeding, DHT, and local peer discovery are enabled by default unless changed in Preferences.
- **Unsigned binaries & no warranty:** Prebuilt macOS releases are not notarized by Apple. This software is provided *"as is"*, without warranty of any kind, express or implied; the author is not liable for data loss, corrupted downloads, or any damages arising from use of the software.

## Credits

Built by [@passenger-9dev](https://github.com/passenger-9dev) together with Claude (Anthropic).

## License

[MIT](LICENSE)
