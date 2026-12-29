//! Hardware-aware setup: what this machine is (CPU, cores, memory,
//! architecture and, best effort, a GPU), which tier that is,
//! and what to switch on there.
//!
//! Detection only reads small files below a root directory (`/` in
//! production, a fixture directory in tests): `proc/cpuinfo`,
//! `proc/meminfo`, the cgroup memory limit (`sys/fs/cgroup/memory.max`,
//! or cgroup v1's `memory/memory.limit_in_bytes`), the device-tree model,
//! `sys/class/drm/card*/device` and `proc/driver/nvidia/gpus`. A missing or unreadable file leaves its
//! field unknown; nothing here fails or panics, and nothing is written.
//!
//! The recommendation is a suggestion only: the admin chooses. Suggested
//! models are the Apache-2.0 models listed below; no model is
//! downloaded or contacted from here.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// Most bytes read of one file (cpuinfo of a 256-core server is ~500 KiB).
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Most DRM cards and NVIDIA GPUs looked at.
const MAX_GPUS: usize = 16;

/// Below this much memory a machine is in the Raspberry Pi tier (an "8 GB"
/// mini PC reports about 7.6 GiB).
pub const MINI_PC_MIN_RAM_MIB: u64 = 7 * 1024;
/// Fewer cores than this: the Raspberry Pi tier.
pub const MINI_PC_MIN_CORES: u32 = 4;
/// ARM machines with at most this many cores and a device-tree board
/// (Raspberry Pi 5, RK3588 boards) are single-board computers, in the
/// Raspberry Pi tier. ARM servers and cloud VMs (ACPI, no board) are not.
pub const SBC_MAX_ARM_CORES: u32 = 8;
/// An AMD GPU needs this much of its own memory to count as a GPU for
/// models (integrated ones report a small carve-out).
pub const GPU_MIN_VRAM_MIB: u64 = 6 * 1024;

/// PCI vendor ids.
const VENDOR_NVIDIA: &str = "0x10de";
const VENDOR_AMD: &str = "0x1002";
const VENDOR_INTEL: &str = "0x8086";

/// What was found.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Hardware {
    /// `x86_64`, `aarch64`, …
    pub arch: String,
    /// The CPU model (`Intel(R) N100`, `Cortex-A76`), if known.
    pub cpu: Option<String>,
    /// Logical CPUs (0: unknown).
    pub cores: u32,
    /// Memory available to this server in MiB: the machine's total, or the
    /// container's memory limit if lower (0: unknown).
    pub ram_mib: u64,
    /// The container's (cgroup) memory limit in MiB, if one is set.
    pub memory_limit_mib: Option<u64>,
    /// The board (`Raspberry Pi 5 Model B Rev 1.0`), if the device tree or
    /// cpuinfo names one.
    pub board: Option<String>,
    pub gpus: Vec<Gpu>,
}

/// A graphics processor.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Gpu {
    /// `nvidia`, `amd`, `intel` or `other`.
    pub vendor: String,
    pub name: Option<String>,
    /// Its own memory in MiB, when the driver says.
    pub vram_mib: Option<u64>,
    /// Good for running models (NVIDIA, or AMD with enough own memory).
    pub usable: bool,
}

/// A hardware tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// Raspberry Pi 5 class: embeddings and background work; "Ask" shows
    /// the best pages without a generated answer.
    Pi,
    /// N100-class mini PC: 2–4B models answer at a few tokens a second.
    MiniPc,
    /// A GPU, or a cloud provider the admin opts into: 7B+ models.
    Gpu,
}

impl Tier {
    pub const ALL: [Tier; 3] = [Tier::Pi, Tier::MiniPc, Tier::Gpu];

    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Pi => "pi",
            Tier::MiniPc => "mini_pc",
            Tier::Gpu => "gpu",
        }
    }

    pub fn parse(s: &str) -> Option<Tier> {
        Tier::ALL.into_iter().find(|t| t.as_str() == s)
    }
}

