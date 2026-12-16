# Repository Guidelines (VEXEL OS)

## Git Workflow
- **Commit frequently:** Make small, focused commits after each completed feature, fix, or self-contained refactoring once relevant tests/checks pass — avoid accumulating large multi-feature uncommitted diffs.
- **Conventional Commits:** Follow the repository's commit style (`feat:`, `fix:`, `refactor:`, `docs:`, `chore:`, with optional scope like `feat(install): ...`).
- **Push only when requested** by the user, unless explicitly agreed otherwise.

## Verification & VM Debugging
- **Local Cargo checks:** `nix develop --command cargo fmt`, `nix develop --command cargo clippy --workspace --all-targets -- -D warnings`, `nix develop --command cargo test --workspace` and `nix flake check`. CI (`.github/workflows/checks.yml`) fails on unformatted code or clippy warnings (`nix build .#checks.x86_64-linux.fmt` / `.clippy`).
- **Testing against local uncommitted `vexel-de`:** pass `--override-input vexel-de path:../vexel-de` to `nix build` / `nix run`.
- **Headless / automated UEFI VM testing (`nix run .#install-vm`):**
  - Automatically opens a QMP debug socket at `${XDG_CACHE_HOME:-$HOME/.cache}/vexel-os/install-vm/qmp.sock` (override via `--qmp-socket <PATH>` or `VEXEL_VM_QMP_SOCKET`) and logs serial output to `serial.log`.
  - Use `--headless` for background/agent runs, `--offline` for offline install checks, and `--boot-disk` to boot the installed NVMe.
  - Inspect and drive the VM (including UEFI, Plymouth, `vexel-greeter`, and `vexel-install`) via `vexel-ctl vm` (from `../vexel-de`) or the `vexel-mcp` server (`vexel_vm_status`, `vexel_vm_screenshot`, `vexel_vm_send_key`, `vexel_vm_serial`):
    ```bash
    vexel-ctl vm status
    vexel-ctl vm screenshot /tmp/vexel-os-vm.png
    vexel-ctl vm key tab ret
    vexel-ctl vm serial --lines 120
    ```
