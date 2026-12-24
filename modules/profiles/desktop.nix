{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
  flathubAdded = "/var/lib/vexel-os/flathub-added";
in
{
  config = lib.mkIf (cfg.enable && cfg.profiles.desktop.enable) {
    programs.firefox.enable = lib.mkDefault true;

    services.flatpak.enable = lib.mkIf cfg.profiles.desktop.flatpak (lib.mkDefault true);

    # Flatpak alone knows no source for apps. Flathub is added once: whoever removes it
    # later keeps it removed. Started by a timer, so that neither the boot nor a rebuild
    # waits for the network or fails without it.
    systemd.services.flathub-remote =
      lib.mkIf (cfg.profiles.desktop.flatpak && config.services.flatpak.enable) {
        description = "Add Flathub as a source for Flatpak apps";
        wants = [ "network-online.target" ];
        after = [ "network-online.target" ];
        unitConfig = {
          ConditionPathExists = "!${flathubAdded}";
          StartLimitIntervalSec = 0;
        };
        serviceConfig = {
          Type = "oneshot";
          StateDirectory = "vexel-os";
          Restart = "on-failure";
          RestartSec = "2min";
        };
        script = ''
          ${lib.getExe config.services.flatpak.package} remote-add --system --if-not-exists \
            flathub https://dl.flathub.org/repo/flathub.flatpakrepo
          touch ${flathubAdded}
        '';
      };
    systemd.timers.flathub-remote =
      lib.mkIf (cfg.profiles.desktop.flatpak && config.services.flatpak.enable) {
        wantedBy = [ "timers.target" ];
        unitConfig.ConditionPathExists = "!${flathubAdded}";
        timerConfig.OnActiveSec = "1s";
      };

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
