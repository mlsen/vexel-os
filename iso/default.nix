{ self, nixpkgs, vexel-de, disko, nixos-hardware
, offline ? true
, devSsh ? false
, squashfsCompression ? "zstd -Xcompression-level 15"
}:
{ config, lib, pkgs, modulesPath, ... }:
let
  system = pkgs.stdenv.hostPlatform.system;
  baseClosure = import ./base-closure.nix { inherit self nixpkgs; };
  # Pass nixpkgs.outPath (string) instead of pkgs.path (path literal) so Nix does not
  # copy the entire ~207 MiB nixpkgs tree a second time under a fresh store hash.
  diskoPkg = disko.packages.${system}.disko.override {
    path = nixpkgs.outPath;
  };
  vexelTools = self.packages.${system}.vexel-os-tools;
  crane = vexel-de.inputs.crane;

  liveVexelKdl = pkgs.writeText "vexel-os-live.kdl" ''
    // VEXEL OS Live-Installer Session Configuration
    // Super+K switches live between US AltGr-Intl and DE keyboard layouts.
    theme "catppuccin-frappe"

    input {
        keyboard {
            model "pc105"
            layout "us,de"
            variant "altgr-intl,"
            options "caps:escape,terminate:ctrl_alt_bksp"
        }
    }

    pinned {
        app "vexel-install"
        app "vexel-term"
        app "vexel-files"
        app "vexel-settings"
        app "firefox"
    }

    autostart {
        spawn "vexel-install --welcome"
    }

    keybinds {
        bind "Super+Space" { toggle-launcher; }
        bind "Super+d" { toggle-start-menu; }
        bind "Super+Return" { spawn "vexel-term"; }
        bind "Super+e" { spawn "vexel-files"; }
        bind "Super+i" { spawn "vexel-settings"; }
        bind "Super+Left" { snap "left"; }
        bind "Super+Right" { snap "right"; }
        bind "Super+Up" { toggle-maximize; }
        bind "Super+Down" { minimize-or-unmaximize; }
        bind "Super+q" { close-focused; }
        bind "Alt+F4" { close-focused; }
        bind "Super+k" { switch-layout; }
        bind "Super+Shift+r" { reload; }
    }
  '';

  liveSessionWrapper = pkgs.writeShellScript "vexel-live-session" ''
    export XDG_CURRENT_DESKTOP=VEXEL
    export XDG_SESSION_TYPE=wayland
    if [ ! -f "$HOME/.config/vexel/vexel.kdl" ]; then
      mkdir -p "$HOME/.config/vexel"
      cp ${liveVexelKdl} "$HOME/.config/vexel/vexel.kdl"
      chmod 644 "$HOME/.config/vexel/vexel.kdl"
    fi
    exec ${config.programs.vexel.package}/bin/vexel-wm >/tmp/vexel-wm.log 2>&1
  '';

  offlineManifest = pkgs.writeText "vexel-os-offline-manifest.json" (builtins.toJSON {
    distro = "VEXEL OS";
    stateVersion = "26.11";
    offlineInputsDir = "/etc/vexel-os/offline-inputs";
    inputs = {
      nixpkgs = "${nixpkgs}";
      vexel-de = "${vexel-de}";
      crane = "${crane}";
      vexel-os = "${self}";
      disko = "${disko}";
      nixos-hardware = "${nixos-hardware}";
    };
  });
