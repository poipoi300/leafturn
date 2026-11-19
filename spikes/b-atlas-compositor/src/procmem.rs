//! Process memory as the OS and GPU drivers report it.
//!
//! GPUI's atlas, driver allocations and allocator fragmentation are invisible
//! to the app's own byte counters (PLAN §4.4), so the churn run samples the
//! probe from outside: resident set from `/proc`, amdgpu per-client memory
//! from DRM fdinfo, and NVIDIA's per-process graphics memory from
//! `nvidia-smi`, which exposes no fdinfo keys.

use std::collections::BTreeMap;

/// Resident set size in bytes from `/proc/<pid>/status`.
#[must_use]
pub fn rss_from_status(status: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|rest| parse_size(rest.trim()))
}

/// Sums DRM fdinfo memory keys (`drm-memory-*`, `drm-total-*`,
/// `drm-resident-*`) in bytes, counting each DRM client once even when
/// several descriptors share it.
#[must_use]
pub fn drm_memory<'a>(fdinfos: impl IntoIterator<Item = &'a str>) -> BTreeMap<String, u64> {
    let mut clients = BTreeMap::new();
    for text in fdinfos {
        let mut client = None;
        let mut keys = BTreeMap::new();
        for line in text.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            if key == "drm-client-id" {
                client = value.parse::<u64>().ok();
            } else if ["drm-memory-", "drm-total-", "drm-resident-"]
                .iter()
                .any(|p| key.starts_with(p))
                && let Some(bytes) = parse_size(value)
            {
                keys.insert(key.to_owned(), bytes);
            }
        }
        if let Some(client) = client {
            clients.insert(client, keys);
        }
    }
    let mut totals = BTreeMap::new();
    for keys in clients.into_values() {
        for (key, bytes) in keys {
            *totals.entry(key).or_insert(0) += bytes;
        }
    }
    totals
}

/// The graphics memory `nvidia-smi -q -d PIDS` reports for `pid`, in bytes.
#[must_use]
pub fn nvidia_process_memory(report: &str, pid: u32) -> Option<u64> {
    let mut current = None;
    for line in report.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "Process ID" => current = value.trim().parse::<u32>().ok(),
            "Used GPU Memory" if current == Some(pid) => return parse_size(value.trim()),
            _ => {}
        }
    }
    None
}

/// Parses `"<n> kB"`, `"<n> KiB"`, `"<n> MiB"` or a bare byte count.
fn parse_size(text: &str) -> Option<u64> {
    let mut parts = text.split_whitespace();
    let number: u64 = parts.next()?.parse().ok()?;
    let unit = match parts.next() {
        None => 1,
        Some("kB" | "KiB") => 1 << 10,
        Some("MiB") => 1 << 20,
        Some("GiB") => 1 << 30,
        Some(_) => return None,
    };
    number.checked_mul(unit)
}

/// One sample of a live process on Linux.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sample {
    /// Resident set size.
    pub rss: Option<u64>,
    /// DRM fdinfo totals by key.
    pub drm: BTreeMap<String, u64>,
    /// NVIDIA graphics memory.
    pub nvidia: Option<u64>,
}

/// Reads one sample of `pid`; `nvidia_report` is the output of
/// `nvidia-smi -q -d PIDS` when that tool exists.
#[must_use]
pub fn sample(pid: u32, nvidia_report: Option<&str>) -> Sample {
    let proc = format!("/proc/{pid}");
    let rss = std::fs::read_to_string(format!("{proc}/status"))
        .ok()
        .and_then(|status| rss_from_status(&status));
    let fdinfos: Vec<String> = std::fs::read_dir(format!("{proc}/fdinfo"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .filter(|text| text.contains("drm-client-id"))
                .collect()
        })
        .unwrap_or_default();
    Sample {
        rss,
        drm: drm_memory(fdinfos.iter().map(String::as_str)),
        nvidia: nvidia_report.and_then(|report| nvidia_process_memory(report, pid)),
    }
}

