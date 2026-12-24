{ self, nixpkgs, vexel-de, disko, nixos-hardware, vexel-mail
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
  installedFlakeLock = import ./installed-flake-lock.nix {
    inherit self;
    inputs = { inherit nixpkgs vexel-de disko nixos-hardware vexel-mail; };
  };
  # "Install VEXEL OS" in the start menu: only on the live medium, see flake.nix.
  installerDesktopEntry = pkgs.runCommand "vexel-install-desktop-entry" { } ''
    install -Dm644 ${vexelTools}/share/vexel-os/vexel-install.desktop \
      $out/share/applications/vexel-install.desktop
  '';
  crane = vexel-de.inputs.crane;

  # System layer of the live session (/etc/vexel/vexel.kdl): only what differs
  # from VEXEL DE's built-in defaults. The user's ~/.config/vexel/vexel.kdl
  # stays free for their own changes, layered on top.
  liveVexelKdl = ''
    // VEXEL OS Live-Installer session configuration (/etc/vexel/vexel.kdl)
    // Super+K switches live between US AltGr-Intl and DE keyboard layouts.
    input {
        keyboard {
            layout "us,de"
            variant "altgr-intl,"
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
  '';

  liveSessionWrapper = pkgs.writeShellScript "vexel-live-session" ''
    export XDG_CURRENT_DESKTOP=VEXEL
    export XDG_SESSION_TYPE=wayland
    exec ${config.programs.vexel.package}/bin/vexel-wm >/tmp/vexel-wm.log 2>&1
  '';

  # Build-time tools of the small derivations that change with what is chosen in the
  # installer. Nothing refers to them at run time, so no closure below contains them,
  # and offline they cannot be fetched: ckbcomp compiles the console keymap of the
  # chosen keyboard layout, the TOML generator writes greetd's config (theme, auto-login).
  # shellcheck runs over the unit that creates the swap file for hibernation. What the parts
  # of the system itself need is in ./offline-build-inputs.nix.
  offlineBuildTools = [ pkgs.ckbcomp pkgs.makeBinaryWrapper pkgs.shellcheck-minimal ]
    ++ ((pkgs.formats.toml { }).generate "offline-build-tools.toml" { }).nativeBuildInputs
    ++ import ./offline-build-inputs.nix { inherit self nixpkgs lib; };

  # What the nixos-hardware profiles add that the base system does not have. vexel-install
  # picks the profile of the machine by itself, also offline, and a missing package only
  # shows in nixos-install, after the disk has been erased. The list is what
  # `scripts/check-offline-iso.py --profiles` reports as missing without it. Profiles with
  # the NVIDIA driver are not covered, the installer asks for internet there.
  hardwareProfilePackages = lib.concatMap (p: map (o: p.${o}) (p.meta.outputsToInstall or [ "out" ])) (
    (with pkgs; [
      acpilight
      alsa-tools
      alsa-utils
      asusctl
      framework-tool
      fw-ectool
      iio-sensor-proxy
      intel-compute-runtime
      intel-compute-runtime-legacy1
      intel-vaapi-driver
      qmk-udev-rules
      throttled
    ])
    # Built for the kernel of the installed system, not the one of the live medium.
    ++ [ baseClosure.config.boot.kernelPackages.framework-laptop-kmod ]
  );

  # A dual boot shows the boot menu and keeps fewer generations (see `dual_boot_block` in
  # crates/vexel-install/src/generator.rs). That makes another boot loader installer, which
  # nixpkgs checks with mypy when building it, far too much to bring along.
  dualBootInstaller = (baseClosure.extendModules {
    modules = [{
      boot.loader.timeout = 5;
      boot.loader.systemd-boot.configurationLimit = 5;
    }];
  }).config.system.build.installBootLoader;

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
      vexel-mail = "${vexel-mail}";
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
    storeContents = lib.optionals offline ([
      baseClosure.config.system.build.toplevel
      baseClosure.config.system.build.destroyFormatMount
      dualBootInstaller
      diskoPkg
      pkgs.nixos-install-tools
      nixpkgs
      vexel-de
      crane
      self
      disko
      nixos-hardware
      vexel-mail
    ] ++ offlineBuildTools ++ hardwareProfilePackages);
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

  environment.etc = lib.mkMerge [
    {
      # Overrides the installed-system default from modules/base.nix (mkDefault).
      "vexel/vexel.kdl".text = liveVexelKdl;
    }
    # Stage exact offline flake inputs when `offline = true` so `vexel-install` can run `nixos-install --offline`
    (lib.mkIf offline {
      "vexel-os/offline-inputs/nixpkgs".source = nixpkgs;
      "vexel-os/offline-inputs/vexel-de".source = vexel-de;
      "vexel-os/offline-inputs/crane".source = crane;
      "vexel-os/offline-inputs/vexel-os".source = self;
      "vexel-os/offline-inputs/disko".source = disko;
      "vexel-os/offline-inputs/nixos-hardware".source = nixos-hardware;
      "vexel-os/offline-inputs/vexel-mail".source = vexel-mail;
      "vexel-os/offline-manifest.json".source = offlineManifest;
    })
    (lib.mkIf (offline && installedFlakeLock != null) {
      "vexel-os/offline-inputs/flake.lock".text = installedFlakeLock;
    })
  ];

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
    installerDesktopEntry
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
