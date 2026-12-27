{
  description = "driveway — Linux on-demand Google Drive FUSE client (pre-built CI binaries + source build)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      release = import ./release.nix;
      supportedSystems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = nixpkgs.lib.genAttrs supportedSystems;

      mkRuntimeLibs = pkgs: with pkgs; [
        stdenv.cc.cc.lib
        glibc
        fuse3
        gtk4
        libadwaita
        glib
        cairo
        pango
        gdk-pixbuf
        graphene
        wayland
        libxkbcommon
        fontconfig
        freetype
        expat
        dbus
      ];

      mkDrivewayBin = pkgs: system:
        let
          asset = release.assets.${system};
          runtimeLibs = mkRuntimeLibs pkgs;
        in
        pkgs.stdenv.mkDerivation {
          pname = "driveway-bin";
          version = release.version;

          src = pkgs.fetchurl {
            url = "https://github.com/${release.repo}/releases/download/v${release.version}/${asset.artifact}";
            hash = asset.hash;
          };

          nativeBuildInputs = with pkgs; [
            autoPatchelfHook
            wrapGAppsHook4
            makeWrapper
          ];

          buildInputs = runtimeLibs;

          dontWrapGApps = true;

          installPhase = ''
            runHook preInstall

            install -Dm755 bin/drivewayd "$out/bin/drivewayd"
            install -Dm755 bin/driveway "$out/bin/driveway"
            install -Dm755 bin/driveway-gui "$out/bin/driveway-gui"

            install -Dm644 share/applications/dev.driveway.Gui.desktop \
              "$out/share/applications/dev.driveway.Gui.desktop"
            install -Dm644 share/icons/hicolor/scalable/apps/dev.driveway.Gui.svg \
              "$out/share/icons/hicolor/scalable/apps/dev.driveway.Gui.svg"
            install -Dm644 lib/systemd/user/drivewayd.service \
              "$out/lib/systemd/user/drivewayd.service"

            substituteInPlace "$out/share/applications/dev.driveway.Gui.desktop" \
              --replace-fail "Exec=driveway-gui" "Exec=$out/bin/driveway-gui"
            substituteInPlace "$out/lib/systemd/user/drivewayd.service" \
              --replace-fail "ExecStart=/usr/bin/drivewayd" "ExecStart=$out/bin/drivewayd"

            runHook postInstall
          '';

          # Keep --suffix PATH on drivewayd so NixOS /run/wrappers/bin/fusermount3 (setuid)
          # takes precedence over the non-setuid store binary.
          postFixup = ''
            wrapProgram "$out/bin/driveway-gui" \
              "''${gappsWrapperArgs[@]}" \
              --suffix PATH : "${pkgs.lib.makeBinPath [ pkgs.xdg-utils ]}"
            wrapProgram "$out/bin/drivewayd" \
              --suffix PATH : "${pkgs.lib.makeBinPath [ pkgs.fuse3 ]}"
            wrapProgram "$out/bin/driveway" \
              --suffix PATH : "${pkgs.lib.makeBinPath [ pkgs.xdg-utils ]}"
          '';

          meta = with pkgs.lib; {
            description = "On-demand Google Drive FUSE client for Linux written in Rust (pre-built binary)";
            homepage = "https://github.com/${release.repo}";
            license = licenses.asl20;
            platforms = supportedSystems;
            mainProgram = "driveway-gui";
          };
        };

      mkDrivewaySrc = pkgs:
        let
          runtimeLibs = mkRuntimeLibs pkgs;
        in
        pkgs.rustPlatform.buildRustPackage {
          pname = "driveway";
          version = release.version;
          src = ./.;

          cargoLock = {
            lockFile = ./Cargo.lock;
          };

          nativeBuildInputs = with pkgs; [
            pkg-config
            wrapGAppsHook4
            makeWrapper
          ];

          buildInputs = runtimeLibs;

          dontWrapGApps = true;

          postInstall = ''
            install -Dm644 packaging/desktop/dev.driveway.Gui.desktop \
              "$out/share/applications/dev.driveway.Gui.desktop"
            install -Dm644 packaging/icons/dev.driveway.Gui.svg \
              "$out/share/icons/hicolor/scalable/apps/dev.driveway.Gui.svg"
            install -Dm644 packaging/systemd/drivewayd.service \
              "$out/lib/systemd/user/drivewayd.service"

            substituteInPlace "$out/share/applications/dev.driveway.Gui.desktop" \
              --replace-fail "Exec=driveway-gui" "Exec=$out/bin/driveway-gui"
            substituteInPlace "$out/lib/systemd/user/drivewayd.service" \
              --replace-fail "ExecStart=/usr/bin/drivewayd" "ExecStart=$out/bin/drivewayd"
          '';

          # Keep --suffix PATH on drivewayd so NixOS /run/wrappers/bin/fusermount3 (setuid)
          # takes precedence over the non-setuid store binary.
          postFixup = ''
            wrapProgram "$out/bin/driveway-gui" \
              "''${gappsWrapperArgs[@]}" \
              --suffix PATH : "${pkgs.lib.makeBinPath [ pkgs.xdg-utils ]}"
            wrapProgram "$out/bin/drivewayd" \
              --suffix PATH : "${pkgs.lib.makeBinPath [ pkgs.fuse3 ]}"
            wrapProgram "$out/bin/driveway" \
              --suffix PATH : "${pkgs.lib.makeBinPath [ pkgs.xdg-utils ]}"
          '';

          meta = with pkgs.lib; {
            description = "On-demand Google Drive FUSE client for Linux written in Rust (built from source)";
            homepage = "https://github.com/${release.repo}";
            license = licenses.asl20;
            platforms = supportedSystems;
            mainProgram = "driveway-gui";
          };
        };
    in
    {
      packages = forAllSystems (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          driveway-bin = mkDrivewayBin pkgs system;
          driveway-src = mkDrivewaySrc pkgs;
        in
        {
          default = driveway-bin;
          inherit driveway-bin driveway-src;
        });

      apps = forAllSystems (system:
        let
          pkg = self.packages.${system}.default;
        in
        {
          default = {
            type = "app";
            program = "${pkg}/bin/driveway-gui";
          };
          driveway = {
            type = "app";
            program = "${pkg}/bin/driveway";
          };
          drivewayd = {
            type = "app";
            program = "${pkg}/bin/drivewayd";
          };
          driveway-gui = {
            type = "app";
            program = "${pkg}/bin/driveway-gui";
          };
        });

      devShells = forAllSystems (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.mkShell {
            nativeBuildInputs = with pkgs; [
              rustc
              cargo
              clippy
              rustfmt
              gcc
              pkg-config
            ];

            buildInputs = with pkgs; [
              fuse3
              gtk4
              libadwaita
              wayland
              libxkbcommon
              expat
              fontconfig
              freetype
            ];

            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (with pkgs; [
              wayland
              libxkbcommon
            ]);
          };
        });

      homeManagerModules.default = { config, lib, pkgs, ... }:
        let
          cfg = config.services.driveway;
          tomlFormat = pkgs.formats.toml { };
          filterNulls = val:
            if builtins.isAttrs val then
              lib.filterAttrs (_: v: v != null) (lib.mapAttrs (_: filterNulls) val)
            else if builtins.isList val then
              map filterNulls val
            else
              val;
          cleanedRaw = filterNulls cfg.settings;
          cleanedSettings =
            if (cleanedRaw.accounts or [ ]) == [ ] then
              builtins.removeAttrs cleanedRaw [ "accounts" ]
            else
              cleanedRaw;
          backupFolderModule = lib.types.submodule {
            freeformType = tomlFormat.type;
            options = {
              id = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                description = "Optional stable backup identifier (auto-generated from local_path when omitted).";
              };
              local_path = lib.mkOption {
                type = lib.types.str;
                description = "Local directory path outside the FUSE mount to back up.";
              };
              remote_path = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                description = "Destination path inside My Drive (defaults to /Backups/<hostname>/<folder>).";
              };
              enabled = lib.mkOption {
                type = lib.types.nullOr lib.types.bool;
                default = null;
                description = "Whether this backup folder is active.";
              };
              mirror_deletions = lib.mkOption {
                type = lib.types.nullOr lib.types.bool;
                default = null;
                description = "Route deleted local files into the Deletions confirmation queue.";
              };
              excludes = lib.mkOption {
                type = lib.types.nullOr (lib.types.listOf lib.types.str);
                default = null;
                description = ".gitignore-style glob patterns to exclude from backup.";
              };
            };
          };
          accountModule = lib.types.submodule {
            freeformType = tomlFormat.type;
            options = {
              id = lib.mkOption {
                type = lib.types.str;
                description = "Account identifier (used for keyring lookup and data/cache subdirectories).";
              };
              email = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                description = "Optional display email address.";
              };
              mount_point = lib.mkOption {
                type = lib.types.str;
                description = "Local FUSE mount directory path for this Google Drive account.";
              };
              oauth_client_id = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                description = "Google OAuth 2.0 Desktop Client ID (or use oauth_client_id_file).";
              };
              oauth_client_id_file = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                description = "Path to a file containing the Google OAuth Client ID (e.g. sops-nix / agenix secret).";
              };
              oauth_client_secret = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                description = "Optional Google OAuth Client Secret (or use oauth_client_secret_file).";
              };
              oauth_client_secret_file = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                description = "Path to a file containing the optional Google OAuth Client Secret.";
              };
              api_base_url = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                description = "Override Google Drive API base URL.";
              };
              oauth_base_url = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                description = "Override Google OAuth token base URL.";
              };
              include_shared_drives = lib.mkOption {
                type = lib.types.nullOr lib.types.bool;
                default = null;
                description = "Expose Team / Shared Drives under /Shared Drives.";
              };
              include_shared_with_me = lib.mkOption {
                type = lib.types.nullOr lib.types.bool;
                default = null;
                description = "Expose shared items under /Shared with Me.";
              };
              read_only = lib.mkOption {
                type = lib.types.nullOr lib.types.bool;
                default = null;
                description = "Mount this account read-only.";
              };
              use_file_keyring = lib.mkOption {
                type = lib.types.nullOr lib.types.bool;
                default = null;
                description = "Store OAuth tokens in mode-0600 files instead of Secret Service / KWallet.";
              };
              confirm_deletions = lib.mkOption {
                type = lib.types.nullOr lib.types.bool;
                default = null;
                description = "Hold local deletions in the Deletions queue before trashing on Drive.";
              };
              backup_folders = lib.mkOption {
                type = lib.types.nullOr (lib.types.listOf backupFolderModule);
                default = null;
                description = "Local directories outside the FUSE mount to back up to My Drive.";
              };
            };
          };
        in
        {
          options.services.driveway = {
            enable = lib.mkEnableOption "driveway Google Drive FUSE daemon";

            package = lib.mkOption {
              type = lib.types.package;
              default = self.packages.${pkgs.system}.default;
              description = "driveway package to install (use driveway-src to build locally).";
            };

            enableTray = lib.mkOption {
              type = lib.types.bool;
              default = false;
              description = "Auto-start driveway-gui with graphical-session.target.";
            };

            trayOnly = lib.mkOption {
              type = lib.types.bool;
              default = true;
              description = "Start driveway-gui with --tray-only when enableTray is true.";
            };

            extraArgs = lib.mkOption {
              type = lib.types.listOf lib.types.str;
              default = [ ];
              description = "Extra arguments passed to drivewayd.";
            };

            configFile = lib.mkOption {
              type = lib.types.nullOr lib.types.path;
              default = null;
              description = "Optional hand-written TOML file to link as ~/.config/driveway/config.toml.";
            };

            settings = lib.mkOption {
              type = lib.types.submodule {
                freeformType = tomlFormat.type;
                options = {
                  cache_dir = lib.mkOption {
                    type = lib.types.nullOr lib.types.str;
                    default = null;
                    description = "Directory holding cached chunks, dirty staging, and conflict snapshots.";
                  };
                  data_dir = lib.mkOption {
                    type = lib.types.nullOr lib.types.str;
                    default = null;
                    description = "Directory holding per-account SQLite metadata databases and optional file keyring.";
                  };
                  ipc_socket_path = lib.mkOption {
                    type = lib.types.nullOr lib.types.str;
                    default = null;
                    description = "Unix domain socket path for drivewayd IPC.";
                  };
                  cache_high_watermark_bytes = lib.mkOption {
                    type = lib.types.nullOr lib.types.ints.positive;
                    default = null;
                    description = "Trigger LRU cache eviction when total cached bytes exceed this limit.";
                  };
                  cache_low_watermark_bytes = lib.mkOption {
                    type = lib.types.nullOr lib.types.ints.unsigned;
                    default = null;
                    description = "Target byte size when pruning evictable cache chunks.";
                  };
                  chunk_size_bytes = lib.mkOption {
                    type = lib.types.nullOr lib.types.ints.positive;
                    default = null;
                    description = "HTTP Range cache block size in bytes (default 524288).";
                  };
                  upload_chunk_bytes = lib.mkOption {
                    type = lib.types.nullOr lib.types.ints.positive;
                    default = null;
                    description = "Resumable upload chunk size in bytes (must be a multiple of 262144).";
                  };
                  poll_interval_secs = lib.mkOption {
                    type = lib.types.nullOr lib.types.ints.positive;
                    default = null;
                    description = "Seconds between Google Drive changes.list polls.";
                  };
                  upload_concurrency = lib.mkOption {
                    type = lib.types.nullOr lib.types.ints.positive;
                    default = null;
                    description = "Maximum concurrent independent file uploads.";
                  };
                  max_upload_kbps = lib.mkOption {
                    type = lib.types.nullOr lib.types.ints.unsigned;
                    default = null;
                    description = "Upload bandwidth cap in KiB/s (0 = unlimited).";
                  };
                  max_download_kbps = lib.mkOption {
                    type = lib.types.nullOr lib.types.ints.unsigned;
                    default = null;
                    description = "Download bandwidth cap in KiB/s (0 = unlimited).";
                  };
                  theme = lib.mkOption {
                    type = lib.types.nullOr (lib.types.enum [ "system" "light" "dark" ]);
                    default = null;
                    description = "GUI color scheme (locks the GUI selector when config is read-only).";
                  };
                  accounts = lib.mkOption {
                    type = lib.types.listOf accountModule;
                    default = [ ];
                    description = "Declaratively configured Google Drive accounts.";
                  };
                };
              };
              default = { };
              description = "Declarative settings written to ~/.config/driveway/config.toml (read-only Nix store file).";
            };
          };

          config = lib.mkIf cfg.enable {
            home.packages = [ cfg.package ];

            xdg.configFile."driveway/config.toml" = lib.mkIf (cfg.configFile != null || cleanedSettings != { }) {
              source =
                if cfg.configFile != null then
                  cfg.configFile
                else
                  tomlFormat.generate "driveway-config.toml" cleanedSettings;
            };

            systemd.user.services.drivewayd = {
              Unit = {
                Description = "driveway — On-demand Google Drive FUSE daemon";
                After = [ "network-online.target" ];
                Wants = [ "network-online.target" ];
              };
              Service = {
                Type = "simple";
                ExecStart = "${cfg.package}/bin/drivewayd${lib.optionalString (cfg.extraArgs != [ ]) " ${lib.escapeShellArgs cfg.extraArgs}"}";
                Restart = "on-failure";
                RestartSec = 5;
                # Preserve /run/wrappers/bin so NixOS uses the setuid fusermount3 wrapper.
                Environment = [
                  "RUST_LOG=info"
                  "PATH=/run/wrappers/bin:/run/current-system/sw/bin:${lib.makeBinPath [ pkgs.fuse3 ]}"
                ];
              };
              Install = {
                WantedBy = [ "default.target" ];
              };
            };

            systemd.user.services.driveway-gui = lib.mkIf cfg.enableTray {
              Unit = {
                Description = "driveway — Desktop UI & StatusNotifierItem tray";
                After = [ "graphical-session.target" "drivewayd.service" ];
                PartOf = [ "graphical-session.target" ];
              };
              Service = {
                Type = "simple";
                ExecStart = "${cfg.package}/bin/driveway-gui${lib.optionalString cfg.trayOnly " --tray-only"}";
                Restart = "on-failure";
                RestartSec = 5;
              };
              Install = {
                WantedBy = [ "graphical-session.target" ];
              };
            };
          };
        };
    };
}
