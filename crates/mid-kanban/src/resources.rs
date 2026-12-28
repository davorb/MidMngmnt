use crate::config::FactoryConfig;
use crate::model::ResourceProfile;
use serde::{Deserialize, Serialize};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Live host resource measurements used by the hybrid admission gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceSnapshot {
    pub cpu_pct: f64,
    pub free_ram_gb: f64,
    pub total_ram_gb: f64,
    pub free_vram_gb: Option<f64>,
    pub total_vram_gb: Option<f64>,
}

impl Default for ResourceSnapshot {
    fn default() -> Self {
        Self {
            cpu_pct: 0.0,
            free_ram_gb: 0.0,
            total_ram_gb: 0.0,
            free_vram_gb: None,
            total_vram_gb: None,
        }
    }
}

/// Result of evaluating whether a card may be claimed under current host load & WIP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GateDecision {
    Allow,
    Deny(String),
}

impl GateDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, GateDecision::Allow)
    }
}

/// Pluggable host resource probe (real OS telemetry or deterministic test double).
pub trait ResourceProbe: Send + Sync {
    fn sample(&self) -> ResourceSnapshot;
}

/// Deterministic probe returning a fixed snapshot (ideal for unit tests).
#[derive(Debug, Clone)]
pub struct StaticResourceProbe {
    snapshot: ResourceSnapshot,
}

impl StaticResourceProbe {
    pub fn new(snapshot: ResourceSnapshot) -> Self {
        Self { snapshot }
    }

    pub fn healthy() -> Self {
        Self {
            snapshot: ResourceSnapshot {
                cpu_pct: 20.0,
                free_ram_gb: 32.0,
                total_ram_gb: 64.0,
                free_vram_gb: Some(16.0),
                total_vram_gb: Some(24.0),
            },
        }
    }
}

impl ResourceProbe for StaticResourceProbe {
    fn sample(&self) -> ResourceSnapshot {
        self.snapshot.clone()
    }
}

/// Evaluate hybrid admission gating:
/// 1. Hard WIP cap (`active_in_progress < cfg.max_wip`).
/// 2. Live CPU ceiling (`snap.cpu_pct <= cfg.max_cpu_pct`).
/// 3. Live RAM safety floor plus optional card `est_ram_gb`.
/// 4. Optional card `est_vram_gb` (only checked when specified; fails closed if VRAM is unavailable).
pub fn evaluate_resource_gate(
    active_in_progress: usize,
    profile: &ResourceProfile,
    snap: &ResourceSnapshot,
    cfg: &FactoryConfig,
) -> GateDecision {
    if active_in_progress >= cfg.max_wip {
        return GateDecision::Deny(format!(
            "WIP cap reached ({active_in_progress}/{} IN_PROGRESS)",
            cfg.max_wip
        ));
    }

    if snap.cpu_pct > cfg.max_cpu_pct {
        return GateDecision::Deny(format!(
            "CPU load {:.1}% exceeds cap {:.1}%",
            snap.cpu_pct, cfg.max_cpu_pct
        ));
    }

    let est_ram = profile.est_ram_gb.unwrap_or(0.0).max(0.0);
    let required_ram = cfg.min_free_ram_gb + est_ram;
    if snap.free_ram_gb < required_ram {
        return GateDecision::Deny(format!(
            "Free RAM {:.2} GB below required {:.2} GB (floor {:.2} GB + card {:.2} GB)",
            snap.free_ram_gb, required_ram, cfg.min_free_ram_gb, est_ram
        ));
    }

    if let Some(est_vram) = profile.est_vram_gb.filter(|v| *v > 0.0) {
        let required_vram = cfg.min_free_vram_gb + est_vram;
        match snap.free_vram_gb {
            None => {
                return GateDecision::Deny(format!(
                    "Card requires {:.2} GB VRAM (total required {:.2} GB with floor {:.2} GB), but GPU VRAM telemetry is unavailable",
                    est_vram, required_vram, cfg.min_free_vram_gb
                ));
            }
            Some(free_vram) if free_vram < required_vram => {
                return GateDecision::Deny(format!(
                    "Free VRAM {:.2} GB below required {:.2} GB (floor {:.2} GB + card {:.2} GB)",
                    free_vram, required_vram, cfg.min_free_vram_gb, est_vram
                ));
            }
            Some(_) => {}
        }
    }

    GateDecision::Allow
}