/// Reads the machine below `root` (`/` normally). `arch` is the CPU
/// architecture (`std::env::consts::ARCH` normally).
pub fn detect(root: &Path, arch: &str) -> Hardware {
    let mut hw = Hardware {
        arch: arch.to_owned(),
        ..Hardware::default()
    };
    if let Some(text) = read(&root.join("proc/cpuinfo")) {
        cpuinfo(&text, &mut hw);
    }
    if let Some(text) = read(&root.join("proc/meminfo")) {
        hw.ram_mib = meminfo(&text).unwrap_or(0);
    }
    hw.memory_limit_mib = cgroup_limit(root);
    if let Some(limit) = hw.memory_limit_mib
        && (hw.ram_mib == 0 || limit < hw.ram_mib)
    {
        hw.ram_mib = limit;
    }
    for p in [
        "proc/device-tree/model",
        "sys/firmware/devicetree/base/model",
    ] {
        if hw.board.is_some() {
            break;
        }
        hw.board = read(&root.join(p)).and_then(|s| clean(s.trim_end_matches('\0')));
    }
    hw.gpus = gpus(root);
    hw
}

/// [`detect`] on this machine.
pub fn detect_here() -> Hardware {
    detect(Path::new("/"), std::env::consts::ARCH)
}

/// A file's text (at most [`MAX_FILE_BYTES`]); `None` when it cannot be
/// read.
fn read(path: &Path) -> Option<String> {
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(MAX_FILE_BYTES).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// A trimmed, non-empty, printable value of at most 120 characters.
fn clean(s: &str) -> Option<String> {
    let s: String = s
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    (!s.is_empty()).then_some(s)
}

/// ARM CPU names by `CPU part` (implementer 0x41, Arm Ltd.).
fn arm_core(part: &str) -> Option<&'static str> {
    Some(match part.to_ascii_lowercase().as_str() {
        "0xd03" => "Cortex-A53",
        "0xd04" => "Cortex-A35",
        "0xd05" => "Cortex-A55",
        "0xd07" => "Cortex-A57",
        "0xd08" => "Cortex-A72",
        "0xd09" => "Cortex-A73",
        "0xd0a" => "Cortex-A75",
        "0xd0b" => "Cortex-A76",
        "0xd0c" => "Neoverse-N1",
        "0xd0d" => "Cortex-A77",
        "0xd41" => "Cortex-A78",
        "0xd40" => "Neoverse-V1",
        "0xd49" => "Neoverse-N2",
        "0xd4f" => "Neoverse-V2",
        _ => return None,
    })
}

fn cpuinfo(text: &str, hw: &mut Hardware) {
    let mut cores = 0u32;
    let mut model: Option<String> = None;
    let mut implementer: Option<String> = None;
    let mut part: Option<String> = None;
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "processor" if v.parse::<u32>().is_ok() => cores = cores.saturating_add(1),
            // x86 (`model name`), POWER/MIPS (`cpu`/`cpu model`).
            "model name" | "cpu model" if model.is_none() => model = clean(v),
            "CPU implementer" if implementer.is_none() => implementer = Some(v.to_owned()),
            "CPU part" if part.is_none() => part = Some(v.to_owned()),
            // Raspberry Pi kernels name the board here.
            "Model" if hw.board.is_none() => hw.board = clean(v),
            _ => {}
        }
    }
    if model.is_none()
        && implementer.as_deref() == Some("0x41")
        && let Some(name) = part.as_deref().and_then(arm_core)
    {
        model = Some(name.to_owned());
    }
    hw.cpu = model;
    hw.cores = cores;
}

/// `MemTotal` in MiB.
fn meminfo(text: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
    let mut parts = line["MemTotal:".len()..].split_whitespace();
    let n: u64 = parts.next()?.parse().ok()?;
    let kib = match parts.next().map(str::to_ascii_lowercase).as_deref() {
        Some("kb") | None => n,
        Some("mb") => n.saturating_mul(1024),
        Some("gb") => n.saturating_mul(1024 * 1024),
        _ => return None,
    };
    Some(kib / 1024)
}