impl Sample {
    /// The sample as a JSON object, sizes in MiB.
    #[must_use]
    pub fn to_json(&self, t: f64) -> serde_json::Value {
        let mib = |bytes: u64| f64::from(u32::try_from(bytes >> 10).unwrap_or(u32::MAX)) / 1024.0;
        serde_json::json!({
            "t": t,
            "rss_mib": self.rss.map(mib),
            "drm_mib": self.drm.iter().map(|(k, &v)| (k.clone(), mib(v))).collect::<BTreeMap<_, _>>(),
            "nvidia_mib": self.nvidia.map(mib),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rss_comes_from_the_status_line() {
        let status = "Name:\tprobe\nVmPeak:\t 900 kB\nVmRSS:\t  123456 kB\nThreads: 9\n";
        assert_eq!(rss_from_status(status), Some(123_456 * 1024));
        assert_eq!(rss_from_status("Name: x\n"), None);
    }

    #[test]
    fn drm_clients_count_once_across_shared_descriptors() {
        let a = "pos:\t0\ndrm-driver:\tamdgpu\ndrm-client-id:\t7\ndrm-memory-vram:\t2048 KiB\ndrm-memory-gtt:\t512 KiB\ndrm-engine-gfx:\t100 ns\n";
        let b = "drm-client-id:\t9\ndrm-memory-vram:\t1024 KiB\ndrm-total-vram:\t3 MiB\n";
        let totals = drm_memory([a, a, b, "flags: 0\n"]);
        assert_eq!(totals["drm-memory-vram"], 3072 * 1024);
        assert_eq!(totals["drm-memory-gtt"], 512 * 1024);
        assert_eq!(totals["drm-total-vram"], 3 << 20);
        assert!(!totals.contains_key("drm-engine-gfx"));
    }

    #[test]
    fn nvidia_memory_is_read_for_the_matching_process_only() {
        let report = "GPU 00000000:01:00.0\n    Processes\n        Process ID                        : 11\n            Type                          : G\n            Used GPU Memory               : 882 MiB\n        Process ID                        : 42\n            Used GPU Memory               : 240 MiB\n";
        assert_eq!(nvidia_process_memory(report, 42), Some(240 << 20));
        assert_eq!(nvidia_process_memory(report, 11), Some(882 << 20));
        assert_eq!(nvidia_process_memory(report, 5), None);
    }

    #[test]
    fn sizes_parse_with_units_and_reject_unknown_ones() {
        assert_eq!(parse_size("17"), Some(17));
        assert_eq!(parse_size("2 GiB"), Some(2 << 30));
        assert_eq!(parse_size("1 parsec"), None);
        assert_eq!(parse_size("many kB"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_current_process_samples_and_serialises() {
        let sample = sample(std::process::id(), None);
        assert!(sample.rss.is_some_and(|rss| rss > 0));
        let json = sample.to_json(1.5);
        assert_eq!(json["t"], 1.5);
        assert!(json["rss_mib"].as_f64().is_some_and(|mib| mib > 0.0));
        assert!(json["nvidia_mib"].is_null());
    }
}

/// Samples a process every `interval` while `alive()` holds, writing one JSON
/// line per sample and flushing each, so a crash loses at most one sample.
///
/// # Errors
///
/// Fails when the output cannot be written.
pub fn watch(
    pid: u32,
    out: &mut dyn std::io::Write,
    interval: std::time::Duration,
    mut nvidia: impl FnMut() -> Option<String>,
    mut alive: impl FnMut() -> bool,
) -> std::io::Result<usize> {
    let started = std::time::Instant::now();
    let mut samples = 0;
    while alive() {
        let report = nvidia();
        let line = sample(pid, report.as_deref()).to_json(started.elapsed().as_secs_f64());
        writeln!(out, "{line}")?;
        out.flush()?;
        samples += 1;
        std::thread::sleep(interval);
    }
    Ok(samples)
}

#[cfg(test)]
mod watch_tests {
    use super::*;

    #[test]
    fn watching_writes_a_line_per_sample_until_the_process_ends() {
        let mut out = Vec::new();
        let mut left = 3;
        let samples = watch(
            std::process::id(),
            &mut out,
            std::time::Duration::ZERO,
            || Some(String::new()),
            || {
                left -= 1;
                left >= 0
            },
        )
        .expect("writes to memory");
        assert_eq!(samples, 3);
        let text = String::from_utf8(out).expect("utf-8");
        assert_eq!(text.lines().count(), 3);
        for line in text.lines() {
            let value: serde_json::Value = serde_json::from_str(line).expect("JSON");
            assert!(value["t"].is_number());
        }
    }
}
