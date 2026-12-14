{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
in
{
  config = lib.mkIf (cfg.enable && cfg.profiles.desktop.enable) {
    programs.firefox.enable = lib.mkDefault true;

    services.flatpak.enable = lib.mkIf cfg.profiles.desktop.flatpak (lib.mkDefault true);

    environment.systemPackages = with pkgs; [
      # Omit default yt-dlp wrapper so mpv doesn't pull ~145 MiB of Deno + yt-dlp into Base Desktop
      (mpv.override { youtubeSupport = false; })
      pavucontrol
      btop
      wayland-utils
      xdg-utils
    ];
  };
}
