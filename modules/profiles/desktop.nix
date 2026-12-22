{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
in
{
  config = lib.mkIf (cfg.enable && cfg.profiles.desktop.enable) {
    programs.firefox.enable = lib.mkDefault true;

    services.flatpak.enable = lib.mkIf cfg.profiles.desktop.flatpak (lib.mkDefault true);

    # Mail, calendar and contacts; also the default for mailto: links. Its daemon idles
    # until an account is set up.
    programs.vexel-mail.enable = lib.mkIf cfg.profiles.desktop.mail (lib.mkDefault true);

    # Audio/video open in mpv (shipped below). vexel-de's module only covers its own apps
    # (Files, View incl. PDF, Edit); mkDefault so users can still pick another player.
    xdg.mime.defaultApplications = lib.genAttrs [
      "video/mp4"
      "video/x-matroska"
      "video/webm"
      "video/quicktime"
      "video/x-msvideo"
      "video/mpeg"
      "video/ogg"
      "video/x-flv"
      "video/3gpp"
      "video/mp2t"
      "audio/mpeg"
      "audio/mp4"
      "audio/x-m4a"
      "audio/aac"
      "audio/flac"
      "audio/x-flac"
      "audio/ogg"
      "audio/opus"
      "audio/vorbis"
      "audio/wav"
      "audio/x-wav"
      "audio/webm"
      "audio/x-matroska"
    ] (_: lib.mkDefault "mpv.desktop");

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
