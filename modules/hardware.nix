{ config, lib, options, pkgs, ... }:
# A nixos-hardware profile (vexel-install adds the one of the detected machine) sets many
# of the same options with mkDefault. Two different mkDefault values are an evaluation
# error, and in nixos-install that comes after the disk has been erased. So what this
# module really wants to decide has priority 900 (beats a profile, the user's own plain
# value still wins); `scripts/check-offline-iso.py --profiles` evaluates all of them.
let
  cfg = config.vexelOs;
  isX86 = pkgs.stdenv.hostPlatform.isx86_64;
  gpu = cfg.hardware.gpu;
  isNvidia = lib.elem gpu [ "nvidia" "nvidia-open" "nvidia-legacy-580" ];
  prime = cfg.hardware.prime;
  # Hybrid graphics: the NVIDIA driver plus the integrated GPU's own setup.
  primeWith = vendor: isNvidia && prime.enable && prime.integratedGpu == vendor;

  # A profile's own fingerprint driver that nixpkgs refuses to build (unfree licence).
  todDriver = options.services.fprintd.tod.driver;
  todDriverRefused = todDriver.isDefined && !(todDriver.value.meta.available or true);
in
{
  config = lib.mkIf cfg.enable (lib.mkMerge [
    {
      hardware.enableRedistributableFirmware = lib.mkDefault true;
      hardware.cpu.intel.updateMicrocode = lib.mkIf isX86 (lib.mkDefault true);
      hardware.cpu.amd.updateMicrocode = lib.mkIf isX86 (lib.mkDefault true);

      # 32-bit graphics stack (~700 MiB of 32-bit Mesa/LLVM) is enabled by profiles.gaming,
      # not by a hardware profile: it is not on the offline medium either.
      hardware.graphics = {
        enable = lib.mkDefault true;
        enable32Bit = lib.mkOverride 900 false;
      };

      # Some Dell profiles need an unfree fingerprint driver. Without permission for it
      # the whole system would not evaluate, so only the reader is left out.
      services.fprintd.tod.enable = lib.mkIf todDriverRefused (lib.mkForce false);
      warnings = lib.optional (todDriverRefused && config.services.fprintd.enable) (
        "The fingerprint reader of this machine needs the unfree driver "
        + "'${lib.getName todDriver.value}'. Set nixpkgs.config.allowUnfree = true; to use it."
      );

      # With the "auto" preset it is up to the profile whether there is an NVIDIA GPU, and
      # some insist on the driver. This only permits it, nothing is installed by it.
      # (Not next to a user's own nixpkgs.pkgs, with which NixOS rejects any config.)
      nixpkgs.config = lib.mkIf (!options.nixpkgs.pkgs.isDefined) {
        allowUnfreePackages = [ "nvidia-x11" "nvidia-kernel-modules" "nvidia-settings" ];
      };
    }

    # No NVIDIA driver on a machine without an NVIDIA GPU, even if its hardware profile is
    # written for the variant that has one.
    (lib.mkIf (gpu == "intel") {
      services.xserver.videoDrivers = lib.mkOverride 900 [ "modesetting" "fbdev" ];
    })

    # Intel / Auto VA-API & QSV hardware video acceleration
    (lib.mkIf ((gpu == "intel" || gpu == "auto" || primeWith "intel") && isX86) {
      hardware.graphics.extraPackages = with pkgs; [
        intel-media-driver
        vpl-gpu-rt
      ];
    })

    # AMD early KMS for flicker-free Plymouth & Wayland DRM
    (lib.mkIf (gpu == "amd") {
      boot.initrd.kernelModules = [ "amdgpu" ];
      services.xserver.videoDrivers = [ "amdgpu" ];
    })
    # ... also next to an NVIDIA GPU: the built-in panel hangs on the AMD GPU.
    (lib.mkIf (primeWith "amd") {
      boot.initrd.kernelModules = [ "amdgpu" ];
    })

    # Intel early KMS
    (lib.mkIf (gpu == "intel" || primeWith "intel") {
      boot.initrd.kernelModules = [ "i915" ];
    })

    # PRIME render offload on hybrid machines (Intel/AMD iGPU + NVIDIA dGPU): the
    # integrated GPU drives the screens, `nvidia-offload <program>` renders on NVIDIA.
    (lib.mkIf (isNvidia && prime.enable) {
      assertions = [
        {
          assertion = prime.integratedBusId != "" && prime.nvidiaBusId != "";
          message = "vexelOs.hardware.prime.enable needs integratedBusId and nvidiaBusId (see `lspci -D`; decimal, e.g. \"PCI:1:0:0\").";
        }
      ];
      hardware.nvidia.prime = {
        # Not mkDefault: nixpkgs itself defines this option at that priority.
        offload.enable = true;
        offload.enableOffloadCmd = lib.mkDefault true;
        # Excludes offload; one profile (ThinkPad T14 Gen 1 with NVIDIA) switches it on.
        sync.enable = lib.mkOverride 900 false;
        # Read from this machine's PCI bus, so they beat the fixed IDs of a hardware profile.
        nvidiaBusId = lib.mkOverride 90 prime.nvidiaBusId;
        intelBusId = lib.mkIf (prime.integratedGpu == "intel") (lib.mkOverride 90 prime.integratedBusId);
        amdgpuBusId = lib.mkIf (prime.integratedGpu == "amd") (lib.mkOverride 90 prime.integratedBusId);
      };
    })

    # NVIDIA proprietary / open kernel modules + Wayland KMS modesetting
    (lib.mkIf isNvidia {
      nixpkgs.config.allowUnfree = lib.mkDefault true;
      services.xserver.videoDrivers = [ "nvidia" ];
      hardware.nvidia = {
        modesetting.enable = lib.mkDefault true;
        open = lib.mkDefault (gpu == "nvidia-open");
        powerManagement.enable = lib.mkDefault true;
        nvidiaSettings = lib.mkDefault true;
      };
    })
    # GTX 750 to GTX 10xx and Volta: the current driver no longer knows them, and they have
    # no GPU system processor, which the open kernel modules need.
    (lib.mkIf (gpu == "nvidia-legacy-580") {
      hardware.nvidia = {
        package = lib.mkOverride 900 config.boot.kernelPackages.nvidiaPackages.legacy_580;
        open = lib.mkOverride 900 false;
      };
    })

    # Laptop power, thermal, and firmware tuning
    (lib.mkIf cfg.hardware.laptop {
      services.upower.enable = lib.mkDefault true;
      services.power-profiles-daemon.enable = lib.mkDefault true;
      services.thermald.enable = lib.mkIf isX86 (lib.mkDefault true);
    })

    # Biometric fingerprint reader support (greetd login + vexel-lock)
    (lib.mkIf cfg.hardware.fingerprint {
      services.fprintd.enable = lib.mkDefault true;
    })
    # ... also when a hardware profile or the user has switched fprintd on.
    (lib.mkIf config.services.fprintd.enable {
      # Password first at the greeter: pam_unix runs before pam_fprintd, so a typed
      # password logs in immediately instead of waiting for the reader to time out;
      # an empty password falls through to the fingerprint prompt. greetd's PAM
      # service is only a substack of "login", so the order is set there.
      # (vexel-lock talks to fprintd directly and needs no PAM service.)
      security.pam.services.login.rules.auth.fprintd.order =
        config.security.pam.services.login.rules.auth.unix.order + 10;

      # The admin dialog (vexel-polkit) only asks for a password. With pam_fprintd in its
      # service, a correct password waited for a finger until the reader timed out, without
      # the dialog saying so. sudo keeps the fingerprint: it prints the request.
      security.pam.services.polkit-1.fprintAuth = lib.mkDefault false;

      # vexel-greeter runs as "greeter" and asks fprintd whether the selected
      # user has enrolled fingers (fingerprint hint). Listing another user's
      # prints needs setusername; only that is granted, enroll/delete still
      # require the user's own authentication.
      security.polkit.extraConfig = ''
        polkit.addRule(function(action, subject) {
          if (action.id == "net.reactivated.fprint.device.setusername" &&
              subject.user == "greeter") {
            return polkit.Result.YES;
          }
        });
      '';
    })
  ]);
}
