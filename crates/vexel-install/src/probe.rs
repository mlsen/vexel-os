use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

use serde::Deserialize;

pub const DEFAULT_OFFLINE_INPUTS_DIR: &str = "/etc/vexel-os/offline-inputs";

/// Flake overrides shipped together by the offline image in iso/default.nix.
pub const OFFLINE_INPUTS: [(&str, &str); 7] = [
    ("vexel-os", "vexel-os"),
    ("vexel-os/nixpkgs", "nixpkgs"),
    ("vexel-os/vexel-de", "vexel-de"),
    ("vexel-os/vexel-de/crane", "crane"),
    ("vexel-os/disko", "disko"),
    ("vexel-os/nixos-hardware", "nixos-hardware"),
    ("vexel-os/vexel-mail", "vexel-mail"),
];

pub fn missing_offline_input(base: &Path) -> Option<&'static str> {
    OFFLINE_INPUTS
        .into_iter()
        .find_map(|(_, name)| (!base.join(name).join("flake.nix").is_file()).then_some(name))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuVendor {
    Auto,
    Amd,
    Intel,
    Nvidia,
}

impl GpuVendor {
    pub fn as_nix_str(self) -> &'static str {
        match self {
            GpuVendor::Auto => "auto",
            GpuVendor::Amd => "amd",
            GpuVendor::Intel => "intel",
            GpuVendor::Nvidia => "nvidia",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            GpuVendor::Auto => "Auto (Generic / Mesa)",
            GpuVendor::Amd => "AMD Radeon (amdgpu)",
            GpuVendor::Intel => "Intel Graphics (i915 / Xe)",
            GpuVendor::Nvidia => "NVIDIA (proprietary + KMS)",
        }
    }
}

/// Which NVIDIA driver a card needs. The generations are told apart by the PCI device
/// ID (NVIDIA's list of supported products for driver 620).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NvidiaDriver {
    /// Turing (GTX 16xx, RTX 20xx) and newer: open kernel modules.
    Open,
    /// Maxwell, Pascal and Volta: driver 580 is the last one that knows them.
    Legacy580,
    /// The current driver with closed modules, for a card that could not be identified.
    Current,
}

