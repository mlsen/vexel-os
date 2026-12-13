{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
  vexelPlymouthTheme = import ./plymouth-theme.nix { inherit pkgs; };
in
{
  config = lib.mkIf cfg.enable {
    # Clean /etc/os-release branding (detected automatically by vexel-store & desktop tools)
    system.nixos = {
      distroName = lib.mkDefault "VEXEL OS";
      distroId = lib.mkDefault "vexel-os";
      vendorName = lib.mkDefault "VEXEL";
      tags = [ "VEXEL-OS" ];
    };

    # Flicker-free graphical boot splash via Plymouth when bootloader is active
    boot = lib.mkIf (cfg.plymouth.enable && cfg.bootloader.enable) {
      plymouth = {
        enable = lib.mkDefault true;
        themePackages = [ vexelPlymouthTheme ];
        theme = lib.mkDefault "vexel-frappe";
      };
      consoleLogLevel = lib.mkDefault 3;
      kernelParams = [
        "quiet"
        "splash"
        "boot.shell_on_fail"
        "udev.log_priority=3"
        "rd.systemd.show_status=auto"
      ];
    };
  };
}
