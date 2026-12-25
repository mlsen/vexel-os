#!/usr/bin/env python3
"""Checks that every installation the offline medium promises can be built without internet.

    nix develop --command python3 scripts/check-offline-iso.py [--profiles]

Generates configurations the way the installer does, and walks the derivation graph of each
one: an output is available if it is on the medium or can be built there from available
inputs. Anything that would have to be downloaded is reported, together with what needs it.
Only evaluates; nothing is installed. The medium's store content is built if necessary.

--profiles does this for every hardware profile the installer can pick, too, and evaluates
each of them with every graphics preset it can be combined with (the NVIDIA driver needs
internet, so there it is only about contradictions between the profile and VEXEL OS).
"""
import argparse
import concurrent.futures
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile

REPO = pathlib.Path(__file__).resolve().parent.parent
STORE = "/nix/store/"


class Failed(Exception):
    pass


def attempt(*cmd):
    done = subprocess.run(cmd, capture_output=True, text=True, cwd=REPO)
    if done.returncode:
        raise Failed(f"{' '.join(cmd[:4])} …\n{done.stderr[-3000:]}")
    return done.stdout


def run(*cmd):
    try:
        return attempt(*cmd)
    except Failed as err:
        sys.exit(str(err))


def installer_binary():
    """Use Cargo's actual output path, including CARGO_TARGET_DIR and build.target."""
    messages = run("cargo", "build", "-q", "--message-format=json-render-diagnostics", "-p", "vexel-install")
    for line in messages.splitlines():
        event = json.loads(line)
        if (event["reason"] == "compiler-artifact" and event.get("executable")
                and event["target"]["name"] == "vexel-install"):
            return event["executable"]
    sys.exit("Cargo did not report a vexel-install executable")


def medium_paths(config):
    iso = f'(builtins.getFlake "git+file://{REPO}").nixosConfigurations.{config}'
    info = run("nix", "build", "--impure", "--no-link", "--print-out-paths", "--expr",
               f"{iso}.pkgs.closureInfo {{ rootPaths = {iso}.config.isoImage.storeContents; }}")
    return set(pathlib.Path(info.strip(), "store-paths").read_text().split())


# name -> (CLI arguments of the dry run, [(text in configuration.nix, replacement)])
LUKS = ["--encrypt"]
DUAL_BOOT = ["--esp", "/dev/nvme0n1p1", "--root", "/dev/nvme0n1p4"]
TPM2 = ('snapshots.enable = true;', 'snapshots.enable = true;\n    security.tpm2.enable = true;')
VARIANTS = {
    "btrfs": ([], []),
    "sata disk": (["--disk", "/dev/sda"], []),
    "luks": (LUKS, []),
    "luks + tpm2": (LUKS, [TPM2]),
    "ext4": (["--fs", "ext4"], []),
    "ext4 + luks": (["--fs", "ext4", *LUKS], []),
    "laptop + fingerprint": ([], [("laptop = false;", "laptop = true;\n      fingerprint = true;")]),
    "laptop, no reader": ([], [("laptop = false;", "laptop = true;")]),
    "no snapshots": ([], [("snapshots.enable = true;", "")]),
    "auto-login": ([], [("autoLoginUser = null;", 'autoLoginUser = "user";')]),
    "hibernation": ([], [("snapshots.enable = true;",
                          "hibernation = { enable = true; swapSizeMb = 8192; };")]),
    "dual boot": (DUAL_BOOT, []),
    "dual boot, ext4": (["--fs", "ext4", *DUAL_BOOT], []),
    "amd": ([], [('gpu = "auto";', 'gpu = "amd";')]),
    "intel": ([], [('gpu = "auto";', 'gpu = "intel";')]),
    "english": (["--theme", "catppuccin-latte"], [
        ('"de_DE.UTF-8"', '"en_US.UTF-8"'), ('"Europe/Berlin"', '"America/New_York"')]),
    "french keyboard": ([], [('layout = "us,de"', 'layout = "fr,us"'),
                             ('variant = "altgr-intl,"', 'variant = ","')]),
}


def dual_boot_filesystems(ext4):
    """What nixos-generate-config writes about the mounted partitions."""
    mounts = {"/": "@"} if ext4 else {"/": "@", "/home": "@home", "/nix": "@nix", "/var/log": "@log"}
    lines = [f'fileSystems."{at}" = {{ device = "/dev/disk/by-uuid/1b2c"; '
             + ('fsType = "ext4"; };' if ext4 else f'fsType = "btrfs"; options = [ "subvol={sub}" ]; }};')
             for at, sub in mounts.items()]
    lines.append('fileSystems."/boot" = { device = "/dev/disk/by-uuid/3D4E"; fsType = "vfat"; };')
    return "".join(f"  {line}\n" for line in lines) + "}\n"


