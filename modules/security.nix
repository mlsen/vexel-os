{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
  sec = cfg.security;

  # Usage: vexel-tpm2-enroll [--with-recovery-key] [DEVICE]  (flags in any order)
  tpm2EnrollHelper = pkgs.writeShellScriptBin "vexel-tpm2-enroll" ''
    set -euo pipefail
    recovery=0
    dev=""
    for arg in "$@"; do
      case "$arg" in
        --with-recovery-key) recovery=1 ;;
        -h|--help)
          echo "Usage: vexel-tpm2-enroll [--with-recovery-key] [DEVICE]"
          exit 0
          ;;
        -*)
          echo "Unknown option: $arg" >&2
          exit 2
          ;;
        *) dev="$arg" ;;
      esac
    done
    if [ -z "$dev" ]; then
      dev="$(${pkgs.util-linux}/bin/blkid -t TYPE=crypto_LUKS -o device | head -n 1 || true)"
    fi
    if [ -z "$dev" ]; then
      echo "No LUKS2 device found to enroll with TPM2." >&2
      exit 1
    fi
    if [ "$recovery" = 1 ]; then
      echo "Generating LUKS2 recovery key on $dev (write it down and keep it safe!):"
      ${pkgs.systemd}/bin/systemd-cryptenroll --recovery-key "$dev"
    fi
    # PCR 7 = Secure Boot state only: survives firmware (fwupd) and kernel updates.
    echo "Enrolling TPM2 auto-unlock (PCR 7) on $dev..."
    ${pkgs.systemd}/bin/systemd-cryptenroll --wipe-slot=tpm2 --tpm2-device=auto --tpm2-pcrs=7 "$dev"
    echo "Done. The disk unlocks automatically from the next boot on."
  '';

  secureBootHelper = pkgs.writeShellScriptBin "vexel-secureboot-status" ''
    set -euo pipefail
    exec ${pkgs.sbctl}/bin/sbctl status
  '';
in
{
  config = lib.mkIf cfg.enable (lib.mkMerge [
    (lib.mkIf sec.tpm2.enable {
      # The systemd initrd unlocks via the enrolled TPM2 keyslot, falling back to
      # the passphrase prompt if PCR 7 no longer matches.
      boot.initrd.luks.devices = lib.mkIf (sec.tpm2.luksDevice != null) {
        ${sec.tpm2.luksDevice}.crypttabExtraOpts = [ "tpm2-device=auto" ];
      };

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
