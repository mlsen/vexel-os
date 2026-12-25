{
  description = "VEXEL OS — Opinionated NixOS Desktop Distribution powered by VEXEL DE";

  nixConfig = {
    extra-substituters = [ "https://vexel-os.cachix.org" ];
    extra-trusted-public-keys = [
      "vexel-os.cachix.org-1:Et6TY9vEobjXzOBvtvHmf5Xa8fxtjCssyjZy+Khfmts="
    ];
  };

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    # For local uncommitted vexel-de edits, pass `--override-input vexel-de path:../vexel-de`.
    vexel-de = {
      url = "github:mlsen/vexel-de";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    disko = {
      url = "github:nix-community/disko";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    nixos-hardware = {
      url = "github:NixOS/nixos-hardware";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # VEXEL Mail (mail, calendar, contacts): part of the desktop profile.
    vexel-mail = {
      url = "github:mlsen/vexel-mail";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, vexel-de, disko, nixos-hardware, vexel-mail }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      mkRuntimeLibs = pkgs: with pkgs; [
        wayland
        libxkbcommon
        fontconfig
        freetype
        dbus
        pixman
      ];

      mkFontsConf = pkgs: pkgs.writeText "vexel-os-fonts.conf" ''
        <?xml version="1.0"?>
        <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
        <fontconfig>
          <cachedir prefix="xdg">vexel-fontconfig</cachedir>
          <dir>${pkgs.jetbrains-mono}/share/fonts</dir>
          <dir>${pkgs.nerd-fonts.jetbrains-mono}/share/fonts</dir>
          <dir>${pkgs.inter}/share/fonts</dir>
          <dir>${pkgs.noto-fonts}/share/fonts</dir>
          <dir>${pkgs.noto-fonts-color-emoji}/share/fonts</dir>
          <alias>
            <family>monospace</family>
            <prefer>
              <family>JetBrainsMono Nerd Font</family>
              <family>JetBrains Mono</family>
              <family>Noto Color Emoji</family>
            </prefer>
          </alias>
          <alias>
            <family>sans-serif</family>
            <prefer>
              <family>Inter</family>
              <family>Noto Sans</family>
              <family>Noto Color Emoji</family>
            </prefer>
          </alias>
        </fontconfig>
      '';

      # Filter before constructing the derivation. Interpolating a whole flake
      # here would invalidate the tools even when only its README changed.
      mkVexelOsSrc = pkgs:
        let
          os = pkgs.lib.sourceByRegex ./. [ "Cargo[.](toml|lock)" "crates(/.*)?" ];
          # The three path dependencies inherit fields from the workspace manifest.
          de = pkgs.lib.sourceByRegex vexel-de [
            "Cargo[.](toml|lock)"
            "crates"
            "crates/vexel-(i18n|protocol|ui)(/.*)?"
            "themes(/.*)?"
          ];
        in
        pkgs.runCommand "vexel-os-src" { } ''
          mkdir -p "$out"
          cp -r ${os} "$out/vexel-os"
          cp -r ${de} "$out/vexel-de"
        '';

      # What compiling the workspace needs, shared by the tools build and the clippy check.
      mkToolsBuildEnv = pkgs: {
        FONTCONFIG_FILE = "${mkFontsConf pkgs}";
        XDG_CACHE_HOME = "/tmp/vexel-os-build-cache";
        nativeBuildInputs = with pkgs; [
          pkg-config
          clang
          wayland-scanner
        ];
        buildInputs = mkRuntimeLibs pkgs ++ (with pkgs; [
          wayland-protocols
        ]);
      };

      # `cargo clippy -D warnings` via crane: the dependencies are built once per Cargo.lock
      # (`buildDepsOnly`, cached in Cachix by CI), so a check only compiles this workspace and
      # the vexel-de crates it uses by path.
      mkVexelOsClippy = pkgs:
        let
          craneLib = vexel-de.inputs.crane.mkLib pkgs;
          env = mkToolsBuildEnv pkgs;
          commonArgs = env // {
            pname = "vexel-os-tools";
            version = "0.1.0";
            src = mkVexelOsSrc pkgs;
            cargoToml = ./Cargo.toml;
            cargoLock = ./Cargo.lock;
            # The workspace lives in vexel-os/ next to its vexel-de path dependencies.
            postUnpack = ''
              cd "$sourceRoot/vexel-os"
              sourceRoot="."
            '';
          };
          cargoArtifacts = craneLib.buildDepsOnly commonArgs;
        in
        craneLib.cargoClippy (commonArgs // {
          inherit cargoArtifacts;
          cargoClippyExtraArgs = "--workspace --all-targets -- -D warnings";
        });

      mkVexelOsTools = pkgs:
        let
          runtimeLibs = mkRuntimeLibs pkgs;
          # The wrappers need the catalogs and themes, not the entire desktop build.
          resources = pkgs.lib.sourceByRegex vexel-de [
            "themes(/.*)?"
            "crates"
            "crates/vexel-i18n"
            "crates/vexel-i18n/locales(/.*)?"
          ];
          vexelOsSrc = mkVexelOsSrc pkgs;
          env = mkToolsBuildEnv pkgs;
        in
        pkgs.rustPlatform.buildRustPackage {
          pname = "vexel-os-tools";
          version = "0.1.0";
          src = vexelOsSrc;
          sourceRoot = "vexel-os-src/vexel-os";

          cargoLock = {
            lockFile = ./Cargo.lock;
          };

          inherit (env) FONTCONFIG_FILE XDG_CACHE_HOME buildInputs;
          nativeBuildInputs = env.nativeBuildInputs ++ [ pkgs.makeWrapper ];

          preCheck = ''
            export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath runtimeLibs}"
            export XKB_CONFIG_ROOT="${pkgs.xkeyboard_config}/share/X11/xkb"
          '';

          # The launcher entry of the installer is kept outside share/applications: the
          # package is part of every installed system (greeter), where "Install VEXEL OS"
          # has no business in the start menu. The live ISO installs it from here.
          postFixup = ''
            mkdir -p $out/share/vexel-os
            cat > $out/share/vexel-os/vexel-install.desktop <<EOF
            [Desktop Entry]
            Name=Install VEXEL OS
            Name[de]=VEXEL OS installieren
            Comment=Native Wayland NixOS installer for VEXEL OS
            Comment[de]=Nativer Wayland NixOS-Installer für VEXEL OS
            Exec=$out/bin/vexel-install
            Icon=system-software-install
            Type=Application
            Categories=System;Settings;
            EOF

            rpath="${pkgs.lib.makeLibraryPath runtimeLibs}"
            for bin in vexel-install vexel-greeter; do
              patchelf --add-rpath "$rpath" "$out/bin/$bin"
              wrapProgram "$out/bin/$bin" \
                --set-default VEXEL_THEMES_DIR "${resources}/themes" \
                --set-default VEXEL_LOCALES_DIR "${resources}/crates/vexel-i18n/locales"
            done
          '';

          meta = with pkgs.lib; {
            description = "Native Wayland installer and greetd greeter for VEXEL OS";
            license = licenses.mit;
            platforms = platforms.linux;
            mainProgram = "vexel-install";
          };
        };
    in
    {
      overlays = {
        default = final: _prev: {
          vexel-os-tools = mkVexelOsTools final;
        };
        vexel-os = final: _prev: {
          vexel-os-tools = mkVexelOsTools final;
        };
      };

      packages = forAllSystems (pkgs:
        let
          tools = mkVexelOsTools pkgs;
          base = {
            default = tools;
            vexel-os-tools = tools;
            vexel-de = vexel-de.packages.${pkgs.stdenv.hostPlatform.system}.vexel-de;
            # Built with this flake's nixpkgs, as programs.vexel-mail does: CI pushes it to Cachix.
            vexel-mail = vexel-mail.lib.mkPackage { inherit pkgs; };
          };
        in
        base // pkgs.lib.optionalAttrs (pkgs.stdenv.hostPlatform.system == "x86_64-linux") {
          iso = self.nixosConfigurations.vexel-iso.config.system.build.isoImage;
          iso-online = self.nixosConfigurations.vexel-iso-online.config.system.build.isoImage;

          # What every installation needs besides our own programs and cache.nixos.org does
          # not have, because VEXEL OS changes it: CI pushes it to Cachix, or each machine
          # would build it itself whenever nixpkgs moves.
          cache-extras =
            let
              config = self.nixosConfigurations.vexel-os-test.config;
              changed = [ "colloid-icon-theme" "bibata-modern-cursors" ];
            in
            pkgs.writeText "vexel-os-cache-extras" (pkgs.lib.concatLines (map toString (
              [ config.i18n.glibcLocales ]
              ++ config.boot.plymouth.themePackages
              ++ pkgs.lib.filter (p: pkgs.lib.elem (pkgs.lib.getName p) changed)
                config.environment.systemPackages
            )));
        });

      checks = forAllSystems (pkgs: {
        vexel-os-tools = self.packages.${pkgs.stdenv.hostPlatform.system}.vexel-os-tools;

        # `nix build .#checks.x86_64-linux.clippy`
        clippy = mkVexelOsClippy pkgs;

        # `cargo fmt --check` with the dev shell's rustfmt (both from nixpkgs), over this
        # workspace's members only: no `--all`, which would also check the vexel-de crates
        # it depends on by path. `nix build .#checks.x86_64-linux.fmt`.
        fmt = pkgs.runCommand "vexel-os-fmt-check"
          {
            nativeBuildInputs = [ pkgs.cargo pkgs.rustfmt ];
            src = mkVexelOsSrc pkgs;
          }
          ''
            export CARGO_HOME="$TMPDIR/cargo" CARGO_NET_OFFLINE=true
            cd "$src/vexel-os"
            cargo fmt --check || {
              echo "Not rustfmt-formatted: run 'cargo fmt' in the dev shell." >&2
              exit 1
            }
            touch "$out"
          '';
      });

      devShells = forAllSystems (pkgs:
        let
          runtimeLibs = mkRuntimeLibs pkgs;
          fontsConf = mkFontsConf pkgs;
        in
        {
          default = pkgs.mkShell {
            name = "vexel-os-dev";

            nativeBuildInputs = with pkgs; [
              rustc
              cargo
              rustfmt
              clippy
              rust-analyzer
              pkg-config
              clang
              wayland-scanner
            ];

            buildInputs = runtimeLibs ++ (with pkgs; [
              wayland-protocols
            ]);

            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
            FONTCONFIG_FILE = "${fontsConf}";
            RUST_BACKTRACE = "1";

            shellHook = ''
              echo ""
              echo "  VEXEL OS Dev-Shell aktiv (Rust $(rustc --version | cut -d' ' -f2))"
              echo "  Befehle:"
              echo "    cargo check                      # Workspace prüfen (vexel-install, vexel-greeter)"
              echo "    cargo test                       # Unit-Tests"
              echo "    nix flake check                  # Flake-Evaluation & Build-Checks"
              echo ""
            '';
          };
        });

      nixosModules = {
        default = import ./modules/default.nix {
          inherit self vexel-de disko nixos-hardware vexel-mail;
        };
        vexel-os = import ./modules/default.nix {
          inherit self vexel-de disko nixos-hardware vexel-mail;
        };
      };

      diskoLayouts = {
        btrfs = ./disko/btrfs.nix;
        btrfs-luks = ./disko/btrfs-luks.nix;
        ext4 = ./disko/ext4.nix;
        ext4-luks = ./disko/ext4-luks.nix;
      };

      # Bootable VEXEL OS Offline Live-/Installer-ISO (bundled base closure & flake inputs)
      nixosConfigurations.vexel-iso = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [
          (import ./iso/default.nix {
            inherit self nixpkgs vexel-de disko nixos-hardware vexel-mail;
            offline = true;
            devSsh = false;
          })
        ];
      };

      # Bootable VEXEL OS Online Live-/Installer-ISO (compact, fetches packages from cache.nixos.org + Cachix)
      nixosConfigurations.vexel-iso-online = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [
          (import ./iso/default.nix {
            inherit self nixpkgs vexel-de disko nixos-hardware vexel-mail;
            offline = false;
            devSsh = false;
          })
        ];
      };

      # Fast-compression Dev/VM Live-ISO with key-only SSH debugging for `nix run .#install-vm`
      nixosConfigurations.vexel-iso-vm = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [
          (import ./iso/default.nix {
            inherit self nixpkgs vexel-de disko nixos-hardware vexel-mail;
            offline = true;
            devSsh = true;
            squashfsCompression = "zstd -Xcompression-level 6";
          })
        ];
      };

      apps.x86_64-linux.install-vm =
        let
          pkgs = nixpkgs.legacyPackages.x86_64-linux;
          vmRunner = import ./iso/install-vm.nix {
            inherit pkgs;
            isoPackage = self.nixosConfigurations.vexel-iso-vm.config.system.build.isoImage;
          };
        in
        {
          type = "app";
          program = "${vmRunner}";
        };

      # Canonical verification target for nixosModules.vexel-os + disko (used in M1 checks)
      nixosConfigurations.vexel-os-test = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [
          self.nixosModules.vexel-os
          self.diskoLayouts.btrfs-luks
          ({ ... }: {
            vexelOs = {
              enable = true;
              hostName = "vexel-test";
              timeZone = "Europe/Berlin";
              locale = "de_DE.UTF-8";
              theme = "catppuccin-frappe";
              hardware = {
                gpu = "intel";
                laptop = true;
              };
              profiles = {
                desktop.enable = true;
                dev.enable = false;
                gaming.enable = false;
              };
              greeter.enable = true;
            };

            users.users.vexel = {
              isNormalUser = true;
              extraGroups = [ "wheel" "video" "input" "audio" "networkmanager" ];
              initialPassword = "vexel";
            };

            system.stateVersion = "26.11";
          })
        ];
      };
    };
}