def hardware_profiles():
    """Every nixos-hardware profile the installer may pick."""
    source = (REPO / "crates/vexel-install/src/probe.rs").read_text()
    matcher = source[source.index("pub fn match_nixos_hardware_profile"):].split("\n}", 1)[0]
    names = set(re.findall(r'"((?:[a-z0-9]+-)+[a-z0-9]+)"', matcher))
    known = set(json.loads(run("nix", "eval", "--json", ".#nixosConfigurations.vexel-os-test", "--apply",
                               f'_: builtins.attrNames (builtins.getFlake "git+file://{REPO}").inputs.nixos-hardware.nixosModules',
                               "--impure")))
    if not names:
        sys.exit("No hardware profiles found in the installer's matcher")
    if missing := names - known:
        sys.exit("Installer profiles missing from nixos-hardware: " + ", ".join(sorted(missing)))
    return sorted(names)


# Models with an AMD processor whose profile name does not say so.
AMD_MODELS = re.compile(r"-amd\b|asus-ally|zephyrus-ga")


def gpu_edit(preset, integrated=None):
    prime = "" if not integrated else f"""
      prime = {{
        enable = true;
        integratedGpu = "{integrated}";
        integratedBusId = "PCI:4:0:0";
        nvidiaBusId = "PCI:9:0:0";
      }};"""
    return ("configuration.nix", 'gpu = "auto";', f'gpu = "{preset}";{prime}')


def profile_variants():
    """name -> variant like VARIANTS, and the names of those that are only evaluated."""
    variants, only_evaluated = {}, set()
    for profile in hardware_profiles():
        # The same lines as generator.rs writes for a detected machine.
        module = [
            ("configuration.nix", "laptop = false;", "laptop = true;"),
            ("flake.nix", 'disko.follows = "vexel-os/disko";',
             'disko.follows = "vexel-os/disko";\n    nixos-hardware.follows = "vexel-os/nixos-hardware";'),
            ("flake.nix", "vexel-os, disko, ...", "vexel-os, disko, nixos-hardware, ..."),
            ("flake.nix", "\n        ./configuration.nix",
             f'\n        nixos-hardware.nixosModules."{profile}"\n        ./configuration.nix'),
        ]
        cpu = "amd" if AMD_MODELS.search(profile) else "intel"
        for name, edit, offline in [
            # The variants with NVIDIA are only picked together with the NVIDIA driver,
            # and then the installer refuses to work offline.
            (cpu, gpu_edit(cpu), "nvidia" not in profile),
            ("auto", gpu_edit("auto"), False),
            ("nvidia-open", gpu_edit("nvidia-open", cpu), False),
            ("nvidia-legacy-580", gpu_edit("nvidia-legacy-580", cpu), False),
        ]:
            name = f"profile {profile}, {name}"
            variants[name] = ([], [*module, edit])
            if not offline:
                only_evaluated.add(name)
    return variants, only_evaluated


# What nixos-generate-config finds on real machines, unlike in the base closure.
HARDWARE = """{ lib, modulesPath, ... }: {
  imports = [ (modulesPath + "/installer/scan/not-detected.nix") ];
  boot.initrd.availableKernelModules =
    [ "nvme" "xhci_pci" "thunderbolt" "usbhid" "usb_storage" "sd_mod" "rtsx_pci_sdmmc" ];
  boot.kernelModules = [ "kvm-%s" ];
  hardware.cpu.%s.updateMicrocode = lib.mkDefault true;
  nixpkgs.hostPlatform = "x86_64-linux";
}
"""


def generate(root, installer, item):
    index, (name, (args, edits)) = item
    target = root / f"v{index}"
    run(installer, "--dry-run-dir", str(target),
        *([] if "--disk" in args else ["--disk", "/dev/nvme0n1"]), *args)
    files = {f: (target / f).read_text() for f in ("configuration.nix", "flake.nix")}
    text = files["configuration.nix"]
    text = re.sub(r"laptop = \w+;(\s*(fingerprint|nixosHardwareProfile) = [^;]+;)*", "laptop = false;", text)
    text = re.sub(r'gpu = "[\w-]+";(\s*prime = \{.*?\};)?', 'gpu = "auto";', text, flags=re.S)
    files["configuration.nix"] = text
    for *file, old, new in edits:
        file = file[0] if file else "configuration.nix"
        if old not in files[file]:
            sys.exit(f"{name}: the installer no longer writes {old!r}")
        files[file] = files[file].replace(old, new)
    for file, text in files.items():
        (target / file).write_text(text)
    hardware = HARDWARE % (("amd",) * 2 if index % 2 else ("intel",) * 2)
    dual_boot = "--root" in args
    if dual_boot:
        hardware = hardware.rstrip().removesuffix("}") + dual_boot_filesystems("ext4" in args)
    (target / "hardware-configuration.nix").write_text(hardware)
    host = re.search(r'nixosConfigurations\."?([\w-]+)', files["flake.nix"])[1]
    base = f"path:{target}#nixosConfigurations.{host}.config.system.build"
    opts = ["--override-input", "vexel-os", f"git+file://{REPO}", "--no-write-lock-file"]
    try:
        return name, [attempt("nix", "eval", "--raw", *opts, f"{base}.{attr}.drvPath")
                      for attr in ("toplevel", "destroyFormatMount")
                      if not dual_boot or attr == "toplevel"]
    except Failed as err:
        return name, err


