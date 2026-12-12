{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
in
{
  config = lib.mkIf (cfg.enable && cfg.profiles.desktop.enable) {
    programs.firefox.enable = lib.mkDefault true;

    services.flatpak.enable = lib.mkIf cfg.profiles.desktop.flatpak (lib.mkDefault true);

    environment.systemPackages = with pkgs; [
      mpv
      pavucontrol
      btop
      wayland-utils
      xdg-utils
    ];
  };
}