/// The cgroup memory limit in MiB (v2 `memory.max`, else v1
/// `memory.limit_in_bytes`); `None` when unlimited or unreadable. v1
/// writes "unlimited" as a number near `i64::MAX`.
fn cgroup_limit(root: &Path) -> Option<u64> {
    const UNLIMITED: u64 = 1 << 60;
    [
        "sys/fs/cgroup/memory.max",
        "sys/fs/cgroup/memory/memory.limit_in_bytes",
    ]
    .iter()
    .find_map(|p| {
        let v = read(&root.join(p))?;
        let bytes: u64 = v.trim().parse().ok()?;
        (bytes > 0 && bytes < UNLIMITED).then_some(bytes / (1024 * 1024))
    })
}

fn gpus(root: &Path) -> Vec<Gpu> {
    let mut out: Vec<Gpu> = Vec::new();
    // NVIDIA's driver names its GPUs (VRAM is not in this file).
    let nv = root.join("proc/driver/nvidia/gpus");
    let mut nvidia_names: Vec<String> = Vec::new();
    for dir in sorted_dirs(&nv).into_iter().take(MAX_GPUS) {
        let name = read(&dir.join("information")).and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("Model:"))
                .and_then(clean)
        });
        nvidia_names.push(name.unwrap_or_default());
    }
    // DRM cards (`card0`, not `card0-HDMI-A-1`).
    let mut nvidia_cards = 0usize;
    for dir in sorted_dirs(&root.join("sys/class/drm"))
        .into_iter()
        .filter(|d| {
            d.file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix("card"))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .take(MAX_GPUS)
    {
        let dev = dir.join("device");
        let Some(vendor) = read(&dev.join("vendor")).map(|v| v.trim().to_ascii_lowercase()) else {
            continue;
        };
        let vram_mib = read(&dev.join("mem_info_vram_total"))
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|b| b / (1024 * 1024));
        let gpu = match vendor.as_str() {
            VENDOR_NVIDIA => {
                let name = nvidia_names
                    .get(nvidia_cards)
                    .cloned()
                    .filter(|n| !n.is_empty());
                nvidia_cards += 1;
                Gpu {
                    vendor: "nvidia".into(),
                    name,
                    vram_mib,
                    usable: true,
                }
            }
            VENDOR_AMD => Gpu {
                vendor: "amd".into(),
                name: None,
                vram_mib,
                usable: vram_mib.is_some_and(|v| v >= GPU_MIN_VRAM_MIB),
            },
            VENDOR_INTEL => Gpu {
                vendor: "intel".into(),
                name: None,
                vram_mib,
                usable: false,
            },
            _ => Gpu {
                vendor: "other".into(),
                name: None,
                vram_mib,
                usable: false,
            },
        };
        out.push(gpu);
    }
    // NVIDIA GPUs the driver lists but no DRM card showed (no modeset).
    for name in nvidia_names.into_iter().skip(nvidia_cards) {
        out.push(Gpu {
            vendor: "nvidia".into(),
            name: Some(name).filter(|n| !n.is_empty()),
            vram_mib: None,
            usable: true,
        });
    }
    out
}

fn sorted_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .take(256)
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

/// Why the tier was chosen (for the UI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// A GPU good for models.
    Gpu,
    /// Not enough memory for 2–4B models next to the server.
    LowMemory,
    /// Too few cores.
    FewCores,
    /// An ARM single-board computer (a device-tree board with few cores).
    ArmBoard,
    /// Enough cores and memory for 2–4B models.
    MiniPc,
    /// The memory could not be read (the smallest tier is assumed).
    Unknown,
}