impl NvidiaDriver {
    /// The value for `vexelOs.hardware.gpu`.
    pub fn as_nix_str(self) -> &'static str {
        match self {
            NvidiaDriver::Open => "nvidia-open",
            NvidiaDriver::Legacy580 => "nvidia-legacy-580",
            NvidiaDriver::Current => "nvidia",
        }
    }

    /// `None`: older than every driver VEXEL OS offers (Kepler and before). Only the
    /// free driver works there, and NVIDIA's own would leave the screen black.
    pub fn for_device(device_id: Option<u32>) -> Option<Self> {
        match device_id {
            None => Some(NvidiaDriver::Current),
            Some(0x1e00..) => Some(NvidiaDriver::Open),
            Some(0x1340..) => Some(NvidiaDriver::Legacy580),
            Some(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionInfo {
    pub name: String,
    pub path: String,
    pub start_sector: u64,
    pub size_bytes: u64,
    pub read_only: bool,
    pub part_uuid: Option<String>,
    pub fs_uuid: Option<String>,
    pub fstype: Option<String>,
    pub label: Option<String>,
    pub mountpoints: Vec<String>,
    /// GPT partition type GUID (lowercase) or MBR type (e.g. `0xef`), if known.
    pub parttype: Option<String>,
    /// `true` for device-mapper children (e.g. an opened LUKS volume), never installable.
    pub is_mapper: bool,
}

/// What tells one disk from another independently of its `/dev` name, which the
/// kernel hands out in detection order (a USB disk plugged in later can take over
/// `/dev/sdb`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskIdentity {
    pub size_bytes: u64,
    pub model: String,
    pub serial: String,
    /// Kernel disk sequence number. Even identical USB drives without serials
    /// get a new number when a device name is reused.
    pub disk_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskInfo {
    pub name: String,
    pub path: String,
    pub model: String,
    pub serial: String,
    pub disk_seq: u64,
    pub size_bytes: u64,
    pub transport: String,
    pub removable: bool,
    pub is_boot_medium: bool,
    pub partitions: Vec<PartitionInfo>,
}

impl DiskInfo {
    pub fn identity(&self) -> DiskIdentity {
        DiskIdentity {
            size_bytes: self.size_bytes,
            model: self.model.clone(),
            serial: self.serial.clone(),
            disk_seq: self.disk_seq,
        }
    }

    pub fn display_title(&self) -> String {
        if self.model.is_empty() {
            self.path.clone()
        } else {
            format!("{} ({})", self.model, self.path)
        }
    }

    pub fn transport_badge(&self) -> String {
        if self.transport.is_empty() {
            if self.name.starts_with("nvme") {
                "NVMe".into()
            } else if self.name.starts_with("vd") {
                "VirtIO".into()
            } else {
                "DISK".into()
            }
        } else {
            self.transport.to_ascii_uppercase()
        }
    }
}

/// What was present when a partition was selected. A dual boot may use
/// partitions on two different drives, independent of the whole-disk picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionIdentity {
    disk: DiskIdentity,
    partition: PartitionInfo,
}

impl PartitionIdentity {
    pub fn find(disks: &[DiskInfo], path: &str) -> Option<Self> {
        disks.iter().filter(|d| !d.is_boot_medium).find_map(|disk| {
            let partition = disk.partitions.iter().find(|p| p.path == path)?;
            Some(Self {
                disk: disk.identity(),
                partition: partition.clone(),
            })
        })
    }

    pub fn verify(
        disks: &[DiskInfo],
        path: &str,
        expected: Option<&Self>,
        blocker: fn(&PartitionInfo) -> Option<PartitionBlocker>,
    ) -> Result<(), String> {
        let current = Self::find(disks, path)
            .ok_or_else(|| format!("{path} is missing or on the boot medium."))?;
        if let Some(reason) = blocker(&current.partition) {
            return Err(format!("Refusing to use {path}: {}", reason.label(false)));
        }
        if Some(&current) != expected {
            return Err(format!(
                "{path} has changed since it was selected. Re-scan and select the target again."
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    pub ssid: String,
    pub signal: u8,
    pub secured: bool,
    pub active: bool,
    /// nmcli SECURITY field, e.g. `WPA2`, `WPA2 WPA3`, `WPA3`, `802.1X`.
    pub security: String,
}

#[derive(Debug, Clone)]
pub struct SystemProbe {
    pub is_uefi: bool,
    pub is_laptop: bool,
    pub on_ac_power: bool,
    pub battery_percent: Option<u8>,
    /// Filled in by the caller ([`detect_network`]): the answer can take seconds.
    pub network: NetworkState,
    pub offline_ready: bool,
    pub offline_inputs_dir: PathBuf,
    pub gpu_vendor: GpuVendor,
    /// PRIME render offload for an NVIDIA GPU next to an integrated one.
    pub gpu_prime: Option<PrimeOffload>,
    pub nvidia_driver: NvidiaDriver,
    /// There is an NVIDIA GPU, but none that NVIDIA's drivers still support.
    pub nvidia_too_old: bool,
    pub gpu_description: String,
    pub memory_gib: f32,
    pub cpu_model: String,
    pub dmi_model: String,
    pub detected_hw_profile: Option<String>,
    /// Only exact matches are applied automatically.
    pub detected_hw_profile_exact: bool,
    pub has_tpm2: bool,
    pub has_fingerprint: bool,
    pub wifi_networks: Vec<WifiNetwork>,
    pub disks: Vec<DiskInfo>,
    /// Running from the live medium (and not on an installed system).
    pub is_live_medium: bool,
}

impl SystemProbe {
    pub fn detect() -> Self {
        let is_uefi = Path::new("/sys/firmware/efi").is_dir();
        let (is_laptop, on_ac_power, battery_percent) = detect_power_and_laptop();
        let offline_inputs_dir = std::env::var_os("VEXEL_OFFLINE_INPUTS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_OFFLINE_INPUTS_DIR));
        let offline_ready = missing_offline_input(&offline_inputs_dir).is_none();
        let GpuDetection {
            vendor: gpu_vendor,
            prime: gpu_prime,
            nvidia_driver,
            nvidia_too_old,
            vendors: gpu_vendors,
            description: gpu_description,
        } = detect_gpu();
        let memory_gib = detect_memory_gib();
        let cpu_model = detect_cpu_model();
        let (dmi_model, hw_match) = detect_dmi_and_hw_profile(gpu_vendors);
        let detected_hw_profile = hw_match.map(|m| m.attr.to_string());
        let detected_hw_profile_exact = hw_match.is_some_and(|m| m.exact);
        let has_tpm2 = Path::new("/dev/tpmrm0").exists() || Path::new("/dev/tpm0").exists();
        let has_fingerprint = detect_fingerprint_reader();
        // Scanned asynchronously by the UI (nmcli can take seconds).
        let wifi_networks = Vec::new();
        let disks = detect_disks().unwrap_or_default();
        let is_live_medium = fs::read_to_string("/proc/self/mounts")
            .map(|mounts| mounts_show_live_medium(&mounts))
            .unwrap_or(false);

        Self {
            is_uefi,
            is_laptop,
            on_ac_power,
            battery_percent,
            network: NetworkState::Checking,
            offline_ready,
            offline_inputs_dir,
            gpu_vendor,
            gpu_prime,
            nvidia_driver,
            nvidia_too_old,
            gpu_description,
            memory_gib,
            cpu_model,
            dmi_model,
            detected_hw_profile,
            detected_hw_profile_exact,
            has_tpm2,
            has_fingerprint,
            wifi_networks,
            disks,
            is_live_medium,
        }
    }

    /// Without a connection the installation uses what is on the medium, if it is there.
    pub fn falls_back_to_offline(&self) -> bool {
        self.offline_ready
            && matches!(
                self.network,
                NetworkState::Offline | NetworkState::NoInternet
            )
    }

    pub fn first_installable_disk(&self) -> Option<&DiskInfo> {
        self.disks.iter().find(|d| !d.is_boot_medium)
    }
}

#[derive(Debug, Deserialize)]
struct LsblkRoot {
    #[serde(default)]
    blockdevices: Vec<LsblkDevice>,
}

#[derive(Debug, Deserialize)]
struct LsblkDevice {
    name: String,
    path: Option<String>,
    #[serde(default)]
    size: Option<serde_json::Value>,
    model: Option<String>,
    #[serde(default)]
    serial: Option<String>,
    #[serde(rename = "disk-seq")]
    disk_seq: Option<serde_json::Value>,
    start: Option<serde_json::Value>,
    partuuid: Option<String>,
    uuid: Option<String>,
    tran: Option<String>,
    #[serde(default)]
    rm: Option<serde_json::Value>,
    #[serde(default)]
    ro: Option<serde_json::Value>,
    #[serde(rename = "type")]
    dev_type: Option<String>,
    fstype: Option<String>,
    label: Option<String>,
    #[serde(default)]
    parttype: Option<String>,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    #[serde(default)]
    mountpoint: Option<String>,
    #[serde(default)]
    children: Vec<LsblkDevice>,
}

fn parse_u64_val(val: Option<&serde_json::Value>) -> u64 {
    match val {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

fn parse_bool_val(val: Option<&serde_json::Value>) -> bool {
    match val {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0) != 0,
        Some(serde_json::Value::String(s)) => matches!(s.trim(), "1" | "true" | "TRUE"),
        _ => false,
    }
}

fn collect_mountpoints(dev: &LsblkDevice) -> Vec<String> {
    let mut out = Vec::new();
    for s in dev.mountpoints.iter().flatten() {
        if !s.trim().is_empty() {
            out.push(s.trim().to_string());
        }
    }
    if let Some(ref mp) = dev.mountpoint {
        let s = mp.trim();
        if !s.is_empty() && !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    out
}

/// The NixOS live image mounts its medium at `/iso` and the squashfs store at
/// `/nix/.ro-store`; an installed system has neither.
pub fn mounts_show_live_medium(proc_mounts: &str) -> bool {
    proc_mounts
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .any(|mp| matches!(mp, "/iso" | "/nix/.ro-store" | "/run/initramfs/live"))
}

fn is_protected_mountpoint(mp: &str) -> bool {
    matches!(
        mp,
        "/" | "/boot"
            | "/boot/efi"
            | "/nix"
            | "/nix/store"
            | "/nix/.ro-store"
            | "/nix/.rw-store"
            | "/iso"
            | "/run/initramfs/live"
    ) || mp.starts_with("/iso/")
        || mp.starts_with("/nix/.")
}

fn device_tree_has_protected_mount(dev: &LsblkDevice) -> bool {
    if collect_mountpoints(dev)
        .iter()
        .any(|m| is_protected_mountpoint(m))
    {
        return true;
    }
    dev.children.iter().any(device_tree_has_protected_mount)
}

fn flatten_partitions(children: &[LsblkDevice], out: &mut Vec<PartitionInfo>) {
    for child in children {
        let dtype = child.dev_type.as_deref().unwrap_or("");
        if dtype == "part" || dtype == "crypt" {
            let path = child
                .path
                .clone()
                .unwrap_or_else(|| format!("/dev/{}", child.name));
            out.push(PartitionInfo {
                name: child.name.clone(),
                path,
                start_sector: parse_u64_val(child.start.as_ref()),
                size_bytes: parse_u64_val(child.size.as_ref()),
                read_only: parse_bool_val(child.ro.as_ref()),
                part_uuid: child.partuuid.clone(),
                fs_uuid: child.uuid.clone(),
                fstype: child.fstype.clone().filter(|s| !s.trim().is_empty()),
                label: child.label.clone().filter(|s| !s.trim().is_empty()),
                mountpoints: collect_mountpoints(child),
                parttype: child
                    .parttype
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty()),
                is_mapper: dtype == "crypt",
            });
        }
        flatten_partitions(&child.children, out);
    }
}

pub fn parse_lsblk_json(json: &str) -> Result<Vec<DiskInfo>, String> {
    let parsed: LsblkRoot =
        serde_json::from_str(json).map_err(|e| format!("lsblk JSON parse error: {e}"))?;
    let mut disks = Vec::new();

    for dev in parsed.blockdevices {
        let dtype = dev.dev_type.as_deref().unwrap_or("");
        if dtype != "disk" {
            continue;
        }
        if dev.name.starts_with("loop")
            || dev.name.starts_with("zram")
            || dev.name.starts_with("ram")
            || dev.name.starts_with("sr")
            || (dev.name.starts_with("mmcblk")
                && (dev.name.contains("boot") || dev.name.ends_with("rpmb")))
        {
            continue;
        }
        let size_bytes = parse_u64_val(dev.size.as_ref());
        let read_only = parse_bool_val(dev.ro.as_ref());
        if size_bytes == 0 || read_only {
            continue;
        }

        let path = dev
            .path
            .clone()
            .unwrap_or_else(|| format!("/dev/{}", dev.name));
        let model = dev.model.as_deref().unwrap_or("").trim().to_string();
        let serial = dev.serial.as_deref().unwrap_or("").trim().to_string();
        let transport = dev.tran.as_deref().unwrap_or("").trim().to_string();
        let removable = parse_bool_val(dev.rm.as_ref());
        let is_boot_medium = device_tree_has_protected_mount(&dev);
        let mut partitions = Vec::new();
        flatten_partitions(&dev.children, &mut partitions);

        disks.push(DiskInfo {
            name: dev.name,
            path,
            model,
            serial,
            disk_seq: parse_u64_val(dev.disk_seq.as_ref()),
            size_bytes,
            transport,
            removable,
            is_boot_medium,
            partitions,
        });
    }

    // Sort installable internal drives first, protected boot media last
    disks.sort_by(|a, b| {
        a.is_boot_medium
            .cmp(&b.is_boot_medium)
            .then_with(|| a.removable.cmp(&b.removable))
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(disks)
}

pub fn detect_disks() -> Result<Vec<DiskInfo>, String> {
    let out = Command::new("lsblk")
        .args([
            "--json",
            "--bytes",
            "--output",
            "NAME,PATH,SIZE,MODEL,SERIAL,DISK-SEQ,TRAN,RM,RO,TYPE,MOUNTPOINTS,FSTYPE,LABEL,PARTTYPE,START,PARTUUID,UUID",
        ])
        .output()
        .map_err(|e| format!("failed to run lsblk: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "lsblk exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    parse_lsblk_json(&String::from_utf8_lossy(&out.stdout))
}

/// Last check before a whole disk is erased: `path` must still be the disk the user
/// confirmed (same size, model and serial number) and must not carry the running
/// system. `disks` is a fresh [`detect_disks`] result.
pub fn verify_target_disk(
    disks: &[DiskInfo],
    path: &str,
    expected: Option<&DiskIdentity>,
) -> Result<(), String> {
    let Some(disk) = disks.iter().find(|d| d.path == path) else {
        return Err(format!(
            "Refusing to erase {path}: the disk is no longer present."
        ));
    };
    if disk.is_boot_medium {
        return Err(format!(
            "Refusing to erase {path}: it holds the running system (boot medium)."
        ));
    }
    if let Some(want) = expected {
        let now = disk.identity();
        if now != *want {
            let describe = |id: &DiskIdentity| {
                format!(
                    "{} {}{}",
                    if id.model.is_empty() {
                        "disk"
                    } else {
                        id.model.as_str()
                    },
                    format_bytes(id.size_bytes),
                    if id.serial.is_empty() {
                        String::new()
                    } else {
                        format!(", serial {}", id.serial)
                    }
                )
            };
            return Err(format!(
                "Refusing to erase {path}: it is now a different disk ({}) than the one selected ({}). Re-scan and select the target again.",
                describe(&now),
                describe(want)
            ));
        }
    }
    Ok(())
}

/// GPT type GUID of an EFI System Partition.
pub const GPT_ESP: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
const GPT_MS_RESERVED: &str = "e3c9e316-0b5c-4db8-817d-f92df00215ae";
const GPT_WIN_RECOVERY: &str = "de94bba4-06d1-4d40-a16a-bfd50179d6ac";
/// systemd-boot keeps every kernel + initrd generation on the ESP: the default
/// 100 MB Windows ESP fills up after the first rebuild.
pub const MIN_DUALBOOT_ESP_BYTES: u64 = 500 * 1024 * 1024;
pub const DUALBOOT_GENERATIONS: u64 = 5;
pub const MIN_DUALBOOT_ROOT_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// Why a partition must not be used in dual-boot mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionBlocker {
    ReadOnly,
    Mounted,
    Mapper,
    Windows,
    BitLocker,
    Encrypted,
    SystemPartition,
    FatData,
    RaidOrLvm,
    NotEsp,
    TooSmall,
}

impl PartitionBlocker {
    pub fn label(self, de: bool) -> &'static str {
        match (self, de) {
            (Self::ReadOnly, true) => "schreibgeschützt",
            (Self::ReadOnly, false) => "read-only",
            (Self::Mounted, true) => "eingehängt",
            (Self::Mounted, false) => "mounted",
            (Self::Mapper, true) => "geöffnetes Gerät",
            (Self::Mapper, false) => "mapped device",
            (Self::Windows, true) => "Windows (NTFS) – geschützt",
            (Self::Windows, false) => "Windows (NTFS) – protected",
            (Self::BitLocker, true) => "BitLocker – geschützt",
            (Self::BitLocker, false) => "BitLocker – protected",
            (Self::Encrypted, true) => "verschlüsselt (LUKS) – geschützt",
            (Self::Encrypted, false) => "encrypted (LUKS) – protected",
            (Self::SystemPartition, true) => "System-/Wiederherstellungspartition",
            (Self::SystemPartition, false) => "system/recovery partition",
            (Self::FatData, true) => "FAT/exFAT – geschützt",
            (Self::FatData, false) => "FAT/exFAT – protected",
            (Self::RaidOrLvm, true) => "RAID/LVM/ZFS-Mitglied",
            (Self::RaidOrLvm, false) => "RAID/LVM/ZFS member",
            (Self::NotEsp, true) => "keine EFI-Partition",
            (Self::NotEsp, false) => "not an EFI partition",
            (Self::TooSmall, true) => "zu klein",
            (Self::TooSmall, false) => "too small",
        }
    }
}

fn fstype_lower(p: &PartitionInfo) -> String {
    p.fstype
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// A partition may only be formatted as the new root if it carries nothing that
/// looks like Windows, encrypted or otherwise in-use data.
pub fn root_partition_blocker(p: &PartitionInfo) -> Option<PartitionBlocker> {
    if p.read_only {
        return Some(PartitionBlocker::ReadOnly);
    }
    if p.is_mapper {
        return Some(PartitionBlocker::Mapper);
    }
    if !p.mountpoints.is_empty() {
        return Some(PartitionBlocker::Mounted);
    }
    let pt = p.parttype.as_deref().unwrap_or("");
    if pt == GPT_ESP
        || pt == GPT_MS_RESERVED
        || pt == GPT_WIN_RECOVERY
        || pt == "0xef"
        || pt == "0x27"
    {
        return Some(PartitionBlocker::SystemPartition);
    }
    match fstype_lower(p).as_str() {
        "ntfs" | "ntfs3" => return Some(PartitionBlocker::Windows),
        "bitlocker" => return Some(PartitionBlocker::BitLocker),
        "crypto_luks" => return Some(PartitionBlocker::Encrypted),
        "vfat" | "fat" | "fat16" | "fat32" | "msdos" | "exfat" => {
            return Some(PartitionBlocker::FatData)
        }
        "lvm2_member" | "linux_raid_member" | "zfs_member" | "bcache" => {
            return Some(PartitionBlocker::RaidOrLvm)
        }
        "swap" | "iso9660" | "udf" => return Some(PartitionBlocker::SystemPartition),
        _ => {}
    }
    if p.size_bytes < MIN_DUALBOOT_ROOT_BYTES {
        return Some(PartitionBlocker::TooSmall);
    }
    None
}

/// The ESP is kept (not formatted) but must really be an ESP and large enough
/// for systemd-boot's kernels.
pub fn esp_partition_blocker(p: &PartitionInfo) -> Option<PartitionBlocker> {
    if p.read_only {
        return Some(PartitionBlocker::ReadOnly);
    }
    if p.is_mapper {
        return Some(PartitionBlocker::Mapper);
    }
    if !p.mountpoints.is_empty() {
        return Some(PartitionBlocker::Mounted);
    }
    if !matches!(
        fstype_lower(p).as_str(),
        "vfat" | "fat" | "fat16" | "fat32" | "msdos"
    ) {
        return Some(PartitionBlocker::NotEsp);
    }
    match p.parttype.as_deref() {
        Some(pt) if pt != GPT_ESP && pt != "0xef" => return Some(PartitionBlocker::NotEsp),
        _ => {}
    }
    if p.size_bytes < MIN_DUALBOOT_ESP_BYTES {
        return Some(PartitionBlocker::TooSmall);
    }
    None
}

/// One graphics adapter as the PCI bus lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuDevice {
    /// [`GpuVendor::Auto`] stands for everything without a preset of its own
    /// (virtio, QXL, VMware, Matrox, ...).
    pub vendor: GpuVendor,
    /// PCI device ID, when the source told.
    pub device_id: Option<u32>,
    /// `(domain, bus, device, function)`, when the source told.
    pub pci_address: Option<(u32, u32, u32, u32)>,
    pub description: String,
}

impl GpuDevice {
    /// The address the way `hardware.nvidia.prime.*BusId` wants it: decimal,
    /// `PCI:<bus>[@<domain>]:<device>:<function>` (lspci and sysfs print hex).
    pub fn prime_bus_id(&self) -> Option<String> {
        let (domain, bus, dev, func) = self.pci_address?;
        Some(if domain == 0 {
            format!("PCI:{bus}:{dev}:{func}")
        } else {
            format!("PCI:{bus}@{domain}:{dev}:{func}")
        })
    }
}

/// PRIME render offload of a hybrid machine: the integrated GPU drives the
/// screens, the NVIDIA GPU renders on request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrimeOffload {
    /// [`GpuVendor::Intel`] or [`GpuVendor::Amd`].
    pub integrated: GpuVendor,
    pub integrated_bus_id: String,
    pub nvidia_bus_id: String,
}

/// Which GPU vendors a machine has; a hybrid laptop has two.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuVendors {
    pub amd: bool,
    pub intel: bool,
    pub nvidia: bool,
}

impl From<GpuVendor> for GpuVendors {
    fn from(v: GpuVendor) -> Self {
        Self {
            amd: v == GpuVendor::Amd,
            intel: v == GpuVendor::Intel,
            nvidia: v == GpuVendor::Nvidia,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuDetection {
    /// The driver preset for the installed system.
    pub vendor: GpuVendor,
    /// Set on NVIDIA machines that also have an Intel or AMD GPU.
    pub prime: Option<PrimeOffload>,
    pub nvidia_driver: NvidiaDriver,
    pub nvidia_too_old: bool,
    /// Without NVIDIA GPUs that are too old for the driver.
    pub vendors: GpuVendors,
    pub description: String,
}

fn gpu_vendor_from_pci_id(vendor_id: u32) -> GpuVendor {
    match vendor_id {
        0x10de => GpuVendor::Nvidia,
        0x1002 | 0x1022 => GpuVendor::Amd,
        0x8086 => GpuVendor::Intel,
        _ => GpuVendor::Auto,
    }
}

/// `0000:01:00.0` or `01:00.0` (hex, as lspci and sysfs print it).
fn parse_pci_address(s: &str) -> Option<(u32, u32, u32, u32)> {
    let (rest, func) = s.trim().rsplit_once('.')?;
    let mut parts: Vec<&str> = rest.split(':').collect();
    let dev = parts.pop()?;
    let bus = parts.pop()?;
    let domain = parts.pop().unwrap_or("0");
    if !parts.is_empty() {
        return None;
    }
    let hex = |v: &str| u32::from_str_radix(v, 16).ok();
    Some((hex(domain)?, hex(bus)?, hex(dev)?, hex(func)?))
}

/// The `[vvvv:dddd]` at the end of an `lspci -nn` line (the class code earlier
/// in the line is `[cccc]`, without a colon).
fn lspci_pci_ids(line: &str) -> Option<(u32, u32)> {
    line.match_indices('[').rev().find_map(|(i, _)| {
        let inner = line[i + 1..].split(']').next()?;
        let (vendor, device) = inner.split_once(':')?;
        if vendor.len() != 4 || device.len() != 4 {
            return None;
        }
        Some((
            u32::from_str_radix(vendor, 16).ok()?,
            u32::from_str_radix(device, 16).ok()?,
        ))
    })
}

/// Every display adapter in the output of `lspci -nn` (PCI classes 0300 VGA,
/// 0302 3D, 0380 display), in bus order.
pub fn parse_lspci_gpus(output: &str) -> Vec<GpuDevice> {
    let mut gpus = Vec::new();
    for line in output.lines() {
        let lower = line.to_ascii_lowercase();
        let is_gpu = lower.contains("vga compatible controller")
            || lower.contains("3d controller")
            || lower.contains("display controller");
        if !is_gpu {
            continue;
        }
        let description = line
            .split_once(": ")
            .map(|(_, rest)| rest.trim().to_string())
            .unwrap_or_else(|| line.trim().to_string());
        // The numeric vendor ID decides; names are only the fallback for output
        // without IDs (plain `lspci`).
        let ids = lspci_pci_ids(line);
        let vendor = match ids.map(|(vendor, _)| gpu_vendor_from_pci_id(vendor)) {
            Some(v) => v,
            None if lower.contains("nvidia") => GpuVendor::Nvidia,
            None if lower.contains("amd/ati")
                || lower.contains("advanced micro devices")
                || lower.contains("radeon") =>
            {
                GpuVendor::Amd
            }
            None if lower.contains("intel") => GpuVendor::Intel,
            None => GpuVendor::Auto,
        };
        let pci_address = line.split_whitespace().next().and_then(parse_pci_address);
        gpus.push(GpuDevice {
            vendor,
            device_id: ids.map(|(_, device)| device),
            pci_address,
            description,
        });
    }
    gpus
}

/// The same from sysfs (`/sys/bus/pci/devices`), for a system without `lspci`.
pub fn read_sysfs_gpus(pci_devices_dir: &Path) -> Vec<GpuDevice> {
    let read_hex = |path: PathBuf| {
        let raw = fs::read_to_string(path).ok()?;
        u32::from_str_radix(raw.trim().trim_start_matches("0x"), 16).ok()
    };
    let mut gpus = Vec::new();
    let Ok(entries) = fs::read_dir(pci_devices_dir) else {
        return gpus;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        // Base class 0x03 = display controller.
        if read_hex(dir.join("class")).map(|c| c >> 16) != Some(0x03) {
            continue;
        }
        let Some(vendor_id) = read_hex(dir.join("vendor")) else {
            continue;
        };
        let device_id = read_hex(dir.join("device"));
        let vendor = gpu_vendor_from_pci_id(vendor_id);
        let name = entry.file_name().to_string_lossy().into_owned();
        gpus.push(GpuDevice {
            vendor,
            device_id,
            pci_address: parse_pci_address(&name),
            description: format!(
                "{} [{vendor_id:04x}:{:04x}]",
                match vendor {
                    GpuVendor::Nvidia => "NVIDIA",
                    GpuVendor::Amd => "AMD",
                    GpuVendor::Intel => "Intel",
                    GpuVendor::Auto => "GPU",
                },
                device_id.unwrap_or(0)
            ),
        });
    }
    gpus.sort_by_key(|g| g.pci_address);
    gpus
}

/// Picks the driver preset for a set of GPUs. NVIDIA wins whenever it is there:
/// without its driver the card does next to nothing, while the Intel or AMD GPU
/// next to it works out of the box. On such a hybrid machine the integrated GPU
/// keeps driving the screens and NVIDIA is set up for PRIME render offload.
pub fn choose_gpu_setup(gpus: &[GpuDevice]) -> GpuDetection {
    if gpus.is_empty() {
        return GpuDetection {
            vendor: GpuVendor::Auto,
            prime: None,
            nvidia_driver: NvidiaDriver::Current,
            nvidia_too_old: false,
            vendors: GpuVendors::default(),
            description: "Generic / Virtual GPU".into(),
        };
    }
    // An NVIDIA GPU no driver supports any more counts as none: the machine runs on its
    // other GPU, or on the free driver.
    let driver_of = |g: &GpuDevice| match g.vendor {
        GpuVendor::Nvidia => NvidiaDriver::for_device(g.device_id),
        _ => None,
    };
    let first = |v: GpuVendor| {
        gpus.iter()
            .find(|g| g.vendor == v && (v != GpuVendor::Nvidia || driver_of(g).is_some()))
    };
    // Two generations in one machine: only the older driver knows both.
    let nvidia_drivers: Vec<NvidiaDriver> = gpus.iter().filter_map(driver_of).collect();
    let nvidia_driver = if nvidia_drivers.contains(&NvidiaDriver::Legacy580) {
        NvidiaDriver::Legacy580
    } else {
        nvidia_drivers
            .first()
            .copied()
            .unwrap_or(NvidiaDriver::Current)
    };
    let nvidia_too_old =
        nvidia_drivers.is_empty() && gpus.iter().any(|g| g.vendor == GpuVendor::Nvidia);
    let vendors = GpuVendors {
        amd: first(GpuVendor::Amd).is_some(),
        intel: first(GpuVendor::Intel).is_some(),
        nvidia: first(GpuVendor::Nvidia).is_some(),
    };
    let vendor = if vendors.nvidia {
        GpuVendor::Nvidia
    } else if vendors.amd {
        GpuVendor::Amd
    } else if vendors.intel {
        GpuVendor::Intel
    } else {
        GpuVendor::Auto
    };
    // Intel next to NVIDIA is always the processor's GPU; AMD next to NVIDIA is,
    // in practice, a Ryzen's.
    let prime = first(GpuVendor::Nvidia).and_then(|nvidia| {
        let integrated = first(GpuVendor::Intel).or_else(|| first(GpuVendor::Amd))?;
        Some(PrimeOffload {
            integrated: integrated.vendor,
            integrated_bus_id: integrated.prime_bus_id()?,
            nvidia_bus_id: nvidia.prime_bus_id()?,
        })
    });
    let description = gpus
        .iter()
        .map(|g| g.description.as_str())
        .collect::<Vec<_>>()
        .join(" + ");
    GpuDetection {
        vendor,
        prime,
        nvidia_driver,
        nvidia_too_old,
        vendors,
        description,
    }
}

fn detect_gpu() -> GpuDetection {
    let from_lspci = match Command::new("lspci").args(["-D", "-nn"]).output() {
        Ok(out) if out.status.success() => parse_lspci_gpus(&String::from_utf8_lossy(&out.stdout)),
        _ => Vec::new(),
    };
    let gpus = if from_lspci.is_empty() {
        read_sysfs_gpus(Path::new("/sys/bus/pci/devices"))
    } else {
        from_lspci
    };
    choose_gpu_setup(&gpus)
}

fn detect_power_and_laptop() -> (bool, bool, Option<u8>) {
    let mut has_battery = false;
    let mut on_ac = true;
    let mut battery_pct = None;

    if let Ok(entries) = fs::read_dir("/sys/class/power_supply") {
        let mut saw_mains = false;
        let mut mains_online = false;
        let mut bat_pct_sum: u32 = 0;
        let mut bat_pct_count: u32 = 0;

        for entry in entries.flatten() {
            let p = entry.path();
            let kind = fs::read_to_string(p.join("type"))
                .unwrap_or_default()
                .trim()
                .to_string();
            if kind == "Battery" {
                let scope = fs::read_to_string(p.join("scope")).unwrap_or_default();
                if scope.trim().eq_ignore_ascii_case("Device") {
                    continue;
                }
                if let Ok(present) = fs::read_to_string(p.join("present")) {
                    if present.trim() == "0" {
                        continue;
                    }
                }
                has_battery = true;
                if let Ok(cap) = fs::read_to_string(p.join("capacity")) {
                    if let Ok(pct) = cap.trim().parse::<u8>() {
                        bat_pct_sum += pct.min(100) as u32;
                        bat_pct_count += 1;
                    }
                }
            } else if kind == "Mains" || kind == "USB" {
                saw_mains = true;
                if let Ok(online) = fs::read_to_string(p.join("online")) {
                    if online.trim() == "1" {
                        mains_online = true;
                    }
                }
            }
        }
        if let Some(avg) = bat_pct_sum.checked_div(bat_pct_count) {
            battery_pct = Some(avg.min(100) as u8);
        }
        if has_battery && saw_mains {
            on_ac = mains_online;
        }
    }

    // Chassis type fallback (DMI 8/9/10/14/31 = portable/laptop/notebook/convertible)
    let dmi_laptop = fs::read_to_string("/sys/class/dmi/id/chassis_type")
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
        .map(|t| matches!(t, 8 | 9 | 10 | 14 | 31))
        .unwrap_or(false);

    (has_battery || dmi_laptop, on_ac, battery_pct)
}

fn iface_is_up(iface: &str) -> bool {
    if iface == "lo" || iface.contains('/') || iface.is_empty() {
        return false;
    }
    let state_path = format!("/sys/class/net/{iface}/operstate");
    let state = fs::read_to_string(state_path).unwrap_or_default();
    matches!(state.trim(), "up" | "unknown")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkState {
    /// No answer yet.
    Checking,
    /// Not connected to any network.
    Offline,
    /// Connected, but the package server does not answer.
    NoInternet,
    Online,
}

const CACHE_INFO_URL: &str = "https://cache.nixos.org/nix-cache-info";

/// Whether an online installation can work. A default route alone says little: behind a
/// captive portal or a router without a line, the installer called itself online and then
/// failed to download, after the disk had been erased.
pub fn detect_network(timeout: Duration) -> NetworkState {
    if !has_default_route() {
        return NetworkState::Offline;
    }
    // The image includes curl. If it cannot run, a TCP connection alone
    // must not be enough to authorize an online installation.
    if fetches_cache_info(CACHE_INFO_URL, timeout) {
        NetworkState::Online
    } else {
        NetworkState::NoInternet
    }
}

/// A successful curl exit also covers redirects and HTML login pages. Require
/// the cache's HTTP status and metadata, and bound the downloaded response.
fn fetches_cache_info(url: &str, timeout: Duration) -> bool {
    Command::new("curl")
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--max-filesize",
            "16384",
            "--write-out",
            "\n%{http_code}",
            "--max-time",
        ])
        .arg(timeout.as_secs().max(1).to_string())
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|out| out.status.success() && valid_cache_info(&out.stdout))
}

fn valid_cache_info(reply: &[u8]) -> bool {
    std::str::from_utf8(reply)
        .ok()
        .and_then(|text| text.strip_suffix("\n200"))
        .is_some_and(|body| {
            body.lines()
                .any(|line| line.trim() == "StoreDir: /nix/store")
        })
}

const NETWORK_POLL: Duration = Duration::from_secs(4);
const CACHE_RECHECK: Duration = Duration::from_secs(60);

/// Follows the connection for as long as `tx` is listened to: a cable that is plugged in or
/// a Wi-Fi network joined outside the installer counts without a click. Check local
/// routes often and refresh the online status even if only the router lost its uplink.
pub fn spawn_network_monitor(tx: mpsc::Sender<NetworkState>) -> mpsc::Sender<()> {
    let (wake_tx, wake_rx) = mpsc::channel();
    std::thread::spawn(move || loop {
        let state = detect_network(Duration::from_secs(5));
        if tx.send(state).is_err() {
            return;
        }
        let checked_at = std::time::Instant::now();
        loop {
            match wake_rx.recv_timeout(NETWORK_POLL) {
                Ok(()) => {
                    // Coalesce requests queued while the previous probe was running.
                    wake_rx.try_iter().for_each(drop);
                    break;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if state != NetworkState::Online
                        || checked_at.elapsed() >= CACHE_RECHECK
                        || !has_default_route()
                    {
                        break;
                    }
                }
            }
        }
    });
    wake_tx
}

fn has_default_route() -> bool {
    if let Ok(routes) = fs::read_to_string("/proc/net/route") {
        for line in routes.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 4 && cols[1] == "00000000" && iface_is_up(cols[0]) {
                return true;
            }
        }
    }
    // IPv6-only networks have default routes in /proc/net/ipv6_route:
    // col 0 = dest (32 zeros), col 1 = prefix len ("00"), col 9 = iface.
    if let Ok(routes6) = fs::read_to_string("/proc/net/ipv6_route") {
        for line in routes6.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 10
                && cols[0] == "00000000000000000000000000000000"
                && cols[1] == "00"
                && iface_is_up(cols[9])
            {
                return true;
            }
        }
    }
    false
}

fn detect_memory_gib() -> f32 {
    let Ok(raw) = fs::read_to_string("/proc/meminfo") else {
        return 0.0;
    };
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            if let Some(kb_str) = rest.split_whitespace().next() {
                if let Ok(kb) = kb_str.parse::<u64>() {
                    return kb as f32 / (1024.0 * 1024.0);
                }
            }
        }
    }
    0.0
}

fn detect_cpu_model() -> String {
    let Ok(raw) = fs::read_to_string("/proc/cpuinfo") else {
        return "Unknown CPU".into();
    };
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("model name") {
            if let Some((_, val)) = rest.split_once(':') {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    }
    "Unknown CPU".into()
}

pub fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else {
        format!("{:.0} MiB", b / MIB)
    }
}

fn read_dmi_field(field: &str) -> String {
    fs::read_to_string(format!("/sys/class/dmi/id/{field}"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Match DMI vendor/family/product strings against verified `nixos-hardware.nixosModules.*` names.
/// A nixos-hardware module for this machine. Only `exact` matches are enabled by
/// default; guesses (unknown generation, family-wide modules) are offered but off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HwProfileMatch {
    pub attr: &'static str,
    pub exact: bool,
}

pub fn match_nixos_hardware_profile(
    vendor: &str,
    family: &str,
    product: &str,
    gpus: impl Into<GpuVendors>,
) -> Option<HwProfileMatch> {
    // "AMD" picks the AMD variant of a model line, "NVIDIA" the variant with a
    // dedicated GPU; a hybrid machine is both.
    let gpus = gpus.into();
    let exact = |attr: &'static str| Some(HwProfileMatch { attr, exact: true });
    let guess = |attr: &'static str| Some(HwProfileMatch { attr, exact: false });
    let v = vendor.to_ascii_lowercase();
    let f = family.to_ascii_lowercase();
    let p = product.to_ascii_lowercase();
    let all = format!("{v} {f} {p}");

    if all.contains("framework") {
        let ai300 = all.contains("ai 300") || all.contains("ai300");
        if all.contains("laptop 16") {
            if ai300 {
                return exact(if gpus.nvidia {
                    "framework-16-amd-ai-300-series-nvidia"
                } else {
                    "framework-16-amd-ai-300-series"
                });
            }
            if all.contains("7040") {
                return exact("framework-16-7040-amd");
            }
            // Unknown generation: the general "framework" module only fails with a
            // request to pick a model, so there is nothing to offer.
            return None;
        }
        if all.contains("laptop 12") {
            return exact("framework-12-13th-gen-intel");
        }
        if ai300 {
            return exact("framework-amd-ai-300-series");
        }
        if all.contains("7040") {
            return exact("framework-13-7040-amd");
        }
        for (gen, attr) in [
            ("13th gen", "framework-13th-gen-intel"),
            ("12th gen", "framework-12th-gen-intel"),
            ("11th gen", "framework-11th-gen-intel"),
        ] {
            if all.contains(gen) {
                return exact(attr);
            }
        }
        return None;
    }

    if all.contains("thinkpad") {
        if all.contains("t14s") {
            if all.contains("gen 4") && gpus.amd {
                return exact("lenovo-thinkpad-t14s-amd-gen4");
            }
            if all.contains("gen 1") && gpus.amd {
                return exact("lenovo-thinkpad-t14s-amd-gen1");
            }
            return guess("lenovo-thinkpad-t14s");
        }
        if all.contains("p14s") {
            if gpus.amd {
                if all.contains("gen 6") {
                    return exact("lenovo-thinkpad-p14s-amd-gen6");
                }
                if all.contains("gen 5") {
                    return exact("lenovo-thinkpad-p14s-amd-gen5");
                }
                if all.contains("gen 4") {
                    return exact("lenovo-thinkpad-p14s-amd-gen4");
                }
                if all.contains("gen 3") {
                    return exact("lenovo-thinkpad-p14s-amd-gen3");
                }
                if all.contains("gen 2") {
                    return exact("lenovo-thinkpad-p14s-amd-gen2");
                }
                if all.contains("gen 1") {
                    return exact("lenovo-thinkpad-p14s-amd-gen1");
                }
                return guess("lenovo-thinkpad-p14s-amd-gen1");
            } else {
                if all.contains("gen 5") {
                    return exact("lenovo-thinkpad-p14s-intel-gen5");
                }
                if all.contains("gen 3") {
                    return exact("lenovo-thinkpad-p14s-intel-gen3");
                }
                if all.contains("gen 2") {
                    return exact("lenovo-thinkpad-p14s-intel-gen2");
                }
                return guess("lenovo-thinkpad-p14s-intel-gen2");
            }
        }
        if all.contains("t14") {
            if gpus.amd {
                if all.contains("gen 5") {
                    return exact("lenovo-thinkpad-t14-amd-gen5");
                }
                if all.contains("gen 4") {
                    return exact("lenovo-thinkpad-t14-amd-gen4");
                }
                if all.contains("gen 3") {
                    return exact("lenovo-thinkpad-t14-amd-gen3");
                }
                if all.contains("gen 2") {
                    return exact("lenovo-thinkpad-t14-amd-gen2");
                }
                if all.contains("gen 1") {
                    return exact("lenovo-thinkpad-t14-amd-gen1");
                }
                return guess("lenovo-thinkpad-t14-amd-gen1");
            }
            if all.contains("gen 6") {
                return exact("lenovo-thinkpad-t14-intel-gen6");
            }
            if all.contains("gen 1") {
                return exact(if gpus.nvidia {
                    "lenovo-thinkpad-t14-intel-gen1-nvidia"
                } else {
                    "lenovo-thinkpad-t14-intel-gen1"
                });
            }
            return guess("lenovo-thinkpad-t14");
        }
        if all.contains("x1 yoga") {
            for (gen, attr) in [
                ("gen 8", "lenovo-thinkpad-x1-yoga-8th-gen"),
                ("8th", "lenovo-thinkpad-x1-yoga-8th-gen"),
                ("gen 7", "lenovo-thinkpad-x1-yoga-7th-gen"),
                ("7th", "lenovo-thinkpad-x1-yoga-7th-gen"),
            ] {
                if all.contains(gen) {
                    return exact(attr);
                }
            }
            return guess("lenovo-thinkpad-x1-yoga");
        }
        if all.contains("x1 nano") {
            if all.contains("gen 1") {
                return exact("lenovo-thinkpad-x1-nano-gen1");
            }
            return guess("lenovo-thinkpad-x1-nano");
        }
        if all.contains("x1 extreme") {
            for (gen, attr) in [
                ("gen 4", "lenovo-thinkpad-x1-extreme-gen4"),
                ("gen 3", "lenovo-thinkpad-x1-extreme-gen3"),
                ("gen 2", "lenovo-thinkpad-x1-extreme-gen2"),
            ] {
                if all.contains(gen) {
                    return exact(attr);
                }
            }
            return guess("lenovo-thinkpad-x1-extreme");
        }
        if all.contains("x1 carbon") {
            for (gen, attr) in [
                ("13", "lenovo-thinkpad-x1-13th-gen"),
                ("12", "lenovo-thinkpad-x1-12th-gen"),
                ("11", "lenovo-thinkpad-x1-11th-gen"),
                ("10", "lenovo-thinkpad-x1-10th-gen"),
                ("9", "lenovo-thinkpad-x1-9th-gen"),
                ("7", "lenovo-thinkpad-x1-7th-gen"),
                ("6", "lenovo-thinkpad-x1-6th-gen"),
            ] {
                if all.contains(&format!("gen {gen}")) || all.contains(&format!("{gen}th")) {
                    return exact(attr);
                }
            }
            return guess("lenovo-thinkpad-x1");
        }
        if all.contains("p1 ") || all.ends_with("p1") {
            if all.contains("gen 5") {
                return exact(if gpus.nvidia {
                    "lenovo-thinkpad-p1-gen5-nvidia"
                } else {
                    "lenovo-thinkpad-p1-gen5"
                });
            }
            if all.contains("gen 3") {
                return exact("lenovo-thinkpad-p1-gen3");
            }
            return guess("lenovo-thinkpad-p1");
        }
    }

    if all.contains("xps") {
        for (model, attr) in [
            ("9315", "dell-xps-13-9315"),
            ("9310", "dell-xps-13-9310"),
            ("9300", "dell-xps-13-9300"),
            ("7390", "dell-xps-13-7390"),
            ("9370", "dell-xps-13-9370"),
            ("9360", "dell-xps-13-9360"),
            ("9350", "dell-xps-13-9350"),
        ] {
            if all.contains(model) {
                return exact(attr);
            }
        }
        for (model, base, nv) in [
            ("9530", "dell-xps-15-9530", "dell-xps-15-9530-nvidia"),
            ("9520", "dell-xps-15-9520", "dell-xps-15-9520-nvidia"),
            ("9510", "dell-xps-15-9510", "dell-xps-15-9510-nvidia"),
            ("9500", "dell-xps-15-9500", "dell-xps-15-9500-nvidia"),
            ("7590", "dell-xps-15-7590", "dell-xps-15-7590-nvidia"),
        ] {
            if all.contains(model) {
                return exact(if gpus.nvidia { nv } else { base });
            }
        }
    }

    if all.contains("zephyrus") {
        if all.contains("ga402") {
            return exact("asus-zephyrus-ga402");
        }
        if all.contains("ga401") {
            return exact("asus-zephyrus-ga401");
        }
        if all.contains("ga503") {
            return exact("asus-zephyrus-ga503");
        }
        if all.contains("gu603") {
            return exact("asus-zephyrus-gu603h");
        }
    }

    if all.contains("rog ally") || all.contains("rc71l") {
        return exact("asus-ally-rc71l");
    }

    None
}

fn detect_dmi_and_hw_profile(gpus: GpuVendors) -> (String, Option<HwProfileMatch>) {
    let vendor = read_dmi_field("sys_vendor");
    let family = read_dmi_field("product_family");
    let product = read_dmi_field("product_name");
    let label = [vendor.as_str(), family.as_str(), product.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("to be filled by o.e.m."))
        .collect::<Vec<_>>()
        .join(" ");
    let profile = match_nixos_hardware_profile(&vendor, &family, &product, gpus);
    (label, profile)
}

fn detect_fingerprint_reader() -> bool {
    // Check common USB fingerprint reader vendors (Goodix 27c6, Synaptics 06cb, Elan 04f3, Validity 138a)
    let Ok(rd) = fs::read_dir("/sys/bus/usb/devices") else {
        return false;
    };
    for entry in rd.flatten() {
        let prod = fs::read_to_string(entry.path().join("product"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        if prod.contains("fingerprint") || prod.contains("fprint") || prod.contains("touchstrip") {
            return true;
        }
    }
    false
}

/// Splits one line of `nmcli -t` output: fields are separated by `:`, and `:` / `\`
/// inside values are escaped as `\:` / `\\` (SSIDs may contain both).
fn split_nmcli_terse(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    fields.last_mut().unwrap().push(next);
                }
            }
            ':' => fields.push(String::new()),
            _ => fields.last_mut().unwrap().push(c),
        }
    }
    fields
}

pub fn parse_nmcli_wifi_list(raw: &str) -> Vec<WifiNetwork> {
    let mut nets: Vec<WifiNetwork> = Vec::new();
    for line in raw.lines() {
        let parts = split_nmcli_terse(line);
        if parts.len() < 4 {
            continue;
        }
        let ssid = parts[0].as_str();
        if ssid.trim().is_empty() || ssid == "--" {
            continue;
        }
        let signal = parts[1].trim().parse::<u8>().unwrap_or(0);
        let security = parts[2].trim();
        let active = parts[3].trim() == "yes";
        let secured = !security.is_empty() && security != "--";
        if let Some(existing) = nets.iter_mut().find(|n| n.ssid == ssid) {
            if signal > existing.signal {
                existing.signal = signal;
            }
            existing.active |= active;
        } else {
            nets.push(WifiNetwork {
                ssid: ssid.to_string(),
                signal,
                secured,
                active,
                security: if secured {
                    security.to_string()
                } else {
                    String::new()
                },
            });
        }
    }
    nets.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then_with(|| b.signal.cmp(&a.signal))
    });
    nets
}

/// Blocking (seconds): call from a worker thread.
pub fn scan_wifi_networks() -> Vec<WifiNetwork> {
    let Ok(out) = Command::new("nmcli")
        // ACTIVE is translated, but the terse parser expects "yes".
        .env("LC_ALL", "C.UTF-8")
        .args([
            "-t",
            "-f",
            "SSID,SIGNAL,SECURITY,ACTIVE",
            "dev",
            "wifi",
            "list",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_nmcli_wifi_list(&String::from_utf8_lossy(&out.stdout))
}

/// NetworkManager key management for a PSK network from nmcli's SECURITY field.
/// Mixed WPA2/WPA3 networks use `wpa-psk`, WPA3-only ones `sae`.
pub fn wifi_key_mgmt(security: &str) -> Result<&'static str, String> {
    let s = security.to_ascii_uppercase();
    if s.contains("802.1X") {
        return Err("WPA-Enterprise (802.1X) networks are not supported in the installer".into());
    }
    if s.contains("WPA1") || s.contains("WPA2") {
        Ok("wpa-psk")
    } else if s.contains("WPA3") {
        Ok("sae")
    } else if s.contains("WEP") {
        Err("WEP networks are not supported".into())
    } else {
        Ok("wpa-psk")
    }
}

fn nmcli(args: &[&str]) -> Result<(), String> {
    let out = Command::new("nmcli")
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("nmcli invocation failed: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("nmcli exited with {}", out.status)
        } else {
            err
        })
    }
}

/// Blocking (up to ~90 s): call from a worker thread.
///
/// The passphrase never appears on a command line (`/proc/*/cmdline` is world
/// readable): the profile is added without secrets and activated with a 0600
/// `passwd-file` that is wiped right after.
pub fn connect_wifi_network(
    ssid: &str,
    security: &str,
    password: Option<&str>,
) -> Result<String, String> {
    let Some(pw) = password.filter(|p| !p.is_empty()) else {
        nmcli(&["dev", "wifi", "connect", ssid])?;
        return Ok(format!("Connected to {ssid}"));
    };
    if pw.contains('\n') || pw.contains('\r') {
        return Err("The Wi-Fi password must not contain line breaks".into());
    }
    let key_mgmt = wifi_key_mgmt(security)?;
    join_secured_wifi(ssid, key_mgmt, pw, nmcli)?;
    Ok(format!("Connected to {ssid}"))
}

fn join_secured_wifi(
    ssid: &str,
    key_mgmt: &str,
    pw: &str,
    mut run: impl FnMut(&[&str]) -> Result<(), String>,
) -> Result<(), String> {
    let staging = crate::runner::PrivateStagingDir::create()?;
    let secret_path = staging.path().join("wifi.passwd");
    let _secret = crate::runner::SecretKeyFile::write_secure(
        &secret_path,
        &format!("802-11-wireless-security.psk:{pw}\n"),
    )?;
    // Create a session-only profile. Names are not unique, so address only
    // this attempt by UUID, even if an earlier profile has the same name.
    let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")
        .map_err(|e| format!("Failed to allocate Wi-Fi connection ID: {e}"))?;
    let uuid = uuid.trim();
    run(&[
        "connection",
        "add",
        "save",
        "no",
        "type",
        "wifi",
        "con-name",
        &format!("VEXEL – {ssid}"),
        "connection.uuid",
        uuid,
        "ifname",
        "*",
        "ssid",
        ssid,
        "wifi-sec.key-mgmt",
        key_mgmt,
    ])?;

    let path_str = secret_path.display().to_string();
    let result = run(&[
        "--wait",
        "60",
        "connection",
        "up",
        "uuid",
        uuid,
        "passwd-file",
        &path_str,
    ]);
    if result.is_err() {
        let _ = run(&["connection", "delete", "uuid", uuid]);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_or_unresolvable_target_is_not_reached_in_time() {
        let start = std::time::Instant::now();
        assert!(!fetches_cache_info(
            "https://127.0.0.1:1",
            Duration::from_secs(2)
        ));
        assert!(!fetches_cache_info(
            "https://no-such-host.invalid",
            Duration::from_secs(1)
        ));
        assert!(start.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn only_a_successful_nix_cache_reply_proves_connectivity() {
        assert!(valid_cache_info(
            b"StoreDir: /nix/store\nWantMassQuery: 1\nPriority: 40\n\n200"
        ));
        assert!(!valid_cache_info(b"StoreDir: /nix/store\n\n302"));
        assert!(!valid_cache_info(b"<html>Sign in</html>\n200"));
        assert!(!valid_cache_info(b"StoreDir: /some/other/store\n\n200"));
        assert!(!valid_cache_info(b"\n200"));
    }

    #[test]
    fn a_portal_that_accepts_every_connection_is_not_the_internet() {
        use std::io::Write as _;
        let portal = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = portal.local_addr().unwrap();
        std::thread::spawn(move || {
            for mut client in portal.incoming().take(2).flatten() {
                let _ = client.write_all(b"HTTP/1.1 302 Found\r\nLocation: /login\r\n\r\n");
            }
        });
        for protocol in ["http", "https"] {
            assert!(!fetches_cache_info(
                &format!("{protocol}://{addr}/nix-cache-info"),
                Duration::from_secs(2),
            ));
        }
    }

    #[test]
    fn matches_nixos_hardware_profiles_from_dmi() {
        assert_eq!(
            match_nixos_hardware_profile(
                "LENOVO",
                "ThinkPad T14 Gen 4",
                "21K3001AGE",
                GpuVendor::Amd
            ),
            Some(HwProfileMatch {
                attr: "lenovo-thinkpad-t14-amd-gen4",
                exact: true
            })
        );
        assert_eq!(
            match_nixos_hardware_profile(
                "Framework",
                "Laptop 13",
                "AMD Ryzen 7040Series",
                GpuVendor::Amd
            ),
            Some(HwProfileMatch {
                attr: "framework-13-7040-amd",
                exact: true
            })
        );
        assert_eq!(
            match_nixos_hardware_profile("Dell Inc.", "XPS", "XPS 15 9520", GpuVendor::Nvidia),
            Some(HwProfileMatch {
                attr: "dell-xps-15-9520-nvidia",
                exact: true
            })
        );
        assert_eq!(
            match_nixos_hardware_profile("QEMU", "Standard PC", "Q35", GpuVendor::Auto),
            None
        );
        let m = |v: &str, f: &str, p: &str, g| match_nixos_hardware_profile(v, f, p, g);
        // Framework 13 with Ryzen AI 300 is not the 7040 module
        assert_eq!(
            m(
                "Framework",
                "Laptop 13",
                "Laptop 13 (AMD Ryzen AI 300 Series)",
                GpuVendor::Amd
            ),
            Some(HwProfileMatch {
                attr: "framework-amd-ai-300-series",
                exact: true
            })
        );
        // X1 Yoga / Nano are not the X1 Carbon module
        assert_eq!(
            m("LENOVO", "ThinkPad X1 Yoga Gen 8", "21HQ", GpuVendor::Intel),
            Some(HwProfileMatch {
                attr: "lenovo-thinkpad-x1-yoga-8th-gen",
                exact: true
            })
        );
        assert_eq!(
            m("LENOVO", "ThinkPad X1 Nano Gen 2", "21E8", GpuVendor::Intel),
            Some(HwProfileMatch {
                attr: "lenovo-thinkpad-x1-nano",
                exact: false
            })
        );
        assert_eq!(
            m(
                "LENOVO",
                "ThinkPad X1 Carbon Gen 11",
                "21HM",
                GpuVendor::Intel
            ),
            Some(HwProfileMatch {
                attr: "lenovo-thinkpad-x1-11th-gen",
                exact: true
            })
        );
        // Unknown generation is only a guess
        assert_eq!(
            m("LENOVO", "ThinkPad T14 Gen 7", "21XX", GpuVendor::Intel).map(|x| x.exact),
            Some(false)
        );
    }

    #[test]
    fn failed_wifi_activation_only_removes_its_own_temporary_profile() {
        let mut previous_uuid = String::new();
        for fail in [false, true] {
            let mut calls = Vec::new();
            let result = join_secured_wifi("Cafe", "wpa-psk", "wifi-test-secret", |args| {
                assert!(!args.iter().any(|arg| arg.contains("wifi-test-secret")));
                calls.push(args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
                if args.contains(&"up") {
                    let path = args.last().unwrap();
                    assert_eq!(
                        fs::read_to_string(path).unwrap(),
                        "802-11-wireless-security.psk:wifi-test-secret\n"
                    );
                    if fail {
                        return Err("connection failed".into());
                    }
                }
                Ok(())
            });
            assert_eq!(result.is_err(), fail);
            assert_eq!(calls.len(), if fail { 3 } else { 2 });
            assert_eq!(&calls[0][..4], &["connection", "add", "save", "no"]);
            let i = calls[0]
                .iter()
                .position(|arg| arg == "connection.uuid")
                .unwrap();
            let uuid = &calls[0][i + 1];
            assert_ne!(uuid, &previous_uuid);
            assert_eq!(&calls[1][2..6], &["connection", "up", "uuid", uuid]);
            assert!(!Path::new(calls[1].last().unwrap()).exists());
            if fail {
                assert_eq!(calls[2], &["connection", "delete", "uuid", uuid]);
            }
            previous_uuid.clone_from(uuid);
        }
    }

    #[test]
    fn parses_nmcli_wifi_list_deduplicated_and_sorted() {
        let raw = "CafeWifi:62:WPA2:no\nHomeNet:88:WPA2:yes\nCafeWifi:75:WPA2:no\n:90::no\nLab\\:5G:40:WPA3:no\n";
        let nets = parse_nmcli_wifi_list(raw);
        assert_eq!(nets.len(), 3);
        assert_eq!(nets[2].ssid, "Lab:5G");
        assert_eq!(nets[2].security, "WPA3");
        assert_eq!(wifi_key_mgmt("WPA3"), Ok("sae"));
        assert_eq!(wifi_key_mgmt("WPA2 WPA3"), Ok("wpa-psk"));
        assert!(wifi_key_mgmt("WPA2 802.1X").is_err());
        assert_eq!(nets[0].ssid, "HomeNet");
        assert!(nets[0].active);
        assert_eq!(nets[1].ssid, "CafeWifi");
        assert_eq!(nets[1].signal, 75);
    }

    #[test]
    fn read_only_disks_and_partitions_are_not_install_targets() {
        let disks = parse_lsblk_json(
            r#"{
          "blockdevices": [
            {"name":"sda", "type":"disk", "size":64000000000, "ro":true},
            {"name":"sdb", "type":"disk", "size":64000000000, "ro":false, "children":[
              {"name":"sdb1", "type":"part", "size":1073741824, "ro":1, "fstype":"vfat"},
              {"name":"sdb2", "type":"part", "size":32000000000, "ro":true, "fstype":"ext4"}
            ]}
          ]
        }"#,
        )
        .unwrap();
        assert_eq!(disks.len(), 1);
        assert!(verify_target_disk(&disks, "/dev/sda", None).is_err());
        let parts = &disks[0].partitions;
        assert_eq!(
            esp_partition_blocker(&parts[0]),
            Some(PartitionBlocker::ReadOnly)
        );
        assert_eq!(
            root_partition_blocker(&parts[1]),
            Some(PartitionBlocker::ReadOnly)
        );
    }

    #[test]
    fn lsblk_parser_filters_loop_and_marks_boot_usb_protected() {
        let sample = r#"{
          "blockdevices": [
            {
              "name": "loop0", "path": "/dev/loop0", "size": 104857600,
              "model": null, "tran": null, "rm": false, "type": "loop",
              "mountpoints": ["/nix/.ro-store"]
            },
            {
              "name": "sda", "path": "/dev/sda", "size": 16000000000,
              "model": "SanDisk Ultra", "tran": "usb", "rm": true, "type": "disk",
              "mountpoints": [null],
              "children": [
                {
                  "name": "sda1", "path": "/dev/sda1", "size": 4000000000,
                  "type": "part", "fstype": "iso9660", "label": "VEXEL_OS",
                  "mountpoints": ["/iso"]
                }
              ]
            },
            {
              "name": "nvme0n1", "path": "/dev/nvme0n1", "size": 512110190592,
              "model": "Samsung 980 PRO", "tran": "nvme", "rm": false, "type": "disk", "disk-seq": 17,
              "mountpoints": [null],
              "children": [
                {
                  "name": "nvme0n1p1", "path": "/dev/nvme0n1p1", "size": 1073741824,
                  "type": "part", "fstype": "vfat", "label": "ESP", "start": 2048,
                  "partuuid": "partition-id", "uuid": "filesystem-id",
                  "mountpoints": [null]
                }
              ]
            }
          ]
        }"#;

        let disks = parse_lsblk_json(sample).unwrap();
        assert_eq!(disks.len(), 2);
        // Installable NVMe sorted first
        assert_eq!(disks[0].path, "/dev/nvme0n1");
        assert!(!disks[0].is_boot_medium);
        assert_eq!(disks[0].transport_badge(), "NVME");
        assert_eq!(disks[0].partitions.len(), 1);
        let esp = &disks[0].partitions[0];
        assert_eq!(disks[0].disk_seq, 17);
        assert_eq!(esp.start_sector, 2048);
        assert_eq!(esp.part_uuid.as_deref(), Some("partition-id"));
        assert_eq!(esp.fs_uuid.as_deref(), Some("filesystem-id"));
        // Boot USB protected & sorted last
        assert_eq!(disks[1].path, "/dev/sda");
        assert!(disks[1].is_boot_medium);
        assert!(disks[1].removable);
    }

    #[test]
    fn target_disk_is_verified_by_identity_not_by_device_name() {
        let sample = |sdb_serial: &str, sdb_size: u64| {
            format!(
                r#"{{"blockdevices": [
                  {{"name": "sda", "path": "/dev/sda", "size": 16000000000, "model": "Live USB",
                    "serial": "LIVE1", "tran": "usb", "rm": true, "type": "disk",
                    "children": [{{"name": "sda1", "path": "/dev/sda1", "size": 4000000000,
                      "type": "part", "fstype": "iso9660", "mountpoints": ["/iso"]}}]}},
                  {{"name": "sdb", "path": "/dev/sdb", "size": {sdb_size}, "model": "Samsung SSD 870",
                    "serial": "{sdb_serial}", "tran": "sata", "rm": false, "type": "disk"}}
                ]}}"#
            )
        };
        let disks = parse_lsblk_json(&sample("S5Y1", 500107862016)).unwrap();
        let picked = disks.iter().find(|d| d.path == "/dev/sdb").unwrap();
        assert_eq!(picked.serial, "S5Y1");
        let want = picked.identity();

        assert!(verify_target_disk(&disks, "/dev/sdb", Some(&want)).is_ok());
        // Without a recorded identity (CLI) the presence and boot-medium checks still apply.
        assert!(verify_target_disk(&disks, "/dev/sdb", None).is_ok());
        assert!(verify_target_disk(&disks, "/dev/sda", None)
            .unwrap_err()
            .contains("boot medium"));
        assert!(verify_target_disk(&disks, "/dev/sdc", Some(&want))
            .unwrap_err()
            .contains("no longer present"));

        // Another disk took over the name: same model, different serial / other size.
        let swapped = parse_lsblk_json(&sample("OTHER", 500107862016)).unwrap();
        assert!(verify_target_disk(&swapped, "/dev/sdb", Some(&want))
            .unwrap_err()
            .contains("different disk"));
        let resized = parse_lsblk_json(&sample("S5Y1", 250059350016)).unwrap();
        assert!(verify_target_disk(&resized, "/dev/sdb", Some(&want)).is_err());
    }

    const LSPCI_AMD_IGPU: &str = "0000:06:00.0 VGA compatible controller [0300]: Advanced Micro Devices, Inc. [AMD/ATI] Rembrandt [Radeon 680M] [1002:1681] (rev c8)";
    const LSPCI_AMD_DGPU: &str = "0000:03:00.0 VGA compatible controller [0300]: Advanced Micro Devices, Inc. [AMD/ATI] Navi 21 [Radeon RX 6800] [1002:73bf]";
    const LSPCI_INTEL: &str = "0000:00:02.0 VGA compatible controller [0300]: Intel Corporation WhiskeyLake-U GT2 [UHD Graphics 620] [8086:3ea0]";
    const LSPCI_NVIDIA: &str = "0000:01:00.0 3D controller [0302]: NVIDIA Corporation GA106 [GeForce RTX 3060] [10de:2503] (rev a1)";
    const LSPCI_VIRTIO: &str =
        "0000:00:01.0 VGA compatible controller [0300]: Red Hat, Inc. Virtio 1.0 GPU [1af4:1050]";
    /// Not a GPU, but full of the words and IDs the parser looks for.
    const LSPCI_NOISE: &str = "\
0000:00:00.0 Host bridge [0600]: Advanced Micro Devices, Inc. [AMD] Family 19h Root Complex [1022:14b5]
0000:01:00.1 Audio device [0403]: NVIDIA Corporation Device [10de:228e] (rev a1)
0000:00:1f.3 Audio device [0403]: Intel Corporation Cannon Point-LP High Definition Audio Controller [8086:9dc8]";

    fn detect(lines: &[&str]) -> GpuDetection {
        let mut text = String::from(LSPCI_NOISE);
        for line in lines {
            text.push('\n');
            text.push_str(line);
        }
        choose_gpu_setup(&parse_lspci_gpus(&text))
    }

    #[test]
    fn nvidia_generations_get_the_driver_that_supports_them() {
        let card = |id: &str| {
            detect(&[&format!(
                "0000:01:00.0 VGA compatible controller [0300]: NVIDIA Corporation X [10de:{id}]"
            )])
        };
        for (id, driver) in [
            ("1340", NvidiaDriver::Legacy580), // GeForce 830M
            ("1b80", NvidiaDriver::Legacy580), // GTX 1080
            ("1db1", NvidiaDriver::Legacy580), // Tesla V100
            ("1e04", NvidiaDriver::Open),      // RTX 2080 Ti
            ("2182", NvidiaDriver::Open),      // GTX 1660 Ti
            ("2c02", NvidiaDriver::Open),      // RTX 5080
        ] {
            let got = card(id);
            assert_eq!(got.vendor, GpuVendor::Nvidia, "{id}");
            assert_eq!(got.nvidia_driver, driver, "{id}");
            assert!(!got.nvidia_too_old, "{id}");
        }

        // GTX 780 and the GT 730M next to an Intel GPU: no driver left for them.
        let kepler = card("1004");
        assert_eq!(kepler.vendor, GpuVendor::Auto);
        assert!(kepler.nvidia_too_old);
        let hybrid = detect(&[
            LSPCI_INTEL,
            "0000:01:00.0 3D controller [0302]: NVIDIA Corporation GK208M [10de:1290]",
        ]);
        assert_eq!(hybrid.vendor, GpuVendor::Intel);
        assert_eq!(hybrid.prime, None);
        assert!(!hybrid.vendors.nvidia, "no NVIDIA variant of the profile");

        // Two generations: the driver that knows both.
        let both = detect(&[
            "0000:01:00.0 VGA compatible controller [0300]: NVIDIA Corporation X [10de:2182]",
            "0000:02:00.0 VGA compatible controller [0300]: NVIDIA Corporation X [10de:1b80]",
        ]);
        assert_eq!(both.nvidia_driver, NvidiaDriver::Legacy580);
    }

    #[test]
    fn a_framework_of_unknown_generation_gets_no_profile() {
        for product in ["Laptop 13", "Laptop 16", "Laptop 13 (Something New)"] {
            assert_eq!(
                match_nixos_hardware_profile("Framework", "", product, GpuVendor::Amd),
                None,
                "{product}"
            );
        }
    }

    #[test]
    fn single_gpu_machines_get_their_vendor_and_no_prime() {
        for (line, vendor) in [
            (LSPCI_AMD_DGPU, GpuVendor::Amd),
            (LSPCI_AMD_IGPU, GpuVendor::Amd),
            (LSPCI_INTEL, GpuVendor::Intel),
            (LSPCI_NVIDIA, GpuVendor::Nvidia),
        ] {
            let got = detect(&[line]);
            assert_eq!(got.vendor, vendor, "{line}");
            assert_eq!(got.prime, None, "{line}");
        }
    }

    #[test]
    fn amd_igpu_with_nvidia_dgpu_is_nvidia_with_prime_offload() {
        // The Ryzen + GeForce laptop: bus order lists NVIDIA first, the AMD iGPU later.
        let got = detect(&[LSPCI_NVIDIA, LSPCI_AMD_IGPU]);
        assert_eq!(got.vendor, GpuVendor::Nvidia);
        assert_eq!(
            got.prime,
            Some(PrimeOffload {
                integrated: GpuVendor::Amd,
                integrated_bus_id: "PCI:6:0:0".into(),
                nvidia_bus_id: "PCI:1:0:0".into(),
            })
        );
        assert!(got.vendors.amd && got.vendors.nvidia && !got.vendors.intel);
        assert!(got.description.contains("Radeon 680M"));
        assert!(got.description.contains("GeForce RTX 3060"));
        // The order of the lines must not matter.
        assert_eq!(
            detect(&[LSPCI_AMD_IGPU, LSPCI_NVIDIA]).vendor,
            GpuVendor::Nvidia
        );
    }

    #[test]
    fn intel_igpu_with_nvidia_dgpu_is_nvidia_with_prime_offload() {
        let got = detect(&[LSPCI_INTEL, LSPCI_NVIDIA]);
        assert_eq!(got.vendor, GpuVendor::Nvidia);
        assert_eq!(
            got.prime,
            Some(PrimeOffload {
                integrated: GpuVendor::Intel,
                integrated_bus_id: "PCI:0:2:0".into(),
                nvidia_bus_id: "PCI:1:0:0".into(),
            })
        );
    }

    #[test]
    fn virtual_machines_and_gpu_less_systems_stay_on_auto() {
        let vm = detect(&[LSPCI_VIRTIO]);
        assert_eq!(vm.vendor, GpuVendor::Auto);
        assert_eq!(vm.prime, None);
        assert!(vm.description.contains("Virtio"));

        let none = detect(&[]);
        assert_eq!(none.vendor, GpuVendor::Auto);
        assert_eq!(none.prime, None);

        // A passed-through NVIDIA card next to the virtual adapter: the driver, no PRIME.
        let passthrough = detect(&[LSPCI_VIRTIO, LSPCI_NVIDIA]);
        assert_eq!(passthrough.vendor, GpuVendor::Nvidia);
        assert_eq!(passthrough.prime, None);
    }

    #[test]
    fn prime_bus_ids_are_decimal_and_keep_a_non_zero_domain() {
        // lspci prints hex: bus 0x65 is 101, device 0x1f is 31.
        let nvidia =
            "0000:65:00.0 VGA compatible controller [0300]: NVIDIA Corporation TU104 [10de:1e87]";
        let intel = "10000:00:1f.0 Display controller [0380]: Intel Corporation Device [8086:a780]";
        let got = choose_gpu_setup(&parse_lspci_gpus(&format!("{nvidia}\n{intel}")));
        let prime = got.prime.expect("hybrid");
        assert_eq!(prime.nvidia_bus_id, "PCI:101:0:0");
        assert_eq!(prime.integrated_bus_id, "PCI:0@65536:31:0");
    }

    #[test]
    fn lspci_without_numeric_ids_falls_back_to_names() {
        let plain = "\
00:02.0 VGA compatible controller: Intel Corporation UHD Graphics 620 (rev 07)
01:00.0 3D controller: NVIDIA Corporation GP108M [GeForce MX150] (rev a1)";
        let got = choose_gpu_setup(&parse_lspci_gpus(plain));
        assert_eq!(got.vendor, GpuVendor::Nvidia);
        assert_eq!(
            got.prime.map(|p| (p.integrated_bus_id, p.nvidia_bus_id)),
            Some(("PCI:0:2:0".into(), "PCI:1:0:0".into()))
        );
    }

    #[test]
    fn sysfs_fallback_finds_the_same_hybrid_setup() {
        let root =
            std::env::temp_dir().join(format!("vexel-sysfs-gpu-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (addr, class, vendor, device) in [
            ("0000:00:00.0", "0x060000", "0x1022", "0x14b5"),
            ("0000:01:00.0", "0x030200", "0x10de", "0x2503"),
            ("0000:01:00.1", "0x040300", "0x10de", "0x228e"),
            ("0000:06:00.0", "0x030000", "0x1002", "0x1681"),
        ] {
            let dir = root.join(addr);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("class"), format!("{class}\n")).unwrap();
            fs::write(dir.join("vendor"), format!("{vendor}\n")).unwrap();
            fs::write(dir.join("device"), format!("{device}\n")).unwrap();
        }
        let gpus = read_sysfs_gpus(&root);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(gpus.len(), 2);
        let got = choose_gpu_setup(&gpus);
        assert_eq!(got.vendor, GpuVendor::Nvidia);
        assert_eq!(
            got.prime,
            Some(PrimeOffload {
                integrated: GpuVendor::Amd,
                integrated_bus_id: "PCI:6:0:0".into(),
                nvidia_bus_id: "PCI:1:0:0".into(),
            })
        );
    }

    #[test]
    fn hybrid_machines_match_both_the_amd_and_the_nvidia_profile_variants() {
        let hybrid = GpuVendors {
            amd: true,
            intel: false,
            nvidia: true,
        };
        assert_eq!(
            match_nixos_hardware_profile("Framework", "Laptop 16", "AMD Ryzen AI 300", hybrid)
                .map(|m| m.attr),
            Some("framework-16-amd-ai-300-series-nvidia")
        );
        assert_eq!(
            match_nixos_hardware_profile("LENOVO", "ThinkPad P14s Gen 5", "21ME", hybrid)
                .map(|m| m.attr),
            Some("lenovo-thinkpad-p14s-amd-gen5")
        );
    }

    #[test]
    fn live_medium_is_told_from_an_installed_system_by_its_mounts() {
        let live = "\
tmpfs / tmpfs rw,relatime,mode=755 0 0
/dev/sr0 /iso iso9660 ro,relatime 0 0
/dev/loop0 /nix/.ro-store squashfs ro,relatime 0 0
overlay /nix/store overlay rw,relatime 0 0
";
        assert!(mounts_show_live_medium(live));
        let installed = "\
/dev/nvme0n1p2 / btrfs rw,noatime,subvol=/@ 0 0
/dev/nvme0n1p2 /nix btrfs rw,noatime,subvol=/@nix 0 0
/dev/nvme0n1p1 /boot vfat rw 0 0
/dev/sdb1 /run/media/ml/iso vfat rw 0 0
";
        assert!(!mounts_show_live_medium(installed));
    }

    #[test]
    fn format_bytes_human_readable() {
        assert_eq!(format_bytes(32 * 1024 * 1024 * 1024), "32.0 GiB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024 * 1024), "2.00 TiB");
    }
}
