{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
  isX86 = pkgs.stdenv.hostPlatform.isx86_64;
  gpu = cfg.hardware.gpu;
  isNvidia = gpu == "nvidia" || gpu == "nvidia-open";
  prime = cfg.hardware.prime;
  # Hybrid graphics: the NVIDIA driver plus the integrated GPU's own setup.
  primeWith = vendor: isNvidia && prime.enable && prime.integratedGpu == vendor;
in
{
  config = lib.mkIf cfg.enable (lib.mkMerge [
    {
      hardware.enableRedistributableFirmware = lib.mkDefault true;
      hardware.cpu.intel.updateMicrocode = lib.mkIf isX86 (lib.mkDefault true);
      hardware.cpu.amd.updateMicrocode = lib.mkIf isX86 (lib.mkDefault true);

      # 32-bit graphics stack (~700 MiB of 32-bit Mesa/LLVM) is enabled by profiles.gaming
      hardware.graphics = {
        enable = lib.mkDefault true;
        enable32Bit = lib.mkDefault false;
      };
    }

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
        nvidiaBusId = prime.nvidiaBusId;
        intelBusId = lib.mkIf (prime.integratedGpu == "intel") prime.integratedBusId;
        amdgpuBusId = lib.mkIf (prime.integratedGpu == "amd") prime.integratedBusId;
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

    # Laptop power, thermal, and firmware tuning
    (lib.mkIf cfg.hardware.laptop {
      services.upower.enable = lib.mkDefault true;
      services.power-profiles-daemon.enable = lib.mkDefault true;
      services.thermald.enable = lib.mkIf isX86 (lib.mkDefault true);
    })

    # Biometric fingerprint reader support (greetd login + vexel-lock)
    (lib.mkIf cfg.hardware.fingerprint {
      services.fprintd.enable = lib.mkDefault true;
      # Password first at the greeter: pam_unix runs before pam_fprintd, so a typed
      # password logs in immediately instead of waiting for the reader to time out;
      # an empty password falls through to the fingerprint prompt. greetd's PAM
      # service is only a substack of "login", so the order is set there.
      # (vexel-lock talks to fprintd directly and needs no PAM service.)
      security.pam.services.login.rules.auth.fprintd.order =
        config.security.pam.services.login.rules.auth.unix.order + 10;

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
