//! CPU and memory of a process tree from `/proc`, for the long runs.

use std::fs;

/// What one process used, as `/proc` reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessSample {
    /// Process ID.
    pub pid: u32,
    /// The executable name.
    pub name: String,
    /// User plus system CPU seconds so far.
    pub cpu_seconds: f64,
    /// Resident set in MiB.
    pub rss_mib: f64,
}

/// Parses the contents of `/proc/<pid>/stat`: the name sits in parentheses
/// and may itself contain spaces and parentheses, so fields count from the
/// last `)`. Returns the name and the user plus system ticks.
#[must_use]
pub fn parse_stat(stat: &str) -> Option<(String, u64)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let name = stat.get(open + 1..close)?.to_owned();
    // After the name: state ppid pgrp session tty tpgid flags minflt cminflt
    // majflt cmajflt utime stime — utime is the 12th field after the name.
    let mut fields = stat.get(close + 2..)?.split_whitespace();
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some((name, utime + stime))
}

/// Resident pages from `/proc/<pid>/statm`.
#[must_use]
pub fn parse_statm(statm: &str) -> Option<u64> {
    statm.split_whitespace().nth(1)?.parse().ok()
}

fn clock_ticks() -> f64 {
    rustix::param::clock_ticks_per_second() as f64
}

/// Samples one process, or `None` when it is gone or unreadable.
#[must_use]
pub fn sample(pid: u32) -> Option<ProcessSample> {
    let (name, ticks) = parse_stat(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)?;
    let pages = parse_statm(&fs::read_to_string(format!("/proc/{pid}/statm")).ok()?)?;
    let page = rustix::param::page_size() as f64;
    Some(ProcessSample {
        pid,
        name,
        cpu_seconds: ticks as f64 / clock_ticks(),
        rss_mib: pages as f64 * page / 1_048_576.0,
    })
}

/// `root` and every descendant, found through `/proc/<pid>/task/*/children`.
#[must_use]
pub fn tree(root: u32) -> Vec<u32> {
    let mut found = vec![root];
    let mut next = 0;
    while let Some(&pid) = found.get(next) {
        next += 1;
        let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
            continue;
        };
        for task in tasks.flatten() {
            let children = fs::read_to_string(task.path().join("children")).unwrap_or_default();
            for child in children.split_whitespace().filter_map(|c| c.parse().ok()) {
                if !found.contains(&child) {
                    found.push(child);
                }
            }
        }
    }
    found
}

/// Samples `root` and its descendants.
#[must_use]
pub fn sample_tree(root: u32) -> Vec<ProcessSample> {
    tree(root).into_iter().filter_map(sample).collect()
}

/// One line of a memwatch record: every process of the tree plus totals.
#[must_use]
pub fn record(at_s: f64, samples: &[ProcessSample]) -> serde_json::Value {
    serde_json::json!({
        "t": at_s,
        "cpu_s": samples.iter().map(|s| s.cpu_seconds).sum::<f64>(),
        "rss_mib": samples.iter().map(|s| s.rss_mib).sum::<f64>(),
        "processes": samples.iter().map(|s| serde_json::json!({
            "pid": s.pid, "name": s.name, "cpu_s": s.cpu_seconds, "rss_mib": s.rss_mib,
        })).collect::<Vec<_>>(),
    })
}

