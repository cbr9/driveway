# drivevfs

A 100% Rust Linux **Files On-Demand** client for Google Drive built on async `fuse3`, SQLite (WAL), HTTP `Range` chunk caching, resumable writeback uploads, a Unix domain socket IPC layer, a thin CLI, and a native GNOME **GTK4 + `libadwaita`** desktop UI with a `ksni` StatusNotifierItem tray—zero file manager extensions required.

## Screenshots

Native GNOME GTK4 / `libadwaita` UI captured against a demo IPC daemon (regenerate with `cargo run -p drivevfs-gui --example capture_screenshots` under a Wayland compositor):

### Files Browser (Dark & Light)

![drivevfs Files browser in dark mode](docs/screenshots/files-dark.png)
![drivevfs Files browser in light mode](docs/screenshots/files-light.png)

### Transfer Activity

![drivevfs Transfer Activity view](docs/screenshots/activity-dark.png)

### 3-Way Conflict Resolution

![drivevfs Conflict resolution view](docs/screenshots/conflicts-dark.png)

### Google Account & Cache Settings

![drivevfs Account and cache settings view](docs/screenshots/settings-dark.png)

## Architecture & Workspace Layout

```text
drivevfs/
├── crates/
│   ├── core/             # CredentialStore trait, Google Drive domain models, config, disambiguation, .desktop stubs
│   ├── store/            # SQLite WAL metadata mirror, stable inode allocation, upload queue, conflicts table
│   ├── cache/            # 512 KiB chunk cache, singleflight Range coalescing, dirty staging, LRU eviction
│   ├── mock-gdrive/      # Programmable Google Drive v3 mock HTTP server with fault injection
│   ├── gdrive/           # Google Drive REST v3 client, OAuth2 PKCE loopback flow, oo7 keyring, retry/backoff
│   ├── vfs/              # Async fuse3::raw::Filesystem (read/writeback, shortcuts, gdoc stubs, permissions)
│   ├── sync/             # changes.list poller, resumable upload worker, 3-way conflict resolution, pin hydration
│   ├── ipc/              # Unix domain socket newline-delimited JSON IPC protocol, server, and client
│   ├── daemon/           # Multi-account headless daemon binary (`drivevfsd`)
│   ├── cli/              # Thin CLI binary (`drivevfs`)
│   └── gui/              # StatusNotifierItem tray (`ksni`) + native GNOME GTK4/libadwaita UI (`drivevfs-gui`)
├── packaging/
│   ├── systemd/drivevfsd.service
│   ├── desktop/drivevfs-gui.desktop
│   ├── deb/control
│   ├── rpm/drivevfs.spec
│   └── aur/PKGBUILD
└── shell.nix             # NixOS development shell
```

## Key Features

- **On-demand `fuse3` mount:** Reads only the touched 512 KiB chunks using HTTP `Range` requests with singleflight coalescing so thumbnailers and partial reads never trigger full-file downloads.
- **Native GNOME desktop UI:** Built in Rust with `gtk4` + `libadwaita` (`AdwNavigationSplitView`, `AdwHeaderBar`, `boxed-list` `AdwActionRow`s, `AdwPreferencesPage`, `AdwToastOverlay`, native symbolic icons, and automatic GNOME light/dark/accent theming via `AdwStyleManager`), paired with a `ksni` StatusNotifierItem tray icon.
- **Deterministic duplicate handling:** Google Drive allows duplicate sibling names; `drivevfs` disambiguates deterministically by `(created_at, remote_id)` while preserving file extensions and `.desktop` suffixes.
- **Google Docs / Sheets / Slides stubs:** Exposed as read-only `.desktop` link entries synthesized in memory (0 network requests on read).
- **Shortcuts, Shared with Me, Shared Drives & permissions:** Shortcuts resolve to relative symlinks; virtual folders and read-only remote files enforce `EACCES`/`EROFS`.
- **Writeback & resumable uploads:** Local edits stage cleanly on disk and upload via Google Drive resumable sessions with persisted `upload_uri`, `308 Resume Incomplete` offset recovery, parent-before-child ordering, and exponential backoff on `429`/`5xx`/offline conditions.
- **Conflict safety & 3-way resolution:** Pre-upload revision/MD5 checks and incoming `changes.list` divergence detection never overwrite remote edits. Conflicts resolve via `keep-local`, `keep-remote`, or `keep-both`.
- **Offline pinning & LRU cache limits:** Recursive folder/file pinning hydrates files offline and protects `Pinned`, `Dirty`, `Conflict`, and open handles from LRU eviction.
- **Multi-account daemon + IPC:** `drivevfsd` manages multiple configured accounts and serves `drivevfs` CLI and `drivevfs-gui` over a mode `0600` Unix domain socket.
- **Bring-your-own Google OAuth + Secret Service keyring:** Authenticates directly against Google Drive with the desktop PKCE loopback flow and stores refresh tokens in Freedesktop Secret Service / KWallet via `oo7` (with optional file-keyring fallback).

