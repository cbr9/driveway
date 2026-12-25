# drivevfs

A 100% Rust **Files On-Demand** client for Google Drive on **Linux** (async `fuse3`) and **macOS** (zero-FUSE loopback NFSv3 via built-in `/sbin/mount_nfs`), with SQLite (WAL), HTTP `Range` chunk caching, resumable writeback uploads, a Unix domain socket IPC layer, a thin CLI, and an `iced` desktop UI + native system tray—with zero file manager extensions.

## Architecture & Workspace Layout

```text
drivevfs/
├── crates/
│   ├── core/             # CloudProvider & CredentialStore traits, domain models, config (VfsBackend), disambiguation, .desktop/.webloc stubs, platform opener
│   ├── store/            # SQLite WAL metadata mirror, stable inode allocation, upload queue (with debounce delay), conflicts table
│   ├── cache/            # 512 KiB chunk cache, singleflight Range coalescing, dirty staging, LRU eviction
│   ├── mock-gdrive/      # Programmable Google Drive v3 mock HTTP server with fault injection
│   ├── provider-gdrive/  # Google Drive REST v3 client, OAuth2 PKCE loopback flow, oo7 (Linux) / Keychain (macOS), retry/backoff
│   ├── vfs/              # Linux async fuse3::raw::Filesystem + cross-platform nfsserve loopback NFSv3 server & unified VfsMountHandle
│   ├── sync/             # changes.list poller, resumable upload worker, 3-way conflict resolution, pin hydration
│   ├── ipc/              # Unix domain socket newline-delimited JSON IPC protocol, server, and client
│   ├── daemon/           # Multi-account headless daemon binary (`drivevfsd`)
│   ├── cli/              # Thin CLI binary (`drivevfs`)
│   └── gui/              # StatusNotifierItem (`ksni`, Linux) / menu bar (`tray-icon`, macOS) + management GUI (`iced`, tiny-skia)
├── packaging/
│   ├── systemd/drivevfsd.service
│   ├── macos/dev.drivevfs.daemon.plist
│   ├── desktop/drivevfs-gui.desktop
│   ├── deb/control
│   ├── rpm/drivevfs.spec
│   └── aur/PKGBUILD
└── shell.nix             # NixOS development shell
```

## Key Features

- **On-demand virtual filesystem (Linux `fuse3`, macOS zero-FUSE NFSv3):** Reads only the touched 512 KiB chunks using HTTP `Range` requests with singleflight coalescing so thumbnailers and partial reads never trigger full-file downloads. On macOS, `drivevfsd` serves a pure-Rust loopback NFSv3 endpoint (`nfsserve`) mounted with Apple's built-in `/sbin/mount_nfs`—no macFUSE or kernel extensions required.
- **Deterministic duplicate handling:** Google Drive allows duplicate sibling names; `drivevfs` disambiguates deterministically by `(created_at, remote_id)` while preserving file extensions and `.desktop`/`.webloc` suffixes.
- **Google Docs / Sheets / Slides stubs:** Exposed as read-only `.desktop` link files on Linux and `.webloc` XML plist files on macOS, synthesized in memory (0 network requests on read).
- **Shortcuts, Shared with Me, Shared Drives & permissions:** Shortcuts resolve to relative symlinks; virtual folders and read-only remote files enforce `EACCES`/`EROFS` (`NFS3ERR_ACCES`/`NFS3ERR_ROFS` on NFS).
- **Writeback & resumable uploads:** Local edits stage cleanly on disk (with 2-second write coalescing debounce on live NFS mounts and empty-file creation support) and upload via Google Drive resumable sessions with persisted `upload_uri`, `308 Resume Incomplete` offset recovery, parent-before-child ordering, and exponential backoff on `429`/`5xx`/offline conditions.
- **Conflict safety & 3-way resolution:** Pre-upload revision/MD5 checks and incoming `changes.list` divergence detection never overwrite remote edits. Conflicts resolve via `keep-local`, `keep-remote`, or `keep-both`.
- **Offline pinning & LRU cache limits:** Recursive folder/file pinning hydrates files offline and protects `Pinned`, `Dirty`, `Conflict`, and open handles from LRU eviction.
- **Multi-account daemon + IPC:** `drivevfsd` manages multiple configured accounts and serves `drivevfs` CLI and `drivevfs-gui` over a mode `0600` Unix domain socket.
- **Open-core provider boundary:** Everything above `crates/provider-gdrive` depends only on `drivevfs_core::provider::CloudProvider`, ready for future providers (OneDrive, Dropbox, S3) and commercial verified OAuth builds.

## Building & Testing

### Standard Linux

Prerequisites: Rust toolchain (`cargo`, `rustc`), `gcc`, `pkg-config`, and runtime `fuse3` (`fusermount3`).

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

### macOS (Zero-FUSE)

Prerequisites: Rust toolchain (`rustup`) and Xcode Command Line Tools (`xcode-select --install`). No macFUSE, kernel extensions, or system security policy changes are required—`fuse3`, `oo7`, and `ksni` are Linux-only dependencies and are excluded from macOS builds automatically.

```bash
cargo build --workspace --release
cargo test --workspace
```

#### Backend selection (`config.toml`)

The optional `vfs_backend` setting controls which filesystem backend `drivevfsd` mounts:

```toml
# "auto" (default): fuse3 on Linux, loopback NFSv3 on macOS
# "nfs":  pure-Rust loopback NFSv3 server via /sbin/mount_nfs (or mount -t nfs)
# "fuse3": async fuse3 (Linux only)
vfs_backend = "auto"
```

#### Credentials on macOS

By default, `drivevfs` stores OAuth tokens in the **macOS Keychain** (`security-framework`, service `dev.drivevfs.oauth`). Pass `--file-keyring` to `drivevfs login` if you prefer a mode `0600` local credential file instead.

#### Running as a `launchd` LaunchAgent

```bash
sudo install -m 755 target/release/drivevfsd /usr/local/bin/drivevfsd
install -Dm644 packaging/macos/dev.drivevfs.daemon.plist ~/Library/LaunchAgents/dev.drivevfs.daemon.plist
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.drivevfs.daemon.plist
```

To inspect logs or stop the agent:

```bash
tail -f /tmp/drivevfsd.log /tmp/drivevfsd.err.log
launchctl bootout gui/$(id -u) ~/Library/LaunchAgents/dev.drivevfs.daemon.plist
```

> **Note on menu bar tray (macOS):** AppKit requires `NSStatusItem` menus to run on the main thread event loop, so `drivevfs-gui` initializes the native `tray-icon` menu bar item inside `iced`'s main loop (instead of a background thread).

The built binaries are:
- `target/debug/drivevfsd` (headless VFS + sync + IPC daemon)
- `target/debug/drivevfs` (CLI client)
- `target/debug/drivevfs-gui` (desktop management window + native tray icon)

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

Add `--account work --mount ~/GoogleDrive-Work` to configure additional accounts. Add `--file-keyring` if a Freedesktop Secret Service / KWallet daemon (`oo7` on Linux) or macOS Keychain is unavailable.

## Running as a `systemd --user` Service (Linux)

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
drivevfs-gui --tray-only  # System tray only (Linux; opens main loop with tray on macOS)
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