/// What a memwatch file adds up to: CPU cores used (CPU seconds over elapsed
/// seconds, from the first to the last record) and peak resident MiB, in total
/// and per executable name.
///
/// # Errors
///
/// A message naming the first line that is not a memwatch record.
pub fn summarize_memwatch(text: &str) -> Result<serde_json::Value, String> {
    use std::collections::BTreeMap;
    let mut records = Vec::new();
    for (index, line) in text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
    {
        let value: serde_json::Value =
            serde_json::from_str(line).map_err(|error| format!("line {}: {error}", index + 1))?;
        if value["t"].as_f64().is_none() {
            return Err(format!("line {}: not a memwatch record", index + 1));
        }
        records.push(value);
    }
    let (Some(first), Some(last)) = (records.first(), records.last()) else {
        return Ok(serde_json::json!({"records": 0}));
    };
    let elapsed = last["t"].as_f64().unwrap_or(0.0) - first["t"].as_f64().unwrap_or(0.0);
    let cores = |from: f64, to: f64| {
        if elapsed > 0.0 {
            (to - from) / elapsed
        } else {
            0.0
        }
    };
    let total = |record: &serde_json::Value| record["cpu_s"].as_f64().unwrap_or(0.0);
    let mut per_process: BTreeMap<String, (f64, f64, f64)> = BTreeMap::new();
    for (position, record) in records.iter().enumerate() {
        for process in record["processes"].as_array().into_iter().flatten() {
            let name = process["name"].as_str().unwrap_or("?").to_owned();
            let (cpu, rss) = (
                process["cpu_s"].as_f64().unwrap_or(0.0),
                process["rss_mib"].as_f64().unwrap_or(0.0),
            );
            let entry = per_process.entry(name).or_insert((cpu, cpu, 0.0));
            if position > 0 {
                entry.1 = cpu;
            }
            entry.2 = entry.2.max(rss);
        }
    }
    Ok(serde_json::json!({
        "records": records.len(),
        "seconds": elapsed,
        "cpu_cores": cores(total(first), total(last)),
        "peak_rss_mib": records.iter().map(|r| r["rss_mib"].as_f64().unwrap_or(0.0)).fold(0.0, f64::max),
        "processes": per_process.into_iter().map(|(name, (first_cpu, last_cpu, rss))| {
            serde_json::json!({"name": name, "cpu_cores": cores(first_cpu, last_cpu), "peak_rss_mib": rss})
        }).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn stat_parsing_survives_names_with_spaces_and_parentheses() {
        let stat = "123 (we ird) name) S 1 123 123 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 1 0 5 1000 20 \
                    18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0";
        assert_eq!(parse_stat(stat), Some(("we ird) name".to_owned(), 300)));
        assert_eq!(parse_stat("garbage"), None);
        assert_eq!(parse_stat("1 (x) S 1"), None);
        assert_eq!(parse_statm("100 25 3 1 0 20 0"), Some(25));
        assert_eq!(parse_statm("100"), None);
    }

    #[test]
    fn a_memwatch_file_becomes_cores_and_peak_memory_per_process() {
        let line = |t: f64, probe: f64, worker: f64, rss: f64| {
            serde_json::json!({"t": t, "cpu_s": probe + worker, "rss_mib": rss, "processes": [
                {"pid": 1, "name": "probe", "cpu_s": probe, "rss_mib": rss / 2.0},
                {"pid": 2, "name": "worker", "cpu_s": worker, "rss_mib": rss / 2.0},
            ]})
            .to_string()
        };
        let text = [
            line(0.0, 1.0, 2.0, 100.0),
            line(10.0, 3.0, 7.0, 300.0),
            line(20.0, 5.0, 12.0, 200.0),
        ]
        .join("\n");
        let summary = summarize_memwatch(&text).unwrap();
        assert_eq!(summary["records"], 3);
        assert!((summary["cpu_cores"].as_f64().unwrap() - 0.7).abs() < 1e-9);
        assert_eq!(summary["peak_rss_mib"], 300.0);
        let processes = summary["processes"].as_array().unwrap();
        assert_eq!(processes[0]["name"], "probe");
        assert!((processes[0]["cpu_cores"].as_f64().unwrap() - 0.2).abs() < 1e-9);
        assert!((processes[1]["cpu_cores"].as_f64().unwrap() - 0.5).abs() < 1e-9);
        assert_eq!(summarize_memwatch("").unwrap()["records"], 0);
        assert!(
            summarize_memwatch("{}")
                .unwrap_err()
                .contains("not a memwatch record")
        );
        assert!(summarize_memwatch("nope").is_err());
    }

    #[test]
    fn this_process_has_cpu_time_and_memory() {
        let me = sample(std::process::id()).unwrap();
        assert!(me.rss_mib > 1.0);
        assert!(me.cpu_seconds >= 0.0);
        assert!(!me.name.is_empty());
        assert!(sample(u32::MAX).is_none());
    }

    #[test]
    fn a_child_is_part_of_its_parents_tree() {
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // The echo proves exec has set the process name. The open input pipe
        // keeps the child alive across both /proc snapshots.
        let mut input = child.stdin.take().unwrap();
        let marker = b"ready\n";
        input.write_all(marker).unwrap();
        let mut echo = [0; 6];
        child
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut echo)
            .unwrap();
        let pid = child.id();
        let pids = tree(std::process::id());
        let samples = sample_tree(std::process::id());
        drop(input);
        assert!(child.wait().unwrap().success());
        assert_eq!(&echo, marker);
        assert!(pids.contains(&pid), "{pids:?}");
        assert!(
            samples.iter().any(|s| s.pid == pid && s.name == "cat"),
            "{samples:?}"
        );
        let line = record(1.5, &samples);
        assert!(line["processes"].as_array().unwrap().len() >= 2);
        assert!(line["rss_mib"].as_f64().unwrap() > 1.0);
        assert_eq!(tree(u32::MAX), vec![u32::MAX]);
    }
}
