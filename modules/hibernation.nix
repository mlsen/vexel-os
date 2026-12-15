{ config, lib, pkgs, utils, ... }:
let
  cfg = config.vexelOs;
  hib = cfg.hibernation;
  # Same name nixpkgs' swap.nix gives the unit that creates the swapfile.
  swapUnit = "mkswap-${lib.replaceStrings [ "\\" ] [ "" ] (utils.escapeSystemdPath hib.swapFile)}";
in
{
  config = lib.mkIf (cfg.enable && hib.enable) {
    swapDevices = [
      {
        device = hib.swapFile;
        size = hib.swapSizeMb;
      }
    ];

    # Resume needs no resume_offset: the (always systemd-based) initrd reads the
    # HibernateLocation EFI variable that systemd-hibernate writes.

    # nixpkgs creates the swapfile but not its directory. Create /swap as its own
    # Btrfs subvolume (keeps it out of snapshots, required for NOCOW) or a plain
    # dir on other filesystems, e.g. when hibernation is enabled after install.
    systemd.services.${swapUnit} = {
      path = [ pkgs.btrfs-progs pkgs.coreutils ];
      preStart = ''
        dir="$(dirname "$DEVICE")"
        if [ ! -e "$dir" ]; then
          if [ "$(stat -f -c %T "$(dirname "$dir")")" = btrfs ]; then
            btrfs subvolume create "$dir"
          else
            mkdir -p "$dir"
          fi
          chmod 0700 "$dir"
        fi
      '';
    };

    boot.resumeDevice = lib.mkIf (hib.resumeDevice != null) (lib.mkDefault hib.resumeDevice);
    boot.kernelParams = lib.mkIf (hib.resumeOffset != null) [
      "resume_offset=${toString hib.resumeOffset}"
    ];

    services.logind.settings.Login = {
      HandlePowerKeyLongPress = lib.mkDefault "hibernate";
      # HibernateDelaySec below only applies to suspend-then-hibernate.
      HandleLidSwitch = lib.mkIf cfg.hardware.laptop (lib.mkDefault "suspend-then-hibernate");
    };

    systemd.sleep.settings.Sleep = {
      HibernateDelaySec = lib.mkDefault "30m";
    };
  };
}
