# VEXEL OS

> **Lightweight, declarative Linux desktop distribution on 100% authentic NixOS — powered by VEXEL DE, a native Rust Wayland installer (`vexel-install`), and a native `greetd` login screen (`vexel-greeter`).**

## Highlights

- **100% Real NixOS:** No nixpkgs fork or custom package repositories. Installations emit a clean, editable flake in `/etc/nixos/` that works with both `nixos-rebuild` / `nh` and `vexel-store` GUI updates & rollbacks.
- **Cohesive Visual Identity:** Boot splash (`vexel-slate` Plymouth theme), login screen (`vexel-greeter`), installer (`vexel-install`), and desktop (`vexel-de`) all share the same VEXEL themes and lightweight native `vexel-ui` stack (`tiny-skia` + `cosmic-text` + `smithay-client-toolkit`).
- **Offline-First Live ISO:** Pre-bundles the canonical Base Desktop store closure + `disko` + local flake inputs under `/etc/vexel-os/offline-inputs/` so standard installations finish without internet access.
- **Declarative Storage (`disko`):** UEFI/GPT templates for **Btrfs** (`@`, `@home`, `@nix`, `@log` with `compress=zstd`) and **ext4**, each with optional **LUKS2** full-disk encryption.

## Repository Layout

| Path | Description |
|---|---|
| `modules/` | `nixosModules.vexel-os` (`base`, `branding`, `plymouth-theme`, `greeter`, `hardware`, `profiles/{desktop,dev,gaming}`) |
| `disko/` | Reusable UEFI/GPT `disko` layouts (`btrfs`, `btrfs-luks`, `ext4`, `ext4-luks`) |
| `crates/vexel-greeter/` | Multi-monitor Wayland `greetd` login greeter with user/session selection, layout switcher & power controls |
| `crates/vexel-install/` | Native 6-step Wayland GUI installer + hardware probe, NixOS flake generator & streaming `disko`/`nixos-install` runner |
| `iso/` | Bootable Live-/Installer-ISO (`default.nix`, `base-closure.nix`) & UEFI QEMU test harness (`install-vm.nix`) |
| `docs/INSTALL.md` | End-to-end QEMU VM testing & bare-metal USB installation guide |
| `docs/RELEASE.md` | Automated ISO release workflow & Cloudflare R2 / S3 hosting setup |

## Quick Start

### 1. Test End-to-End in UEFI QEMU/KVM (`install-vm`)

```bash
# Create a fresh 32 GiB virtual NVMe and boot the VEXEL OS Live-ISO (UEFI/OVMF + VirGL)
nix run .#install-vm

# Verify 100% offline installation (disables virtual network interface)
nix run .#install-vm -- --offline

# After installation finishes, boot directly from the installed virtual NVMe into vexel-greeter
nix run .#install-vm -- --boot-disk
```

### 2. Build the Bare-Metal Live-USB ISO

```bash
# Compact Online Live-ISO (auto-installs via cache.nixos.org + vexel-os.cachix.org)
nix build .#iso-online
ls -lh result/iso/*.iso

# Full Offline Live-ISO (bundles Base Desktop store closure & flake inputs)
nix build .#iso
ls -lh result/iso/*.iso
```

### 3. Local Development & Tests

```bash
# Enter dev shell with Rust toolchain & Wayland libs
nix develop

# Run Rust unit tests (greetd IPC, lsblk/lspci probe, flake generator, GUI render checks)
cargo test --workspace

# Run CLI dry-run to inspect generated /etc/nixos files without touching disks
cargo run -p vexel-install -- --dry-run-dir /tmp/vexel-preview --hostname thinkpad --username ml --encrypt

# Run full Nix flake evaluation & sandbox build checks
nix flake check
```

> **Tip (parallel development with `../vexel-de`):** `Cargo.toml` references `../vexel-de/crates/{vexel-ui,vexel-protocol,vexel-i18n}` directly for instant local Cargo builds. To build Nix outputs against uncommitted local `vexel-de` changes before pushing, pass `--override-input vexel-de path:../vexel-de`.

See [docs/INSTALL.md](docs/INSTALL.md) for flashing a USB stick, bare-metal UEFI setup, and post-install management.
