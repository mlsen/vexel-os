{ self, vexel-de, disko, nixos-hardware, vexel-mail }:
{ config, lib, pkgs, ... }:
{
  imports = [
    vexel-de.nixosModules.vexel
    vexel-mail.nixosModules.default
    disko.nixosModules.disko
    ./base.nix
    ./branding.nix
    ./greeter.nix
    ./hardware.nix
    ./hibernation.nix
    ./security.nix
    ./snapshots.nix
    ./profiles/desktop.nix
    ./profiles/dev.nix
    ./profiles/gaming.nix
  ];

  options.vexelOs = {
    enable = lib.mkEnableOption "VEXEL OS — opinionated NixOS desktop distribution";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.vexel-os-tools;
      description = "Package providing vexel-install and vexel-greeter binaries.";
    };

    hostName = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "thinkpad";
      description = "System hostname (sets networking.hostName when non-null).";
    };

    timeZone = lib.mkOption {
      type = lib.types.str;
      default = "Europe/Berlin";
      description = ''
        Time zone the system starts with. It can be changed later in Settings → Date & Time
        (or with `timedatectl set-timezone`) and the change is kept; set `time.timeZone`
        instead to pin the zone declaratively.
      '';
    };

    locale = lib.mkOption {
      type = lib.types.str;
      default = "de_DE.UTF-8";
      description = "Primary system locale (LANG and LC_* defaults).";
    };

    keyboard = {
      model = lib.mkOption {
        type = lib.types.str;
        default = "pc105";
        description = "XKB keyboard model.";
      };

      layout = lib.mkOption {
        type = lib.types.str;
        default = "us,de";
        description = "Comma-separated XKB keyboard layouts (Super+K cycles in VEXEL DE).";
      };

      variant = lib.mkOption {
        type = lib.types.str;
        default = "altgr-intl,";
        description = "Comma-separated XKB variants matching keyboard.layout.";
      };

      options = lib.mkOption {
        type = lib.types.str;
        default = "caps:escape,terminate:ctrl_alt_bksp";
        description = "Comma-separated XKB options.";
      };
    };

    theme = lib.mkOption {
      type = lib.types.enum [
        "catppuccin-frappe"
        "catppuccin-macchiato"
        "catppuccin-mocha"
        "catppuccin-latte"
      ];
      default = "catppuccin-frappe";
      example = "catppuccin-mocha";
      description = "Default Catppuccin theme ID used by vexel-greeter and new user sessions.";
    };

    bootloader = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Configure systemd-boot on UEFI (disable for Live-ISO or non-UEFI test VMs).";
      };

      configurationLimit = lib.mkOption {
        type = lib.types.ints.positive;
        default = 15;
        description = "Maximum number of NixOS generations shown in systemd-boot.";
      };
    };

    plymouth = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Enable graphical Plymouth boot splash and quiet kernel boot parameters.";
      };
    };

    hardware = {
      gpu = lib.mkOption {
        type = lib.types.enum [
          "auto"
          "amd"
          "intel"
          "nvidia"
          "nvidia-open"
          "nvidia-legacy-580"
          "none"
        ];
        default = "auto";
        description = ''
          GPU driver and early-KMS preset.

          For NVIDIA the right preset depends on the generation of the GPU:

          - `"nvidia-open"`: current driver with NVIDIA's open kernel modules. For Turing and
            newer (GTX 16xx, RTX 20xx and later); RTX 50xx works with nothing else.
          - `"nvidia-legacy-580"`: driver branch 580 with the closed kernel modules. For
            Maxwell, Pascal and Volta (GTX 750, GTX 9xx, GTX 10xx, MX1xx to MX3xx, Titan V),
            which later drivers no longer support.
          - `"nvidia"`: current driver with the closed kernel modules. Only for Turing up to
            RTX 40xx, if the open modules cause trouble there.
        '';
      };

      # Hybrid graphics: an NVIDIA GPU next to the processor's Intel or AMD GPU.
      # vexel-install fills this in from the PCI bus; it only applies to the
      # "nvidia*" presets.
      prime = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = "PRIME render offload: the integrated GPU drives the screens, the NVIDIA GPU renders on request (nvidia-offload <program>).";
        };

        integratedGpu = lib.mkOption {
          type = lib.types.enum [ "intel" "amd" ];
          default = "intel";
          description = "Vendor of the integrated GPU next to the NVIDIA GPU.";
        };

        integratedBusId = lib.mkOption {
          type = lib.types.str;
          default = "";
          example = "PCI:0:2:0";
          description = "PCI bus ID of the integrated GPU (decimal, as hardware.nvidia.prime.intelBusId / amdgpuBusId expect it).";
        };

        nvidiaBusId = lib.mkOption {
          type = lib.types.str;
          default = "";
          example = "PCI:1:0:0";
          description = "PCI bus ID of the NVIDIA GPU (decimal, as hardware.nvidia.prime.nvidiaBusId expects it).";
        };
      };

      laptop = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Enable laptop power, thermal, and firmware optimizations (upower, power-profiles-daemon, thermald).";
      };

      fingerprint = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Enable fprintd biometric fingerprint authentication for greetd login and vexel-lock.";
      };

      nixosHardwareProfile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "lenovo-thinkpad-t14-amd-gen2";
        description = "Optional nixos-hardware module attribute name auto-detected from DMI or chosen manually.";
      };
    };

    snapshots = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Enable periodic Btrfs Snapper snapshots of /home with automatic timeline cleanup.";
      };

      hourlyLimit = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 12;
        description = "Number of hourly /home snapshots retained.";
      };

      dailyLimit = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 7;
        description = "Number of daily /home snapshots retained.";
      };

      weeklyLimit = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 4;
        description = "Number of weekly /home snapshots retained.";
      };

      monthlyLimit = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 3;
        description = "Number of monthly /home snapshots retained.";
      };
    };

    security = {
      tpm2 = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = "Enable TPM2 tooling and automatic LUKS2 unlocking in the systemd initrd. Run vexel-tpm2-enroll once after installation to bind the disk to the TPM.";
        };

        luksDevice = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "cryptroot";
          description = "Name of the boot.initrd.luks.devices entry to unlock via TPM2 (vexel-install uses \"cryptroot\").";
        };
      };

      secureBoot = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = "Install Secure Boot tooling (sbctl) only. Boot files are not signed: lanzaboote is not integrated yet.";
        };
      };
    };

    hibernation = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Configure a swapfile and suspend-then-hibernate on laptops. The systemd initrd resumes via the HibernateLocation EFI variable, so no resume_offset is needed.";
      };

      swapFile = lib.mkOption {
        type = lib.types.str;
        default = "/swap/swapfile";
        description = "Path to the hibernation swapfile (placed on the @swap Btrfs subvolume by vexel-install).";
      };

      swapSizeMb = lib.mkOption {
        type = lib.types.ints.positive;
        default = 16384;
        description = "Size of the hibernation swapfile in MiB.";
      };

      resumeDevice = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional override for boot.resumeDevice; not needed with the systemd initrd on UEFI.";
      };

      resumeOffset = lib.mkOption {
        type = lib.types.nullOr lib.types.ints.unsigned;
        default = null;
        description = "Optional resume_offset= override; not needed with the systemd initrd on UEFI.";
      };
    };

    profiles = {
      desktop = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Install everyday desktop apps and multimedia codecs (Firefox, mpv, pavucontrol).";
        };

        flatpak = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = "Enable Flatpak support for sandboxed third-party desktop applications.";
        };

        mail = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Install VEXEL Mail (mail, calendar and contacts) with its background service for notifications and reminders.";
        };
      };

      dev = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = "Install software development toolchains, Neovim, modern CLI suite, and containers.";
        };

        containers = lib.mkOption {
          type = lib.types.enum [ "podman" "docker" "none" ];
          default = "podman";
          description = "Container runtime configured when profiles.dev.enable is true.";
        };
      };

      gaming = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = "Enable Steam, GameMode, MangoHud, and 32-bit Vulkan/Mesa graphics.";
        };
      };
    };

    greeter = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Enable native greetd + vexel-greeter Wayland login screen.";
      };

      autoLoginUser = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional username for passwordless initial session login via greetd.";
      };

      sessionCommand = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Session command launched by vexel-greeter (defaults to vexel-wm from vexel-de).";
      };
    };
  };

  config = lib.mkIf config.vexelOs.enable {
    _module.args.vexelOsInputs = {
      inherit self vexel-de disko nixos-hardware vexel-mail;
    };
  };
}
