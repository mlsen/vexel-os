{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
  sec = cfg.security;

  tpm2EnrollHelper = pkgs.writeShellScriptBin "vexel-tpm2-enroll" ''
    set -euo pipefail
    dev="''${1:-}"
    if [ -z "$dev" ]; then
      dev="$(${pkgs.util-linux}/bin/blkid -t TYPE=crypto_LUKS -o device | head -n 1 || true)"
    fi
    if [ -z "$dev" ]; then
      echo "No LUKS2 device found to enroll with TPM2." >&2
      exit 1
    fi
    echo "Enrolling TPM2 auto-unlock (PCR 0+7) on $dev..."
    ${pkgs.systemd}/bin/systemd-cryptenroll --tpm2-device=auto --tpm2-pcrs=0+7 "$dev"
    if [ "''${2:-}" = "--with-recovery-key" ]; then
      echo "Generating LUKS2 recovery key on $dev (save this safely!):"
      ${pkgs.systemd}/bin/systemd-cryptenroll --recovery-key "$dev"
    fi
  '';

  secureBootHelper = pkgs.writeShellScriptBin "vexel-secureboot-status" ''
    set -euo pipefail
    exec ${pkgs.sbctl}/bin/sbctl status
  '';
in
{
  config = lib.mkIf cfg.enable (lib.mkMerge [
    (lib.mkIf sec.tpm2.enable {
      security.tpm2 = {
        enable = lib.mkDefault true;
        pkcs11.enable = lib.mkDefault true;
        tctiEnvironment.enable = lib.mkDefault true;
      };

      environment.systemPackages = [
        pkgs.tpm2-tools
        tpm2EnrollHelper
      ];
    })

    (lib.mkIf sec.secureBoot.enable {
      environment.systemPackages = [
        pkgs.sbctl
        secureBootHelper
      ];
    })
  ]);
}
