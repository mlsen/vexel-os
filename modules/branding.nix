{ config, lib, pkgs, vexelOsInputs, ... }:
let
  cfg = config.vexelOs;
  vexelPlymouthTheme = import ./plymouth-theme.nix {
    inherit pkgs lib;
    themesDir = "${vexelOsInputs.vexel-de}/themes";
  };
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

    # Flicker-free silent graphical boot splash via Plymouth (installed OS & Live-ISO)
    boot = lib.mkIf cfg.plymouth.enable {
      plymouth = {
        enable = lib.mkDefault true;
        themePackages = [ vexelPlymouthTheme ];
        theme = lib.mkDefault ("vexel-" + lib.removePrefix "catppuccin-" cfg.theme);
      };
      consoleLogLevel = lib.mkDefault 0;
      kernelParams = [
        "quiet"
        "splash"
        "loglevel=0"
        "boot.shell_on_fail"
        "rd.systemd.show_status=false"
        "systemd.show_status=false"
        "rd.udev.log_level=3"
        "udev.log_level=3"
        "vt.global_cursor_default=0"
      ];
    };

    # Retain the final Plymouth splash frame in the framebuffer until vexel-wm paints its first frame
    systemd.services.plymouth-quit = lib.mkIf cfg.plymouth.enable {
      serviceConfig.ExecStart = [
        ""
        "${pkgs.plymouth}/bin/plymouth quit --retain-splash"
      ];
    };
  };
}
