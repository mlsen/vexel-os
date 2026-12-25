# VEXEL OS — Installation Guide

This guide covers both **QEMU/KVM UEFI testing** and **Bare-Metal USB installation**.

---

## 1. Prerequisites

- **UEFI firmware** (64-bit x86_64). Legacy BIOS is not supported by the automated `disko` layouts.
- **Secure Boot:** Disable Secure Boot in UEFI settings before booting the Live-ISO.
- **Storage:** At least 20 GiB free on the target SSD/NVMe drive (32 GiB+ recommended).
- **Optional Internet:** Base Desktop installs **100% offline** from the Live-ISO closure. Enabling the `dev` or `gaming` profiles during install requires internet access (or can be toggled later in `/etc/nixos/configuration.nix`).

---

## 2. Testing Safely in QEMU (`install-vm`)

Before touching real hardware, test the complete flow in a UEFI virtual machine:

```bash
# Fresh 32 GiB virtual NVMe + Live-ISO
nix run .#install-vm
```

Useful flags:
- `--offline`: removes the virtual NIC to test pure offline installation.
- `--keep-disk`: keeps the existing virtual NVMe (`~/.cache/vexel-os/install-vm/nvme.qcow2`) and `OVMF_VARS.fd`.
- `--boot-disk`: boots directly from the installed virtual NVMe (without the Live-ISO) straight into Plymouth → `vexel-greeter` → VEXEL DE.
- `--no-gl`: falls back to software `virtio-vga` if the host lacks VirGL/EGL support.
- `--memory 6144 --cores 6`: customizes VM resources.

---

## 3. Flashing a Bare-Metal Live-USB Stick

1. Build the ISO:
   ```bash
   # Compact Online Live-ISO (fetches packages from cache.nixos.org + vexel-os.cachix.org)
   nix build .#iso-online

   # Or: Full Offline Live-ISO (pre-bundles Base Desktop closure for 100% offline installs)
   nix build .#iso
   ```
2. Identify your USB drive carefully (`lsblk -o NAME,SIZE,TRAN,MODEL,MOUNTPOINTS`):
   ```bash
   lsblk
   ```
3. Flash the ISO (replace `/dev/sdX` with your actual USB stick — **never** a partition like `/dev/sdX1`!):
   ```bash
   sudo dd if=result/iso/vexel-os-*.iso of=/dev/sdX bs=4M status=progress oflag=sync
   sync
   ```
4. Reboot, open your UEFI boot menu (ThinkPad: `F12`, Desktop: `F8`/`F11`/`Del`), and boot the USB stick in **UEFI mode**.

---

## 4. Guided Installation (`vexel-install`)

The Live-ISO automatically boots into VEXEL DE and presents the **Welcome Dialog** (*Try VEXEL OS* vs *Install VEXEL OS*). You can also launch the installer anytime from the taskbar.

### Wizard Steps
1. **Region & Keyboard:** Select language (`Deutsch` / `English`), time zone, keyboard layout preset, test typing live (click **Live: US/DE** or press `Super+K`), and preview VEXEL themes.
2. **System Check:** Verifies UEFI boot, AC power, network/offline-closure status, and detected CPU/RAM/GPU.
3. **Storage & Encryption:**
   - Choose your target NVMe/SATA drive (the active Live-USB boot medium is automatically locked to prevent accidental erasure).
   - For dual boot, choose a separate root partition to format and an existing EFI System Partition of at least 500 MiB. Before formatting, the installer requires 100 MiB of available space for the first kernel and initrd. This estimate reserves one fifth of the partition budget for each of five generations. The actual size depends on your hardware. The installer counts recognized NixOS kernels and initrds toward that space only if you confirm their replacement.
   - Pick **Btrfs** (recommended: `@`, `@home`, `@nix`, `@log` with `compress=zstd`) or **ext4**.
   - Optionally enable **LUKS2 full-disk encryption** and enter your disk passphrase. It is asked for at boot with the first layout of the chosen preset; the installer says so at the field and does not accept a passphrase typed with another one.
4. **User & Host:** Set hostname, username, full name, password (hashed locally via `yescrypt`/SHA-512 — never stored in plaintext), and optional auto-login.
5. **Hardware & Profiles:** Review detected GPU driver preset (`auto` / `amd` / `intel` / NVIDIA, where the installer picks the driver generation that fits the card) and laptop power tuning (`thermald`, `power-profiles-daemon`, `upower`, `fwupd`), then toggle optional `dev` and `gaming` profiles.
6. **Summary, Config Preview & Install:**
   - Click **Preview NixOS Config** to inspect the exact `flake.nix`, `configuration.nix`, and `disko.nix` that will be written to `/etc/nixos/`.
   - Click **Install Now**. The installer first checks the internet connection (unless installing offline), looks for another NixOS on a shared EFI partition and evaluates the generated configuration; if any of this fails, the disk has not been touched. Then watch the live progress bar & log as `disko`, `nixos-generate-config`, and `nixos-install` run.
   - Click **Reboot Now** when finished and remove the USB stick!

---

## 5. Post-Install Management

Your installed system lives cleanly in `/etc/nixos/`:

```text
/etc/nixos/
├── flake.nix                  # Flake inputs (nixpkgs, vexel-os, disko)
├── flake.lock                 # Reproducible pinned revisions
├── configuration.nix          # Concise vexelOs.* & user settings
├── hardware-configuration.nix # Auto-generated kernel/initrd modules
├── disko.nix                  # Declarative partition & mount layout
└── vexel-managed.nix          # Reserved for GUI-managed declarative tweaks
```

### NVIDIA GPUs
Which driver works depends on the generation of the GPU. The installer picks it by the PCI device ID; set it yourself in `/etc/nixos/configuration.nix` if the screen stays black or the desktop is slow:

| GPU | `vexelOs.hardware.gpu` |
|---|---|
| GTX 16xx, RTX 20xx and newer (RTX 50xx needs this one) | `"nvidia-open"` |
| GTX 750, GTX 9xx, GTX 10xx, MX1xx to MX3xx, Titan V | `"nvidia-legacy-580"` |
| GTX 16xx up to RTX 40xx, if the open modules cause trouble | `"nvidia"` |

### Updating & Rolling Back
- Installed systems track the `stable` branch of `github:mlsen/vexel-os` (see `/etc/nixos/flake.nix`); `main` carries unreleased development.
- **GUI:** Open **VEXEL Store** → *System* tab to check for updates, rebuild, or roll back to any previous NixOS generation.
- **CLI:**
  ```bash
  # Update flake inputs and switch. /etc/nixos belongs to root, so `nh os switch --update`
  # cannot write flake.lock and stops with "Permission denied".
  sudo nix flake update --flake /etc/nixos
  nh os switch

  # Rebuild after editing /etc/nixos/configuration.nix
  nh os switch
  ```
- **Boot Menu Rollback:** If an update ever misbehaves, select any previous generation directly in `systemd-boot` at startup.
