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

#[cfg(test)]
mod tests {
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
    fn this_process_has_cpu_time_and_memory() {
        let me = sample(std::process::id()).unwrap();
        assert!(me.rss_mib > 1.0);
        assert!(me.cpu_seconds >= 0.0);
        assert!(!me.name.is_empty());
        assert!(sample(u32::MAX).is_none());
    }

    #[test]
    fn a_child_is_part_of_its_parents_tree() {
        let mut child = Command::new("sleep")
            .arg("5")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pids = tree(std::process::id());
        assert!(pids.contains(&child.id()), "{pids:?}");
        let samples = sample_tree(std::process::id());
        assert!(samples.iter().any(|s| s.name == "sleep"));
        let line = record(1.5, &samples);
        assert!(line["processes"].as_array().unwrap().len() >= 2);
        assert!(line["rss_mib"].as_f64().unwrap() > 1.0);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(tree(u32::MAX), vec![u32::MAX]);
    }
}
