{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
  isX86 = pkgs.stdenv.hostPlatform.isx86_64;
in
{
  config = lib.mkIf (cfg.enable && cfg.profiles.gaming.enable) {
    nixpkgs.config.allowUnfree = lib.mkDefault true;

    hardware.graphics = {
      enable = true;
      enable32Bit = lib.mkIf isX86 true;
    };

    services.pipewire.alsa.support32Bit = lib.mkIf isX86 (lib.mkDefault true);

    programs.steam = lib.mkIf isX86 {
      enable = lib.mkDefault true;
      remotePlay.openFirewall = lib.mkDefault true;
      localNetworkGameTransfers.openFirewall = lib.mkDefault true;
      gamescopeSession.enable = lib.mkDefault true;
      extraCompatPackages = lib.mkDefault [ pkgs.proton-ge-bin ];
    };

    programs.gamemode.enable = lib.mkDefault true;

    environment.systemPackages = with pkgs; [
      lutris
      protonup-qt
      mangohud
      vulkan-tools
    ];
  };
}
