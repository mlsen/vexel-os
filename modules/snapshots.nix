{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
  snap = cfg.snapshots;

  vexelSnapshotHelper = pkgs.writeShellScriptBin "vexel-snapshot" ''
    set -euo pipefail
    cmd="''${1:-list}"
    shift || true
    case "$cmd" in
      list)
        exec ${pkgs.snapper}/bin/snapper -c home list "$@"
        ;;
      create)
        desc="''${1:-Manual VEXEL snapshot}"
        exec ${pkgs.snapper}/bin/snapper -c home create --description "$desc" --cleanup-algorithm number
        ;;
      delete)
        if [ -z "''${1:-}" ]; then
          echo "Usage: vexel-snapshot delete <id>" >&2
          exit 1
        fi
        exec ${pkgs.snapper}/bin/snapper -c home delete "$1"
        ;;
      *)
        echo "Usage: vexel-snapshot [list|create <desc>|delete <id>]" >&2
        exit 1
        ;;
    esac
  '';
in
{
  config = lib.mkIf (cfg.enable && snap.enable) {
    services.snapper = {
      snapshotInterval = lib.mkDefault "hourly";
      cleanupInterval = lib.mkDefault "1d";
      configs.home = {
        SUBVOLUME = "/home";
        ALLOW_GROUPS = [ "wheel" ];
        # Lets wheel users browse /home/.snapshots (vexel-disk "Open") without root.
        SYNC_ACL = true;
        # Manual snapshots (vexel-snapshot create) use the number algorithm.
        NUMBER_CLEANUP = lib.mkDefault true;
        NUMBER_LIMIT = lib.mkDefault "10";
        TIMELINE_CREATE = lib.mkDefault true;
        TIMELINE_CLEANUP = lib.mkDefault true;
        TIMELINE_LIMIT_HOURLY = lib.mkDefault (toString snap.hourlyLimit);
        TIMELINE_LIMIT_DAILY = lib.mkDefault (toString snap.dailyLimit);
        TIMELINE_LIMIT_WEEKLY = lib.mkDefault (toString snap.weeklyLimit);
        TIMELINE_LIMIT_MONTHLY = lib.mkDefault (toString snap.monthlyLimit);
        TIMELINE_LIMIT_YEARLY = lib.mkDefault "0";
      };
    };

    # snapper expects /home/.snapshots to be a subvolume; neither disko nor the
    # dual-boot path create it, and it may be enabled later from Settings.
    # tmpfiles "v" creates a Btrfs subvolume (plain dir elsewhere) if missing.
    systemd.tmpfiles.rules = [ "v /home/.snapshots 0750 root root -" ];

    environment.systemPackages = [
      pkgs.snapper
      pkgs.btrfs-progs
      vexelSnapshotHelper
    ];
  };
}