## Building & Testing

### Standard Linux

Prerequisites: Rust toolchain (`cargo`, `rustc`), `gcc`, `pkg-config`, `gtk4` dev headers (`gtk4 >= 4.14`), `libadwaita` dev headers (`libadwaita >= 1.5`), and runtime `fuse3` (`fusermount3`).

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

### NixOS

```bash
nix-shell shell.nix
cargo build --workspace
cargo test --workspace
```

The built binaries are:
- `target/debug/drivevfsd` (headless FUSE + sync + IPC daemon)
- `target/debug/drivevfs` (CLI client)
- `target/debug/drivevfs-gui` (native GNOME GTK4/`libadwaita` window + `ksni` system tray)

## Open-Source Setup (Bring Your Own Google OAuth Client ID)

1. In Google Cloud Console, create a project and enable the **Google Drive API**.
2. Configure the OAuth consent screen and add your Google account as a test user (avoids requiring Google's paid CASA Tier 2 audit for personal open-source use).
3. Create an **OAuth 2.0 Client ID** of type **Desktop app**.
4. Log in with the CLI:

```bash
drivevfs login \
  --client-id "<YOUR_CLIENT_ID>.apps.googleusercontent.com" \
  --client-secret "<OPTIONAL_CLIENT_SECRET>" \
  --mount ~/GoogleDrive
```

Add `--account work --mount ~/GoogleDrive-Work` to configure additional accounts. Add `--file-keyring` if a Freedesktop Secret Service / KWallet daemon (`oo7`) is unavailable.

## Running as a `systemd --user` Service

```bash
install -Dm644 packaging/systemd/drivevfsd.service ~/.config/systemd/user/drivevfsd.service
systemctl --user daemon-reload
systemctl --user enable --now drivevfsd.service
```

Check logs with:

```bash
journalctl --user -u drivevfsd.service -f
```

For the system tray and GUI:

```bash
drivevfs-gui              # Window + system tray
drivevfs-gui --tray-only  # System tray only
drivevfs-gui --no-tray    # Window only
```

## CLI Reference

```text
drivevfs login --client-id <ID> [--client-secret <SECRET>] [--mount <PATH>] [--account <ID>] [--file-keyring]
drivevfs logout [--account <ID>]
drivevfs status [--account <ID>] [--json]
drivevfs ls [PATH] [--account <ID>] [--json]
drivevfs pin <PATH> [-r|--recursive] [--account <ID>]
drivevfs unpin <PATH> [-r|--recursive] [--account <ID>]
drivevfs transfers [--account <ID>] [--json]
drivevfs conflicts [--account <ID>] [--json]
drivevfs resolve <CONFLICT_ID> --strategy <keep-local|keep-remote|keep-both> [--account <ID>]
drivevfs cache stats [--account <ID>] [--json]
drivevfs cache prune [--target-mb <N>] [--account <ID>]
drivevfs cache limit --high-mb <N> --low-mb <N>
drivevfs sync-now [--account <ID>]
drivevfs pause [--account <ID>]
drivevfs resume [--account <ID>]
```

Global flags: `--config <PATH>`, `--socket <PATH>`, `--json`.
