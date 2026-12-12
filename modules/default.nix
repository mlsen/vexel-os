{ self, vexel-de, disko, nixos-hardware }:
{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
in
{
  imports = [
    vexel-de.nixosModules.vexel
    disko.nixosModules.disko
  ];

  options.vexelOs = {
    enable = lib.mkEnableOption "VEXEL OS opinionated NixOS desktop distribution";
  };

  config = lib.mkIf cfg.enable {
    services.vexel.enable = lib.mkDefault true;

    environment.systemPackages = [
      self.packages.${pkgs.stdenv.hostPlatform.system}.vexel-os-tools
    ];
  };
}