/// The tier of `hw` and why.
pub fn classify(hw: &Hardware) -> (Tier, Reason) {
    let arm = hw.arch.starts_with("aarch64") || hw.arch.starts_with("arm");
    if hw.gpus.iter().any(|g| g.usable) {
        (Tier::Gpu, Reason::Gpu)
    } else if hw.ram_mib == 0 {
        (Tier::Pi, Reason::Unknown)
    } else if hw.ram_mib < MINI_PC_MIN_RAM_MIB {
        (Tier::Pi, Reason::LowMemory)
    } else if hw.cores != 0 && hw.cores < MINI_PC_MIN_CORES {
        (Tier::Pi, Reason::FewCores)
    } else if arm && hw.board.is_some() && hw.cores <= SBC_MAX_ARM_CORES {
        (Tier::Pi, Reason::ArmBoard)
    } else {
        (Tier::MiniPc, Reason::MiniPc)
    }
}

/// A suggested model (table; Apache-2.0).
#[derive(Debug, Clone, Serialize)]
pub struct Suggested {
    /// `chat`, `vision` or `embedding`.
    pub role: &'static str,
    pub name: &'static str,
    /// Parameters, as the makers state them.
    pub size: &'static str,
    pub license: &'static str,
}

const APACHE: &str = "Apache-2.0";

const fn model(role: &'static str, name: &'static str, size: &'static str) -> Suggested {
    Suggested {
        role,
        name,
        size,
        license: APACHE,
    }
}

// table: the Raspberry Pi row names EmbeddingGemma 2; the
// mini PC row Gemma 4 E2B/E4B, Qwen3.5 2B/4B and Qwen3-VL 2B/4B; the GPU or
// cloud row "any". The embedding model is suggested on every tier (each
// runs meaning-based search).
const EMBEDDING: Suggested = model("embedding", "EmbeddingGemma 2", "270M");
const MINI_PC_CHAT: [Suggested; 4] = [
    model("chat", "Gemma 4 E2B", "2B"),
    model("chat", "Gemma 4 E4B", "4B"),
    model("chat", "Qwen3.5 2B", "2B"),
    model("chat", "Qwen3.5 4B", "4B"),
];
const MINI_PC_VISION: [Suggested; 2] = [
    model("vision", "Qwen3-VL 2B", "2B"),
    model("vision", "Qwen3-VL 4B", "4B"),
];

/// What to switch on for a tier.
#[derive(Debug, Clone, Serialize)]
pub struct Recommendation {
    pub tier: Tier,
    /// Every AI feature with the suggested switch.
    pub features: BTreeMap<&'static str, bool>,
    /// "Ask" shows the best pages without a generated answer.
    pub ask_pages_only: bool,
    pub models: Vec<Suggested>,
    /// Any text or image model fits (7B and larger answer best).
    pub any_model: bool,
}