#[derive(Debug, Clone, Copy)]
struct CpuSample {
    total: u64,
    idle: u64,
    last_pct: f64,
    at: Instant,
}

/// Cross-platform OS resource probe:
/// - Linux: `/proc/stat`, `/proc/meminfo`, and optional `nvidia-smi`.
/// - macOS: `sysctl` + `vm_stat` and graceful `None` for VRAM.
#[derive(Debug, Default)]
pub struct SystemResourceProbe {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    prev_cpu: Mutex<Option<CpuSample>>,
}

impl SystemResourceProbe {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ResourceProbe for SystemResourceProbe {
    fn sample(&self) -> ResourceSnapshot {
        #[cfg(target_os = "linux")]
        {
            let cpu_pct = self.sample_linux_cpu().unwrap_or(0.0);
            let (free_ram_gb, total_ram_gb) = sample_linux_meminfo().unwrap_or((0.0, 0.0));
            let (free_vram_gb, total_vram_gb) = sample_nvidia_vram();
            ResourceSnapshot {
                cpu_pct,
                free_ram_gb,
                total_ram_gb,
                free_vram_gb,
                total_vram_gb,
            }
        }
        #[cfg(target_os = "macos")]
        {
            let cpu_pct = sample_macos_cpu().unwrap_or(0.0);
            let (free_ram_gb, total_ram_gb) = sample_macos_memory().unwrap_or((0.0, 0.0));
            ResourceSnapshot {
                cpu_pct,
                free_ram_gb,
                total_ram_gb,
                free_vram_gb: None,
                total_vram_gb: None,
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            ResourceSnapshot::default()
        }
    }
}

#[cfg(target_os = "linux")]
impl SystemResourceProbe {
    fn sample_linux_cpu(&self) -> Option<f64> {
        let mut guard = self.prev_cpu.lock().ok()?;
        let now = Instant::now();

        if let Some(prev) = *guard {
            if now.duration_since(prev.at) < Duration::from_millis(25) {
                return Some(prev.last_pct);
            }
            let (total_now, idle_now) = read_proc_stat_totals()?;
            let pct = compute_cpu_pct(prev.total, prev.idle, total_now, idle_now);
            *guard = Some(CpuSample {
                total: total_now,
                idle: idle_now,
                last_pct: pct,
                at: now,
            });
            return Some(pct);
        }

        // Initial cold sample: take a short 30ms delta so CPU% reflects live usage rather than boot average.
        let (total_now, idle_now) = read_proc_stat_totals()?;
        drop(guard);
        std::thread::sleep(Duration::from_millis(30));
        let (total_next, idle_next) = read_proc_stat_totals()?;
        let pct = compute_cpu_pct(total_now, idle_now, total_next, idle_next);
        if let Ok(mut guard) = self.prev_cpu.lock() {
            *guard = Some(CpuSample {
                total: total_next,
                idle: idle_next,
                last_pct: pct,
                at: Instant::now(),
            });
        }
        Some(pct)
    }
}

#[cfg(target_os = "linux")]
fn read_proc_stat_totals() -> Option<(u64, u64)> {
    let contents = std::fs::read_to_string("/proc/stat").ok()?;
    parse_proc_stat_totals(&contents)
}

pub(crate) fn parse_proc_stat_totals(contents: &str) -> Option<(u64, u64)> {
    let first_line = contents.lines().find(|l| l.starts_with("cpu "))?;
    let fields: Vec<u64> = first_line
        .split_whitespace()
        .skip(1)
        .filter_map(|tok| tok.parse::<u64>().ok())
        .collect();
    if fields.len() < 4 {
        return None;
    }
    let total: u64 = fields.iter().copied().sum();
    // idle = idle (idx 3) + iowait (idx 4 if present)
    let idle = fields[3].saturating_add(fields.get(4).copied().unwrap_or(0));
    Some((total, idle))
}

pub(crate) fn compute_cpu_pct(total_a: u64, idle_a: u64, total_b: u64, idle_b: u64) -> f64 {
    let delta_total = total_b.saturating_sub(total_a);
    let delta_idle = idle_b.saturating_sub(idle_a);
    if delta_total == 0 {
        return 0.0;
    }
    let busy = delta_total.saturating_sub(delta_idle);
    ((busy as f64 / delta_total as f64) * 100.0).clamp(0.0, 100.0)
}

#[cfg(target_os = "linux")]
fn sample_linux_meminfo() -> Option<(f64, f64)> {
    let contents = std::fs::read_to_string("/proc/meminfo").ok()?;
    parse_proc_meminfo(&contents)
}

pub(crate) fn parse_proc_meminfo(contents: &str) -> Option<(f64, f64)> {
    let mut mem_total_kb: Option<u64> = None;
    let mut mem_avail_kb: Option<u64> = None;
    let mut mem_free_kb: u64 = 0;
    let mut buffers_kb: u64 = 0;
    let mut cached_kb: u64 = 0;

    for line in contents.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(val) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        match key {
            "MemTotal:" => mem_total_kb = Some(val),
            "MemAvailable:" => mem_avail_kb = Some(val),
            "MemFree:" => mem_free_kb = val,
            "Buffers:" => buffers_kb = val,
            "Cached:" => cached_kb = val,
            _ => {}
        }
    }

