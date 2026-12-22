{ self, nixpkgs, diskoLayout ? "btrfs", ... }:
# Canonical VEXEL OS base system evaluated solely to anchor its full closure
# inside the Live-ISO SquashFS (`isoImage.storeContents`), enabling fast 100%
# offline installations without downloading packages during `nixos-install`.
nixpkgs.lib.nixosSystem {
  system = "x86_64-linux";
  modules = [
    self.nixosModules.vexel-os
    self.diskoLayouts.${diskoLayout}
    ({ lib, ... }: {
      vexelOs = {
        enable = true;
        hostName = "vexel";
        timeZone = "Europe/Berlin";
        locale = "de_DE.UTF-8";
        theme = "catppuccin-frappe";
        hardware = {
          gpu = "auto";
          laptop = true;
        };
        profiles = {
          desktop.enable = true;
          dev.enable = false;
          gaming.enable = false;
        };
        greeter.enable = true;

        # What vexel-install switches on by itself: /home snapshots are the default
        # on Btrfs, the fingerprint login when a reader is found, TPM2 unlocking when
        # the disk is encrypted and a TPM is present. Their packages (snapper,
        # fprintd, tpm2-tools …) must be in the closure, or such an offline
        # installation fails in nixos-install, after the disk has been erased.
        snapshots.enable = true;
        hardware.fingerprint = true;
        security.tpm2.enable = true;
      };

      # Ensure initrd modules for both Btrfs/ext4 & LUKS2 + NVMe/SATA/VirtIO are cached in the closure
      boot.initrd.availableKernelModules = [
        "nvme"
        "xhci_pci"
        "ahci"
        "usb_storage"
        "sd_mod"
        "virtio_pci"
        "virtio_blk"
        "virtio_scsi"
        "dm_mod"
        "dm_crypt"
        "btrfs"
        "ext4"
        "vfat"
      ];

      boot.supportedFilesystems = [ "btrfs" "ext4" "vfat" ];

      users.users.vexel = {
        isNormalUser = true;
        extraGroups = [ "wheel" "video" "input" "audio" "networkmanager" ];
        initialPassword = "vexel";
      };

      # Keep stateVersion aligned with generator.rs
      system.stateVersion = lib.mkDefault "26.11";
    })
  ];
}