in
{
  imports = [
    "${modulesPath}/installer/cd-dvd/installation-cd-minimal.nix"
    self.nixosModules.vexel-os
  ];

  # Flake-only distro: drop the legacy ~207 MiB NixOS channel bundled by installation-cd-minimal.nix
  system.installer.channel.enable = false;

  image.baseName = lib.mkForce "vexel-os-${lib.optionalString (!offline) "online-"}${config.system.nixos.release}-${system}";

  isoImage = {
    edition = if offline then "vexel-os" else "vexel-os-online";
    volumeID = lib.mkForce "VEXEL-OS-${lib.optionalString (!offline) "ONLINE-"}${config.system.nixos.release}";
    inherit squashfsCompression;

    # In offline builds, bundle canonical base closure + disko + flake inputs for 100% offline installs.
    # In online builds (`offline = false`), vexel-install auto-detects the missing offline inputs and
    # installs online via cache.nixos.org + vexel-os.cachix.org while reusing the Live-ISO store.
    storeContents = lib.optionals offline [
      baseClosure.config.system.build.toplevel
      baseClosure.config.system.build.destroyFormatMount
      diskoPkg
      pkgs.nixos-install-tools
      nixpkgs
      vexel-de
      crane
      self
      disko
      nixos-hardware
    ];
  };

  # Use VEXEL OS module for desktop/audio/hardware/branding, without bootloader/greeter on Live-ISO
  vexelOs = {
    enable = true;
    hostName = "vexel-live";
    timeZone = "Europe/Berlin";
    locale = "de_DE.UTF-8";
    theme = "catppuccin-frappe";
    bootloader.enable = false;
    plymouth.enable = true;
    greeter.enable = false;
    hardware = {
      gpu = "auto";
      laptop = true;
    };
    profiles = {
      desktop.enable = true;
      dev.enable = false;
      gaming.enable = false;
    };
  };

  # Disable background system update checks on the ephemeral Live-ISO
  programs.vexel.enableUpdateChecks = false;

  # Required by installation-cd-minimal.nix on newer kernels
  boot.zfs.forceImportRoot = false;
  boot.loader.timeout = lib.mkForce 0;
  # installation-cd-minimal.nix disables fontconfig; cosmic-text requires /etc/fonts/fonts.conf
  fonts.fontconfig.enable = lib.mkForce true;

  # NetworkManager replaces minimal-ISO wpa_supplicant to avoid service conflicts
  networking.wireless.enable = lib.mkForce false;
  networking.networkmanager.enable = true;

  # Stage exact offline flake inputs when `offline = true` so `vexel-install` can run `nixos-install --offline`
  environment.etc = lib.mkIf offline {
    "vexel-os/offline-inputs/nixpkgs".source = nixpkgs;
    "vexel-os/offline-inputs/vexel-de".source = vexel-de;
    "vexel-os/offline-inputs/crane".source = crane;
    "vexel-os/offline-inputs/vexel-os".source = self;
    "vexel-os/offline-inputs/disko".source = disko;
    "vexel-os/offline-inputs/nixos-hardware".source = nixos-hardware;
    "vexel-os/offline-inputs/flake.lock".source = ../flake.lock;
    "vexel-os/offline-manifest.json".source = offlineManifest;
  };

  nix.settings = {
    experimental-features = [ "nix-command" "flakes" ];
    trusted-users = [ "root" "nixos" ];
  };

  # Live user permissions for DRM/KMS, input, NetworkManager & passwordless installer elevation
  users.users.nixos = {
    initialHashedPassword = lib.mkForce null;
    password = "vexel";
    extraGroups = [ "wheel" "video" "render" "input" "audio" "networkmanager" ];
    openssh.authorizedKeys.keys = lib.optionals devSsh [
      "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAID/mqA86HcC6TkuUJUd+53IJFt9IYka6WgtI7LIuUsrU ml@mlsn.me"
    ];
  };
  security.sudo.wheelNeedsPassword = false;

  # Allow passwordless pkexec for vexel-install / disko / nixos-install inside the Live-ISO
  security.polkit.extraConfig = ''
    polkit.addRule(function(action, subject) {
      if (subject.isInGroup("wheel")) {
        return polkit.Result.YES;
      }
    });
  '';

  # SSH server (key-only) enabled only for install-vm debugging (ssh -p 2222 nixos@127.0.0.1)
  services.openssh = {
    enable = lib.mkForce devSsh;
    settings = lib.mkIf devSsh {
      PasswordAuthentication = false;
      KbdInteractiveAuthentication = false;
      PermitRootLogin = "no";
    };
  };

  # Launch VEXEL DE Live Session silently via greetd (zero tty1 login/shell banner flash)
  systemd.services."getty@tty1".enable = lib.mkForce false;
  services.greetd = {
    enable = true;
    useTextGreeter = false;
    settings = {
      default_session = {
        command = "${liveSessionWrapper}";
        user = "nixos";
      };
      initial_session = {
        command = "${liveSessionWrapper}";
        user = "nixos";
      };
    };
  };
  systemd.services.greetd = {
    conflicts = [ "getty@tty1.service" ];
    after = [ "plymouth-quit.service" "systemd-user-sessions.service" ];
    serviceConfig = {
      Type = lib.mkForce "simple";
      StandardInput = "tty";
      StandardOutput = lib.mkForce "null";
      StandardError = lib.mkForce "journal";
      TTYReset = true;
      TTYVHangup = true;
      TTYVTDisallocate = true;
    };
  };

  environment.systemPackages = [
    vexelTools
    diskoPkg
  ] ++ (with pkgs; [
    parted
    gptfdisk
    cryptsetup
    btrfs-progs
    dosfstools
    e2fsprogs
    nvme-cli
    pciutils
    usbutils
    util-linux
    nixos-install-tools
    whois
    jq
    foot
  ]);

  system.stateVersion = "26.11";
}