    let total_kb = mem_total_kb?;
    let avail_kb = mem_avail_kb.unwrap_or_else(|| mem_free_kb + buffers_kb + cached_kb);
    const KB_PER_GB: f64 = 1024.0 * 1024.0;
    Some((avail_kb as f64 / KB_PER_GB, total_kb as f64 / KB_PER_GB))
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn sample_nvidia_vram() -> (Option<f64>, Option<f64>) {
    let Ok(output) = Command::new("nvidia-smi")
        .args([
            "--query-gpu=memory.free,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output()
    else {
        return (None, None);
    };
    if !output.status.success() {
        return (None, None);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_nvidia_smi_csv(&text)
}

pub(crate) fn parse_nvidia_smi_csv(text: &str) -> (Option<f64>, Option<f64>) {
    let mut best: Option<(f64, f64)> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut cols = trimmed.split(',');
        let Some(free_mib) = cols.next().and_then(|s| s.trim().parse::<f64>().ok()) else {
            continue;
        };
        let Some(total_mib) = cols.next().and_then(|s| s.trim().parse::<f64>().ok()) else {
            continue;
        };
        let free_gb = free_mib / 1024.0;
        let total_gb = total_mib / 1024.0;
        if best.is_none_or(|(b_free, _)| free_gb > b_free) {
            best = Some((free_gb, total_gb));
        }
    }
    match best {
        Some((free, total)) => (Some(free), Some(total)),
        None => (None, None),
    }
}

#[cfg(target_os = "macos")]
fn sample_macos_cpu() -> Option<f64> {
    let ncpu_out = Command::new("sysctl").args(["-n", "hw.ncpu"]).output().ok()?;
    let ncpu: f64 = String::from_utf8_lossy(&ncpu_out.stdout)
        .trim()
        .parse()
        .ok()?;
    let load_out = Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()?;
    let load_str = String::from_utf8_lossy(&load_out.stdout);
    // Format: "{ 1.23 1.45 1.67 }"
    let load_1m: f64 = load_str
        .trim()
        .trim_matches(|c| c == '{' || c == '}' || c == ' ')
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    if ncpu <= 0.0 {
        return None;
    }
    Some(((load_1m / ncpu) * 100.0).clamp(0.0, 100.0))
}

#[cfg(target_os = "macos")]
fn sample_macos_memory() -> Option<(f64, f64)> {
    let mem_out = Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()?;
    let total_bytes: u64 = String::from_utf8_lossy(&mem_out.stdout)
        .trim()
        .parse()
        .ok()?;
    let vm_out = Command::new("vm_stat").output().ok()?;
    let vm_text = String::from_utf8_lossy(&vm_out.stdout);
    let page_size: u64 = vm_text
        .lines()
        .next()
        .and_then(|l| {
            l.split("page size of ")
                .nth(1)
                .and_then(|r| r.split_whitespace().next())
                .and_then(|n| n.parse::<u64>().ok())
        })
        .unwrap_or(4096);

    let mut avail_pages: u64 = 0;
    for line in vm_text.lines() {
        for key in [
            "Pages free:",
            "Pages inactive:",
            "Pages speculative:",
            "Pages purgeable:",
        ] {
            if let Some(rest) = line.strip_prefix(key)
                && let Ok(val) = rest.trim().trim_end_matches('.').parse::<u64>()
            {
                avail_pages = avail_pages.saturating_add(val);
            }
        }
    }
    const BYTES_PER_GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let free_gb = (avail_pages.saturating_mul(page_size)) as f64 / BYTES_PER_GB;
    let total_gb = total_bytes as f64 / BYTES_PER_GB;
    Some((free_gb, total_gb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_proc_stat_and_computes_cpu_pct() {
        let a = "cpu  100 0 50 850 0 0 0 0 0 0\ncpu0 50 0 25 425\n";
        let b = "cpu  150 0 75 875 0 0 0 0 0 0\ncpu0 75 0 38 437\n";
        let (ta, ia) = parse_proc_stat_totals(a).unwrap();
        let (tb, ib) = parse_proc_stat_totals(b).unwrap();
        let pct = compute_cpu_pct(ta, ia, tb, ib);
        assert!((pct - 75.0).abs() < 1e-6, "expected 75.0%, got {pct}");
    }

    #[test]
    fn parses_linux_proc_meminfo_and_nvidia_csv() {
        let meminfo = "\
MemTotal:       33554432 kB
MemFree:         4194304 kB
MemAvailable:   16777216 kB
Buffers:          524288 kB
Cached:          8388608 kB
";
        let (free_gb, total_gb) = parse_proc_meminfo(meminfo).unwrap();
        assert!((total_gb - 32.0).abs() < 1e-6);
        assert!((free_gb - 16.0).abs() < 1e-6);

        let csv = "4096, 8192\n12288, 24576\n";
        let (free_vram, total_vram) = parse_nvidia_smi_csv(csv);
        assert_eq!(free_vram, Some(12.0));
        assert_eq!(total_vram, Some(24.0));
        assert_eq!(parse_nvidia_smi_csv(""), (None, None));
    }

    #[test]
    fn system_resource_probe_returns_sane_telemetry() {
        let probe = SystemResourceProbe::new();
        let snap = probe.sample();
        assert!((0.0..=100.0).contains(&snap.cpu_pct));
        assert!(snap.total_ram_gb > 0.0);
        assert!(snap.free_ram_gb >= 0.0);
        assert!(snap.free_ram_gb <= snap.total_ram_gb + 0.1);

        // Rapid consecutive CPU sampling must return cached CPU% without triggering a 30ms sleep.
        #[cfg(target_os = "linux")]
        {
            let start = Instant::now();
            let pct2 = probe.sample_linux_cpu().expect("cached cpu pct");
            let elapsed = start.elapsed();
            assert!((0.0..=100.0).contains(&pct2));
            assert!(
                elapsed < Duration::from_millis(20),
                "rapid consecutive CPU sample should not sleep 30ms (took {elapsed:?})"
            );
        }
    }
}
