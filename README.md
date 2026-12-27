# drivevfs

A 100% Rust Linux **Files On-Demand** client for Google Drive built on async `fuse3`, SQLite (WAL), HTTP `Range` chunk caching, resumable writeback uploads, a Unix domain socket IPC layer, a thin CLI, and a native **GTK4 + `libadwaita`** desktop UI with a `ksni` StatusNotifierItem tray—designed to work cleanly across GNOME, **`niri`**, Sway, Hyprland, KDE, and other Linux desktops with zero file manager extensions required.

## Screenshots

GTK4 / `libadwaita` UI captured against a demo IPC daemon under headless Wayland (`sway`; regenerate with `cargo run -p drivevfs-gui --example capture_screenshots`):

### Files Browser (Dark & Light)

![drivevfs Files browser in dark mode](docs/screenshots/files-dark.png)
![drivevfs Files browser in light mode](docs/screenshots/files-light.png)

### Local Folder Backups

![drivevfs Local Folder Backups view](docs/screenshots/backups-dark.png)

### Transfer Activity

![drivevfs Transfer Activity view](docs/screenshots/activity-dark.png)

### 3-Way Conflict Resolution

![drivevfs Conflict resolution view](docs/screenshots/conflicts-dark.png)

### Deletion Confirmation

![drivevfs Pending deletion confirmation view](docs/screenshots/deletions-dark.png)

### Google Account, Move Folder & Cache Settings

![drivevfs Account, move folder, and cache settings view](docs/screenshots/settings-dark.png)

## Architecture & Workspace Layout

```text
drivevfs/
├── .github/workflows/
│   ├── ci.yml                # Clippy, workspace tests, release build, and Nix syntax check
│   └── release.yml           # Native x86_64 & aarch64 release tarballs, SHA256SUMS, release-hashes.json
├── crates/
│   ├── core/                 # CredentialStore trait, Google Drive models, config, disambiguation, .desktop stubs
│   ├── store/                # SQLite WAL metadata mirror, inodes, upload queue, conflicts, pending deletions
│   ├── cache/                # 512 KiB chunk cache, singleflight Range coalescing, dirty staging, LRU eviction
│   ├── mock-gdrive/          # Programmable Google Drive v3 mock HTTP server with fault injection
│   ├── gdrive/               # Google Drive REST v3 client, OAuth2 PKCE loopback flow, oo7 keyring, retry/backoff
│   ├── vfs/                  # Async fuse3::raw::Filesystem (read/writeback, shortcuts, gdoc stubs, delete queue)
│   ├── sync/                 # changes.list poller, resumable upload worker, 3-way conflicts, pin hydration
│   ├── ipc/                  # Unix domain socket newline-delimited JSON IPC protocol, server, and client
│   ├── daemon/               # Multi-account headless daemon binary (`drivevfsd`)
│   ├── cli/                  # Thin CLI binary (`drivevfs`)
│   └── gui/                  # StatusNotifierItem tray (`ksni`) + GTK4/libadwaita UI (`drivevfs-gui`)
├── packaging/
│   ├── systemd/drivevfsd.service
│   ├── desktop/dev.drivevfs.Gui.desktop
│   ├── icons/dev.drivevfs.Gui.svg
│   ├── deb/control
│   ├── rpm/drivevfs.spec
│   └── aur/PKGBUILD
├── scripts/
│   └── update-release-nix.sh # Updates release.nix from a GitHub Release's release-hashes.json
├── flake.nix                 # Pre-built CI binaries (default), source build fallback, Home Manager module
├── release.nix               # Pinned release version, repo, and Nix SRI hashes
└── shell.nix                 # NixOS development shell
```

## Key Features