/// The suggestion for `tier`.
pub fn recommend(tier: Tier) -> Recommendation {
    let on: &[&str] = match tier {
        // Embeddings and background enrichment; Ask without generation.
        Tier::Pi => &["ingest", "embeddings", "ask"],
        Tier::MiniPc | Tier::Gpu => manualhive_db::ai::FEATURES,
    };
    let features = manualhive_db::ai::FEATURES
        .iter()
        .map(|f| (*f, on.contains(f)))
        .collect();
    let mut models = vec![EMBEDDING];
    if tier == Tier::MiniPc {
        models.extend(MINI_PC_CHAT);
        models.extend(MINI_PC_VISION);
    }
    Recommendation {
        tier,
        features,
        ask_pages_only: tier == Tier::Pi,
        models,
        any_model: tier == Tier::Gpu,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/hardware")
            .join(name)
    }

    #[test]
    fn raspberry_pi_5() {
        let hw = detect(&fixture("pi5"), "aarch64");
        assert_eq!(hw.cpu.as_deref(), Some("Cortex-A76"));
        assert_eq!(hw.cores, 4);
        assert_eq!(hw.ram_mib, 8052);
        assert_eq!(hw.board.as_deref(), Some("Raspberry Pi 5 Model B Rev 1.0"));
        // The Pi's display controller is no GPU for models.
        assert!(hw.gpus.iter().all(|g| !g.usable), "{:?}", hw.gpus);
        assert_eq!(classify(&hw), (Tier::Pi, Reason::ArmBoard));
        let r = recommend(Tier::Pi);
        assert!(r.ask_pages_only);
        assert!(r.features["embeddings"] && r.features["ingest"]);
        assert!(!r.features["smart_import"]);
        // EmbeddingGemma 2 only.
        let names: Vec<&str> = r.models.iter().map(|m| m.name).collect();
        assert_eq!(names, ["EmbeddingGemma 2"]);
        assert!(r.models.iter().all(|m| m.license == "Apache-2.0"));
        assert!(!r.any_model);
    }

    #[test]
    fn intel_n100_with_16_gb() {
        let hw = detect(&fixture("n100"), "x86_64");
        assert_eq!(hw.cpu.as_deref(), Some("Intel(R) N100"));
        assert_eq!(hw.cores, 4);
        assert_eq!(hw.ram_mib, 15730);
        assert_eq!(hw.gpus.len(), 1);
        assert_eq!(hw.gpus[0].vendor, "intel");
        assert!(!hw.gpus[0].usable);
        assert_eq!(classify(&hw), (Tier::MiniPc, Reason::MiniPc));
        let r = recommend(Tier::MiniPc);
        assert!(!r.ask_pages_only);
        assert!(r.features.values().all(|on| *on));
        let names: Vec<&str> = r.models.iter().map(|m| m.name).collect();
        assert_eq!(
            names,
            [
                "EmbeddingGemma 2",
                "Gemma 4 E2B",
                "Gemma 4 E4B",
                "Qwen3.5 2B",
                "Qwen3.5 4B",
                "Qwen3-VL 2B",
                "Qwen3-VL 4B"
            ]
        );
    }

    #[test]
    fn x86_with_nvidia() {
        let hw = detect(&fixture("nvidia"), "x86_64");
        assert_eq!(
            hw.cpu.as_deref(),
            Some("AMD Ryzen 7 5800X 8-Core Processor")
        );
        assert_eq!(hw.cores, 16);
        assert_eq!(hw.ram_mib, 31_998);
        let nv: Vec<&Gpu> = hw.gpus.iter().filter(|g| g.vendor == "nvidia").collect();
        assert_eq!(nv.len(), 1, "{:?}", hw.gpus);
        assert_eq!(nv[0].name.as_deref(), Some("NVIDIA GeForce RTX 3060"));
        assert!(nv[0].usable);
        assert_eq!(classify(&hw), (Tier::Gpu, Reason::Gpu));
        // "Any" model; no particular text or image model named.
        let r = recommend(Tier::Gpu);
        assert!(r.any_model);
        assert!(r.models.iter().all(|m| m.role == "embedding"));
    }

    #[test]
    fn an_arm_cloud_vm_is_no_single_board_computer() {
        // Ampere Altra VM: 4 Neoverse-N1 cores, 24 GB, ACPI (no device
        // tree board).
        let hw = detect(&fixture("ampere-vm"), "aarch64");
        assert_eq!(hw.cpu.as_deref(), Some("Neoverse-N1"));
        assert_eq!(hw.cores, 4);
        assert_eq!(hw.ram_mib, 24_032);
        assert_eq!(hw.board, None);
        assert_eq!(classify(&hw), (Tier::MiniPc, Reason::MiniPc));
    }

    #[test]
    fn a_container_memory_limit_counts() {
        // 8 cores and 32 GB on the host, but the container may use 2 GB.
        let hw = detect(&fixture("container-2g"), "x86_64");
        assert_eq!(hw.cores, 8);
        assert_eq!(hw.memory_limit_mib, Some(2048));
        assert_eq!(hw.ram_mib, 2048);
        assert_eq!(classify(&hw), (Tier::Pi, Reason::LowMemory));
        // cgroup v1, and "max" / v1's "unlimited" leave the total alone.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("proc")).unwrap();
        std::fs::write(root.join("proc/meminfo"), "MemTotal: 16777216 kB\n").unwrap();
        std::fs::create_dir_all(root.join("sys/fs/cgroup/memory")).unwrap();
        let v1 = root.join("sys/fs/cgroup/memory/memory.limit_in_bytes");
        std::fs::write(&v1, "4294967296\n").unwrap();
        assert_eq!(detect(root, "x86_64").ram_mib, 4096);
        std::fs::write(&v1, "9223372036854771712\n").unwrap();
        let hw = detect(root, "x86_64");
        assert_eq!((hw.ram_mib, hw.memory_limit_mib), (16384, None));
        std::fs::write(root.join("sys/fs/cgroup/memory.max"), "max\n").unwrap();
        assert_eq!(detect(root, "x86_64").ram_mib, 16384);
        // A limit above the machine's memory changes nothing.
        std::fs::write(&v1, "68719476736\n").unwrap();
        assert_eq!(detect(root, "x86_64").ram_mib, 16384);
    }

    #[test]
    fn missing_files_leave_fields_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let hw = detect(dir.path(), "x86_64");
        assert_eq!(
            hw,
            Hardware {
                arch: "x86_64".into(),
                ..Hardware::default()
            }
        );
        assert_eq!(classify(&hw), (Tier::Pi, Reason::Unknown));
        // A root that does not exist at all.
        let hw = detect(Path::new("/nonexistent/manualhive/root"), "aarch64");
        assert_eq!(hw.cores, 0);
        // Garbage files.
        std::fs::create_dir_all(dir.path().join("proc")).unwrap();
        std::fs::write(dir.path().join("proc/cpuinfo"), [0xff, 0xfe, b':', 0]).unwrap();
        std::fs::write(dir.path().join("proc/meminfo"), "MemTotal: lots kB\n").unwrap();
        std::fs::create_dir_all(dir.path().join("sys/class/drm/card0")).unwrap();
        let hw = detect(dir.path(), "x86_64");
        assert_eq!((hw.cores, hw.ram_mib, hw.gpus.len()), (0, 0, 0));
    }

    #[test]
    fn small_and_amd_machines() {
        let mut hw = Hardware {
            arch: "x86_64".into(),
            cpu: None,
            cores: 4,
            ram_mib: 4 * 1024,
            memory_limit_mib: None,
            board: None,
            gpus: vec![],
        };
        assert_eq!(classify(&hw), (Tier::Pi, Reason::LowMemory));
        hw.ram_mib = 32 * 1024;
        hw.cores = 2;
        assert_eq!(classify(&hw), (Tier::Pi, Reason::FewCores));
        hw.cores = 8;
        hw.gpus.push(Gpu {
            vendor: "amd".into(),
            name: None,
            vram_mib: Some(512),
            usable: false,
        });
        assert_eq!(classify(&hw).0, Tier::MiniPc);
        // A big ARM server is no single-board computer.
        hw.arch = "aarch64".into();
        hw.cores = 64;
        assert_eq!(classify(&hw).0, Tier::MiniPc);
        // Nor is a small ARM machine without a board (a cloud VM) ...
        hw.cores = 8;
        assert_eq!(classify(&hw).0, Tier::MiniPc);
        // ... but one with a device-tree board is.
        hw.board = Some("Radxa ROCK 5B".into());
        assert_eq!(classify(&hw), (Tier::Pi, Reason::ArmBoard));
        assert_eq!(meminfo("MemTotal:       16107896 kB\n"), Some(15730));
        for t in Tier::ALL {
            assert_eq!(Tier::parse(t.as_str()), Some(t));
        }
    }
}