def main():
    cli = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    cli.add_argument("--iso", default="vexel-iso", help="ISO configuration to check")
    cli.add_argument("--only", help="check only variants whose name contains this")
    cli.add_argument("--have", help="file with the medium's store paths instead of --iso")
    cli.add_argument("--profiles", action="store_true",
                     help="also check every hardware profile the installer can pick")
    cli.add_argument("--jobs", type=int, default=4)
    opts = cli.parse_args()

    only_evaluated = set()
    if opts.profiles:
        profiles, only_evaluated = profile_variants()
        VARIANTS.update(profiles)
    variants = {n: v for n, v in VARIANTS.items() if not opts.only or opts.only in n}
    if not variants:
        cli.error(f"No variants match --only {opts.only!r}")
    installer = installer_binary()
    with tempfile.TemporaryDirectory() as tmp, \
            concurrent.futures.ThreadPoolExecutor(opts.jobs) as pool:
        medium = pool.submit(
            lambda: set(open(opts.have).read().split()) if opts.have else medium_paths(opts.iso))
        tops = dict(pool.map(lambda i: generate(pathlib.Path(tmp), installer, i), enumerate(variants.items())))
        have = medium.result()

    # Not evaluating at all is the worst case: it fails after the disk has been erased.
    broken = {name: err for name, err in tops.items() if isinstance(err, Failed)}
    for name, err in broken.items():
        print(f"FAIL  {name}: does not evaluate")
        text = str(err)
        reason = text[text.rfind("error:"):].strip().splitlines()
        print("\n".join(f"        {line.strip()}" for line in reason[:6]))
    evaluated = [name for name in tops if name in only_evaluated and name not in broken]
    for name in evaluated:
        print(f"ok    {name} (evaluates)")
    tops = {name: drvs for name, drvs in tops.items() if name not in broken and name not in evaluated}
    if not tops:
        sys.exit(bool(broken))
    shown = json.loads(run("nix", "derivation", "show", "-r", *sum(tops.values(), [])))

    full = lambda path: path if path.startswith(STORE) else STORE + path
    graph = {full(k): v for k, v in shown.get("derivations", shown).items()}
    sys.setrecursionlimit(100000)
    known = {}

    def output(drv, name):
        path = graph[drv]["outputs"][name].get("path")
        return path and full(path)

    def inputs(drv):
        node = graph[drv]
        drvs = node.get("inputs", {}).get("drvs") or node.get("inputDrvs") or {}
        return [(full(k), n) for k, v in drvs.items() for n in v["outputs"]]

    def sources(drv):
        node = graph[drv]
        return [full(s) for s in node.get("inputs", {}).get("srcs") or node.get("inputSrcs") or []]

    def available(drv, name):
        return output(drv, name) in have or buildable(drv)

    def buildable(drv):
        if drv not in known:
            fixed = any("hash" in o for o in graph[drv]["outputs"].values())
            # Sources are copied out of the flake inputs during evaluation: always there.
            known[drv] = not fixed and all(available(d, n) for d, n in inputs(drv))
        return known[drv]

    def missing(drv, seen, found):
        """The packages to blame: descends through what is assembled on the target."""
        for dep, name in inputs(drv):
            if available(dep, name) or (dep, name) in seen:
                continue
            seen.add((dep, name))
            env = graph[dep].get("env", {})
            env = env | json.loads(env.get("__json", "{}")) | graph[dep].get("structuredAttrs", {})
            if env.get("src") or env.get("srcs") or env.get("outputHash"):
                found[output(dep, name) or dep] = drv
            else:
                missing(dep, seen, found)

    failed = bool(broken)
    for name, drvs in tops.items():
        found = {}
        for drv in drvs:
            if not buildable(drv):
                missing(drv, set(), found)
        unavailable = bool(found) or not all(map(buildable, drvs))
        print(f"{'FAIL' if unavailable else 'ok  '}  {name}")
        for path, user in sorted(found.items(), key=lambda i: i[0][44:]):
            print(f"        {path[44:]}  (for {user[44:-4]})")
        failed |= unavailable
    sys.exit(failed)


if __name__ == "__main__":
    os.environ["CARGO_TERM_QUIET"] = "true"
    main()
