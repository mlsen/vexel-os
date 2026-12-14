{ config, lib, ... }:
let
  cfg = config.vexelOs;
  hib = cfg.hibernation;
in
{
  config = lib.mkIf (cfg.enable && hib.enable) {
    swapDevices = [
      {
        device = hib.swapFile;
        size = hib.swapSizeMb;
      }
    ];

    boot.resumeDevice = lib.mkIf (hib.resumeDevice != null) (lib.mkDefault hib.resumeDevice);
    boot.kernelParams = lib.mkIf (hib.resumeOffset != null) [
      "resume_offset=${toString hib.resumeOffset}"
    ];

    services.logind.settings.Login = {
      HandlePowerKeyLongPress = lib.mkDefault "hibernate";
    };

    systemd.sleep.settings.Sleep = {
      HibernateDelaySec = lib.mkDefault "30m";
    };
  };
}
