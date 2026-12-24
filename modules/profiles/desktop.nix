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
    # waits for it. Without a network it tries again by itself instead of failing: a failed
    # unit (also NetworkManager-wait-online, hence no network-online.target) would make
    # every rebuild without internet end as failed.
    systemd.services.flathub-remote =
      lib.mkIf (cfg.profiles.desktop.flatpak && config.services.flatpak.enable) {
        description = "Add Flathub as a source for Flatpak apps";
        unitConfig.ConditionPathExists = "!${flathubAdded}";
        serviceConfig = {
          Type = "exec";
          StateDirectory = "vexel-os";
        };
        script = ''
          until ${lib.getExe config.services.flatpak.package} remote-add --system --if-not-exists \
            flathub https://dl.flathub.org/repo/flathub.flatpakrepo
          do
            sleep 120
          done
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
