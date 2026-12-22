{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;

  # The languages vexel-install offers (LOCALE_OPTIONS in crates/vexel-install/src/ui.rs).
  installerLocales = map (l: "${l}.UTF-8/UTF-8") [
    "de_DE"
    "de_AT"
    "de_CH"
    "en_US"
    "en_GB"
    "fr_FR"
    "es_ES"
    "nl_NL"
    "it_IT"
    "pl_PL"
    "pt_PT"
    "sv_SE"
  ];
  # Whatever else the configuration asks for (same sources as the NixOS default).
  configuredLocales =
    lib.optional (config.i18n.defaultLocale != "C")
      "${config.i18n.defaultLocale}/${config.i18n.defaultCharset}"
    ++ map (l: "${l}/UTF-8") (lib.filter (l: l != "C")
      (lib.attrValues (removeAttrs config.i18n.extraLocaleSettings [ "LANGUAGE" ])))
    ++ lib.optionals (builtins.isList config.i18n.extraLocales) config.i18n.extraLocales;

  primaryLayout = builtins.head (lib.splitString "," cfg.keyboard.layout);
  primaryVariant = builtins.head (lib.splitString "," cfg.keyboard.variant);

  defaultVexelKdl = ''
    // VEXEL OS default desktop configuration (/etc/vexel/vexel.kdl)
    // User overrides live in ~/.config/vexel/vexel.kdl
    theme ${builtins.toJSON cfg.theme}

    input {
        keyboard {
            model ${builtins.toJSON cfg.keyboard.model}
            layout ${builtins.toJSON cfg.keyboard.layout}
            variant ${builtins.toJSON cfg.keyboard.variant}
            options ${builtins.toJSON cfg.keyboard.options}
        }
    }
  '';
in
{
  config = lib.mkIf cfg.enable {
    # Enable VEXEL DE core module (Wayland compositor, shell, apps, Fish, PipeWire/portals integration)
    programs.vexel.enable = lib.mkDefault true;
    # Ensure /etc/fonts/fonts.conf is always generated (minimal ISO profiles disable fontconfig by default)
    fonts.fontconfig.enable = true;

    # Networking & hostname
    networking.hostName = lib.mkIf (cfg.hostName != null) (lib.mkDefault cfg.hostName);
    networking.networkmanager.enable = lib.mkDefault true;

    # Time & localization
    # vexelOs.timeZone is the *initial* zone: /etc/localtime is created once and belongs to
    # timedated from then on, so Settings → Date & Time (`timedatectl set-timezone`) can
    # change it. With time.timeZone set, the link is part of the read-only /etc and
    # timedated fails with "Read-only file system". Setting time.timeZone yourself still
    # pins the zone.
    systemd.tmpfiles.rules = lib.mkIf (config.time.timeZone == null) [
      "L /etc/localtime - - - - /etc/zoneinfo/${cfg.timeZone}"
    ];
    i18n.defaultLocale = lib.mkDefault cfg.locale;
    i18n.extraLocaleSettings = lib.mapAttrs (_: lib.mkDefault) {
      LC_ADDRESS = cfg.locale;
      LC_IDENTIFICATION = cfg.locale;
      LC_MEASUREMENT = cfg.locale;
      LC_MONETARY = cfg.locale;
      LC_NAME = cfg.locale;
      LC_NUMERIC = cfg.locale;
      LC_PAPER = cfg.locale;
      LC_TELEPHONE = cfg.locale;
      LC_TIME = cfg.locale;
    };

    # One locale set for every installation instead of "the chosen language only":
    # NixOS compiles glibc-locales for exactly the listed locales, so each language
    # had its own derivation that is neither on the offline install medium (an
    # offline installation in anything but German failed in nixos-install) nor in a
    # binary cache (compiled locally on every glibc update). With a fixed list in a
    # fixed order all installations share one build; a locale outside the list is
    # appended and behaves as before.
    i18n.supportedLocales = lib.mkDefault (lib.unique (
      [ "C.UTF-8/UTF-8" ] ++ installerLocales ++ configuredLocales
    ));

    # Console & XKB keyboard defaults
    services.xserver.xkb = {
      model = lib.mkDefault cfg.keyboard.model;
      layout = lib.mkDefault primaryLayout;
      variant = lib.mkDefault primaryVariant;
      options = lib.mkDefault cfg.keyboard.options;
    };
    console.useXkbConfig = lib.mkDefault true;

    # UEFI systemd-boot bootloader
    boot = lib.mkMerge [
      {
        tmp.cleanOnBoot = lib.mkDefault true;
      }
      (lib.mkIf cfg.bootloader.enable {
        loader.timeout = lib.mkDefault 0;
        loader.systemd-boot = {
          enable = lib.mkDefault true;
          configurationLimit = lib.mkDefault cfg.bootloader.configurationLimit;
          editor = lib.mkDefault false;
        };
        loader.efi.canTouchEfiVariables = lib.mkDefault true;
      })
    ];

    # PipeWire + WirePlumber audio (32-bit ALSA enabled by profiles.gaming)
    security.rtkit.enable = lib.mkDefault true;
    services.pipewire = {
      enable = lib.mkDefault true;
      alsa.enable = lib.mkDefault true;
      alsa.support32Bit = lib.mkDefault false;
      pulse.enable = lib.mkDefault true;
      wireplumber.enable = lib.mkDefault true;
    };

    # Disable NixOS graphical-desktop.nix's default speech-dispatcher (~900 MiB of mbrola-voices + flite).
    # Priority 900 beats NixOS's mkDefault (1000) while still allowing users to set `services.speechd.enable = true;`.
    services.speechd.enable = lib.mkOverride 900 false;

    # Bluetooth (managed natively by VEXEL Quick Settings & vexel-settings — no GTK blueman needed)
    hardware.bluetooth = {
      enable = lib.mkDefault true;
      powerOnBoot = lib.mkDefault true;
    };
    # Firmware updates (BIOS, SSD, docks …) via LVFS; VEXEL Store shows and installs them.
    services.fwupd.enable = lib.mkDefault true;
    # Printing (CUPS + mDNS printer discovery)
    services.printing.enable = lib.mkDefault true;
    services.avahi = {
      enable = lib.mkDefault true;
      nssmdns4 = lib.mkDefault true;
      openFirewall = lib.mkDefault true;
    };

    # Fast in-RAM zram swap + periodic SSD TRIM + early OOM protection against RAM spikes
    zramSwap.enable = lib.mkDefault true;
    services.fstrim.enable = lib.mkDefault true;
    # Only the user slices are watched: vexel-wm starts every app in its own
    # app-vexel-*.scope, so oomd kills the offending app instead of the whole
    # session. Root/system slices stay unmanaged so big nix-daemon builds
    # (nixos-rebuild) are never killed halfway.
    systemd.oomd = {
      enable = lib.mkDefault true;
      enableRootSlice = lib.mkDefault false;
      enableSystemSlice = lib.mkDefault false;
      enableUserSlices = lib.mkDefault true;
    };

    # Flake-native Nix configuration + VEXEL OS Cachix binary cache + nh helper
    nix.settings = {
      experimental-features = [ "nix-command" "flakes" ];
      # Dedup in a periodic job (nix.optimise below) instead of hard-linking on every
      # store write, which noticeably slows down each nixos-rebuild / nix build.
      auto-optimise-store = lib.mkDefault false;
      extra-substituters = [ "https://vexel-os.cachix.org" ];
      extra-trusted-public-keys = [
        "vexel-os.cachix.org-1:Et6TY9vEobjXzOBvtvHmf5Xa8fxtjCssyjZy+Khfmts="
      ];
    };

    nix.optimise = {
      automatic = lib.mkDefault true;
      dates = lib.mkDefault [ "weekly" ];
    };

    programs.nh = {
      enable = lib.mkDefault true;
      clean = {
        enable = lib.mkDefault true;
        extraArgs = lib.mkDefault "--keep-since 7d --keep 5";
      };
      flake = lib.mkDefault "/etc/nixos";
    };

    # Default VEXEL OS config template & theme environment
    environment.etc."vexel/vexel.kdl".text = lib.mkDefault defaultVexelKdl;
    environment.sessionVariables.VEXEL_DEFAULT_THEME = lib.mkDefault cfg.theme;

    environment.systemPackages = [
      cfg.package
    ] ++ (with pkgs; [
      git
      curl
      wget
      pciutils
      usbutils
      btrfs-progs
      dosfstools
      e2fsprogs
      nvme-cli
      htop
      file
      # pdfinfo/pdftoppm/pdftotext: VEXEL View, the default PDF viewer, runs them from
      # PATH. vexel-de's module only references poppler from its thumbnailer script.
      poppler-utils
    ]);
  };
}