- **On-demand `fuse3` mount with streaming read-ahead:** Reads only touched 512 KiB chunks via HTTP `Range` requests with singleflight coalescing, sequential read-ahead prefetching, `spawn_blocking` offloaded disk/DB I/O, debounced LRU timestamps, and kernel FUSE cache invalidation (`inval_inode`/`inval_entry`/`delete`) on remote changes.
- **Multi-DE GTK4 / `libadwaita` UI + smart tray:** Responsive `AdwNavigationSplitView` that collapses automatically at narrow tiling widths (`<= 680sp`), Wayland `app_id` matching (`dev.drivevfs.Gui`), bottom account switcher + in-app Google Sign-In dialog, portal-backed `"Move…"` folder chooser, `"Deletions"` confirmation tab, conflict local preview expander, keyboard shortcuts (`Ctrl+F`, `Alt+Left`, `Ctrl+R`/`F5`), persisted color scheme, desktop notifications, and a `ksni` StatusNotifierItem tray that only hides-on-close when a tray host is active.
- **Safe deletion confirmation & offline-added file ingestion:** Files added into the mount directory while `drivevfsd` is stopped are ingested before FUSE mounts and queued for upload. Deleting synced files/folders while mounted pauses remote removal in a `pending_deletions` queue until you explicitly choose **Delete from Drive** or **Restore**.
- **Easy folder relocation:** Move an account's Google Drive mount folder anytime via Settings → **Move…** or `drivevfs move-folder <PATH>`, which unmounts cleanly, relocates any local files, persists `config.toml`, and remounts.
- **Individual local folder backups:** Back up any local folders outside the FUSE mount (such as `~/Documents` or `~/Pictures`) straight into `/Backups/<hostname>/<FolderName>` in **My Drive**, keeping the originals untouched on local disk.
- **100% safe Rust:** All 11 workspace crates build with `[workspace.lints.rust] unsafe_code = "forbid"` and zero `unsafe` blocks in `drivevfs`.
- **Deterministic duplicate handling:** Google Drive allows duplicate sibling names; `drivevfs` disambiguates deterministically by `(created_at, remote_id)` while preserving file extensions and `.desktop` suffixes.
- **Google Docs / Sheets / Slides stubs:** Exposed as read-only `.desktop` link entries synthesized in memory (0 network requests on read), with one-click `"Open in Google Drive"` links across synced items.
- **Shortcuts, Shared with Me, Shared Drives & permissions:** Shortcuts resolve to relative symlinks; virtual folders and read-only remote files enforce `EACCES`/`EROFS`; Shared Drives listing paginates cleanly across all pages.
- **Writeback, atomic editor saves & resumable uploads:** Local edits stage cleanly on disk and upload via Google Drive resumable sessions (256 KiB aligned chunks, inline `401` token refresh, persisted `upload_uri`, `308 Resume Incomplete` recovery, `modifiedTime` preservation, parent-before-child ordering, and exponential backoff). Renaming a local temp file over a synced file updates the original Drive file ID in place.
- **Conflict safety & 3-way resolution:** Pre-upload revision/MD5 checks and incoming `changes.list` divergence detection never overwrite remote edits. Conflicts include a local preview and resolve via `keep-local`, `keep-remote`, or `keep-both`.
- **Non-blocking offline pinning & persistent LRU cache limits:** Recursive folder/file pinning hydrates in the background while protecting `Pinned`, `Dirty`, `Conflict`, and open handles from LRU eviction; watermark changes persist to `config.toml`.
- **Multi-account daemon + live IPC:** `drivevfsd` isolates per-account mount errors, cleans stale `ENOTCONN` mounts, supports live `reload_config` without restarting, and serves `drivevfs` CLI and `drivevfs-gui` over a mode `0600` Unix domain socket with push events.

## What "Cloud Only" Means (FUSE On-Demand File States)

Your Google Drive mount directory is backed by a virtual `fuse3` filesystem rather than a full mirror:

- **Cloud Only:** Only metadata (name, size, timestamps, folder tree) lives in local SQLite — **0 bytes** of file data are stored on disk. Opening or reading the file transparently streams only the touched 512 KiB blocks via HTTP `Range` requests.
- **Cached:** Blocks you have already read are stored locally for instant repeat reads and eligible for automatic LRU eviction back to **Cloud Only** when cache usage crosses the high watermark.
- **Pinned:** Full file content is hydrated locally and protected from LRU eviction so it stays available offline.
- **Dirty:** Local modifications staged on disk and queued for resumable upload to Google Drive (also protected from eviction).

## Local Folder Backups

Google Drive's REST API v3 does **not** allow third-party apps to create device entries inside Google's private **Computers** tab (reserved for the official Windows/macOS client). Instead, `drivevfs` backs up any individual local folders you choose directly into **`/Backups/<hostname>/<FolderName>`** in **My Drive**:

- Your original local folders stay **untouched on disk** completely outside the FUSE mount.
- Periodic scans use `(size, mtime)` fast paths and streaming MD5 checks to upload only new or modified files.
- Backups are **additive by default** (stopping a backup or deleting a local file preserves the cloud copy); pass `--mirror-deletions` on the CLI if you want local deletions routed into the deletion confirmation queue / Drive trash.
- Add or manage backups in the GUI **Backups** tab (**Add Local Folder…**, toggle switch, **Back Up Now**) or via `drivevfs backup`.

## Moving the Folder, Offline-Added Files & Deletion Confirmation

- **Relocating your mount folder:** Use **Settings → Mount Point → Move…** in the GUI (uses `xdg-desktop-portal`) or run `drivevfs move-folder ~/Cloud/GoogleDrive`. The daemon cleanly unmounts, moves local contents if needed, updates `config.toml`, and remounts at the new path. Works both online (via IPC) and offline when `drivevfsd` is stopped.
- **Files added while `drivevfsd` is stopped:** When the daemon is unmounted, your mount directory is a regular local directory. Any files or folders you copy into it while `drivevfsd` is not running are detected and ingested into the upload queue *before* the FUSE mount attaches on the next startup, then synced up to Google Drive.
- **Deleting synced files:** Because synced cloud files only appear inside the FUSE mount while `drivevfsd` runs, deleting a synced file or folder (even offline with no internet) places it in the **Deletions** confirmation queue instead of immediately trashing it on Google Drive. Confirm or undo from the **Deletions** tab (individual or bulk **Restore All** / **Delete All**), desktop notification, or CLI (`drivevfs deletions`, `drivevfs confirm-delete <ID>`, `drivevfs restore-deleted <ID>`). Purely local unsynced (`local:*`) files still delete immediately.

## Using with `niri` & Tiling / Non-GNOME Desktops

`drivevfs` works without GNOME Shell or Nautilus:

- **Responsive narrow columns:** Below `680sp` wide, the sidebar automatically collapses behind a header toggle button (`sidebar-show-symbolic`) so the app fits comfortably inside a tiled `niri`, Sway, or Hyprland column.
- **No ghost hide-to-tray:** Closing the window only hides it to the tray if an active StatusNotifierItem host (e.g., Waybar, AGS, Ironbar, KDE panel) actually accepted the tray icon. Without a tray bar, closing the window exits cleanly.
- **Desktop file & Wayland `app_id`:** `packaging/desktop/dev.drivevfs.Gui.desktop` matches `APP_ID = "dev.drivevfs.Gui"`. Example `niri` window rule (`~/.config/niri/config.kdl`):

```kdl
window-rule {
    match app-id=r"^dev\.drivevfs\.Gui$"
    default-column-width { proportion 0.65; }
}
```

- **Folder picker portal:** Install `xdg-desktop-portal-gtk` alongside your compositor portal so the **Move…** folder dialog opens natively.
- **Keyboard & terminal workflow:** Open any synced file or your mount folder straight from a terminal or launcher via `drivevfs open <PATH>`.

## Building & Installing

### Nix Flake (Pre-Built CI Binaries & Home Manager)

GitHub Actions (`.github/workflows/release.yml`) compiles native `x86_64-linux` and `aarch64-linux` release tarballs and attaches `SHA256SUMS.txt` plus `release-hashes.json` with Nix SRI hashes.

- `packages.<sys>.default` / `drivevfs-bin`: fetches the pre-built CI tarball from `release.nix` and patches it with `autoPatchelfHook` + `wrapGAppsHook4`.
- `packages.<sys>.drivevfs-src`: builds directly from local source (`Cargo.lock`). Use this before pushing a tagged GitHub Release (or while `release.nix` still holds placeholder hashes).
- `devShells.<sys>.default`: full Rust + GTK4 + `libadwaita` + `fuse3` development shell.

> **Note:** `release.nix` ships with `OWNER/drivevfs` and placeholder SRI hashes until you publish a tagged release (e.g. `v0.1.0`) on GitHub, then run:
> ```bash
> ./scripts/update-release-nix.sh <owner/repo> v0.1.0
> ```

Example flake / Home Manager usage:

```nix
{
  inputs.drivevfs.url = "github:<owner>/drivevfs";

  outputs = { home-manager, drivevfs, ... }: {
    homeConfigurations.user = home-manager.lib.homeManagerConfiguration {
      modules = [
        drivevfs.homeManagerModules.default
        {
          services.drivevfs = {
            enable = true;
            # Use drivevfs.packages.${system}.drivevfs-src to build from source instead.
            enableTray = true;
            trayOnly = true;
          };
        }
      ];
    };
  };
}
```

On NixOS, `homeManagerModules.default` and the flake wrapper preserve `/run/wrappers/bin` ahead of the store `fuse3` package so unprivileged mounts use the setuid `/run/wrappers/bin/fusermount3` wrapper.

### Standard Linux (From Source)

Prerequisites: Rust toolchain (`cargo`, `rustc`), `gcc`, `pkg-config`, `gtk4` dev headers (`gtk4 >= 4.14`), `libadwaita` dev headers (`libadwaita >= 1.5`), and runtime `fuse3` (`fusermount3`).

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Or enter the Nix development shell with `nix develop` or `nix-shell shell.nix`.

The built binaries are:
- `target/debug/drivevfsd` (headless FUSE + sync + IPC daemon)
- `target/debug/drivevfs` (CLI client)
- `target/debug/drivevfs-gui` (GTK4/`libadwaita` window + `ksni` system tray)

## Google OAuth Costs & Setup (Bring Your Own Client ID)

**You do not need to pay any fee to use `drivevfs` yourself.**

- **Personal / Open-Source (Free — \$0):** Create your own Google Cloud Desktop OAuth Client ID and keep the OAuth consent screen in **Testing** mode (up to 100 listed test users). Google charges nothing for this and does **not** require a security audit.
  - *Caveat:* For personal `@gmail.com` accounts in Testing mode, Google expires refresh tokens after **7 days**, requiring a quick re-login once a week.
- **Google Workspace Internal (Free — \$0, no 7-day expiry):** If you use Google Workspace, setting the consent screen to **Internal** avoids both the 7-day expiry and external verification.
- **Public / Commercial App (Paid CASA Tier 2 audit):** Google only requires its annual paid **CASA Tier 2** security assessment (typically ~\$500–\$1,500+/yr) if a developer publishes a *verified public* app requesting the restricted `drive` scope for arbitrary external Google users.

Setup steps:

1. In Google Cloud Console, create a project and enable the **Google Drive API**.
2. Configure the OAuth consent screen (**Testing** mode with your account as a test user, or **Internal** on Google Workspace).
3. Create an **OAuth 2.0 Client ID** of type **Desktop app**.
4. Log in with the CLI (or click **+** at the bottom of the GUI sidebar):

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
drivevfs open [PATH] [--account <ID>]
drivevfs backup list [--account <ID>] [--json]
drivevfs backup add <LOCAL_PATH> [--remote-path <PATH>] [--mirror-deletions] [--account <ID>]
drivevfs backup remove <BACKUP_ID> [--account <ID>]
drivevfs backup enable <BACKUP_ID> [--account <ID>]
drivevfs backup disable <BACKUP_ID> [--account <ID>]
drivevfs backup run [--account <ID>]
drivevfs move-folder <NEW_PATH> [--account <ID>]
drivevfs pin <PATH> [-r|--recursive] [--account <ID>]
drivevfs unpin <PATH> [-r|--recursive] [--account <ID>]
drivevfs transfers [--account <ID>] [--json]
drivevfs conflicts [--account <ID>] [--json]
drivevfs resolve <CONFLICT_ID> --strategy <keep-local|keep-remote|keep-both> [--account <ID>]
drivevfs deletions [--account <ID>] [--json]
drivevfs confirm-delete <DELETION_ID> [--account <ID>]
drivevfs restore-deleted <DELETION_ID> [--account <ID>]
drivevfs cache stats [--account <ID>] [--json]
drivevfs cache prune [--target-mb <N>] [--account <ID>]
drivevfs cache limit --high-mb <N> --low-mb <N>
drivevfs sync-now [--account <ID>]
drivevfs pause [--account <ID>]
drivevfs resume [--account <ID>]
```

Global flags: `--config <PATH>`, `--socket <PATH>`, `--json`.
