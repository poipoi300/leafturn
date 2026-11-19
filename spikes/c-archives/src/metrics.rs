//! Process measurements read from `/proc`, and small statistics.

use serde::Serialize;
use std::io;

/// Resident memory of this process, in KiB.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct MemorySample {
    /// Resident set now (`VmRSS`).
    pub rss_kib: u64,
    /// Peak resident set since the last reset (`VmHWM`).
    pub peak_rss_kib: u64,
}

/// Parses the `VmRSS` and `VmHWM` lines of `/proc/<pid>/status`.
pub fn parse_proc_status(text: &str) -> Option<MemorySample> {
    let field = |name: &str| {
        text.lines().find_map(|line| {
            line.strip_prefix(name)?
                .trim()
                .strip_suffix("kB")?
                .trim()
                .parse()
                .ok()
        })
    };
    Some(MemorySample {
        rss_kib: field("VmRSS:")?,
        peak_rss_kib: field("VmHWM:")?,
    })
}

/// Parses user plus system CPU seconds from `/proc/<pid>/stat`, at the Linux
/// default of 100 clock ticks per second.
pub fn parse_proc_stat_cpu(text: &str) -> Option<f64> {
    // The command name may contain spaces and parentheses; the fields that
    // matter follow the last closing parenthesis.
    let after = &text[text.rfind(')')? + 1..];
    let fields: Vec<&str> = after.split_whitespace().collect();
    let user: u64 = fields.get(11)?.parse().ok()?;
    let system: u64 = fields.get(12)?.parse().ok()?;
    Some((user + system) as f64 / 100.0)
}

/// Memory of this process now.
///
/// # Errors
///
/// `Unsupported` off Linux, or an IO or parse error.
pub fn memory() -> io::Result<MemorySample> {
    let text = read_proc("/proc/self/status")?;
    parse_proc_status(&text).ok_or_else(|| io::Error::other("unrecognised /proc/self/status"))
}

/// CPU seconds this process has used (user plus system).
///
/// # Errors
///
/// `Unsupported` off Linux, or an IO or parse error.
pub fn cpu_seconds() -> io::Result<f64> {
    let text = read_proc("/proc/self/stat")?;
    parse_proc_stat_cpu(&text).ok_or_else(|| io::Error::other("unrecognised /proc/self/stat"))
}

/// Starts a new peak-memory window: afterwards `peak_rss_kib` is the peak
/// since this call.
///
/// # Errors
///
/// `Unsupported` off Linux, or the IO error from the kernel.
pub fn reset_peak() -> io::Result<()> {
    if cfg!(not(target_os = "linux")) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    std::fs::write("/proc/self/clear_refs", "5")
}

fn read_proc(path: &str) -> io::Result<String> {
    if cfg!(not(target_os = "linux")) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    std::fs::read_to_string(path)
}

/// The value at quantile `q` (0..=1) by the nearest-rank method, or `None` for no samples.
pub fn percentile(values: &[f64], q: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    // Nearest rank: the smallest index whose cumulative share reaches `q`.
    let last = sorted.len() - 1;
    let rank = (0..=last)
        .find(|&index| (index + 1) as f64 / sorted.len() as f64 >= q)
        .unwrap_or(last);
    Some(sorted[rank])
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str =
        "Name:\tbench\nVmPeak:\t  900 kB\nVmHWM:\t  4321 kB\nVmRSS:\t  1234 kB\nThreads:\t3\n";

    #[test]
    fn status_lines_are_parsed_into_a_sample() {
        assert_eq!(
            parse_proc_status(STATUS),
            Some(MemorySample {
                rss_kib: 1234,
                peak_rss_kib: 4321
            })
        );
        assert_eq!(parse_proc_status("Name: x\n"), None);
        assert_eq!(parse_proc_status("VmRSS: abc kB\nVmHWM: 1 kB\n"), None);
    }

    #[test]
    fn stat_cpu_ticks_become_seconds_even_with_awkward_command_names() {
        let stat = "123 (we ird) name) S 1 2 3 4 5 6 7 8 9 10 250 50 0 0 20 0 1 0";
        assert_eq!(parse_proc_stat_cpu(stat), Some(3.0));
        assert_eq!(parse_proc_stat_cpu("no parenthesis"), None);
        assert_eq!(parse_proc_stat_cpu("1 (x) S 1"), None);
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let values = [5.0, 1.0, 4.0, 2.0, 3.0];
        assert_eq!(percentile(&values, 0.5), Some(3.0));
        assert_eq!(percentile(&values, 0.95), Some(5.0));
        assert_eq!(percentile(&values, 0.0), Some(1.0));
        assert_eq!(percentile(&values, 7.0), Some(5.0));
        assert_eq!(percentile(&[], 0.5), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_reports_memory_and_cpu_and_can_reset_its_peak() {
        let before = memory().unwrap();
        assert!(before.rss_kib > 0 && before.peak_rss_kib >= before.rss_kib);
        assert!(cpu_seconds().unwrap() >= 0.0);
        let ballast = vec![1_u8; 64 << 20];
        let grown = memory().unwrap();
        assert!(grown.peak_rss_kib >= before.rss_kib + 60_000);
        drop(ballast);
        reset_peak().unwrap();
        let after = memory().unwrap();
        assert!(after.peak_rss_kib < grown.peak_rss_kib);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn off_linux_the_probes_say_unsupported() {
        assert_eq!(memory().unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(
            cpu_seconds().unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(reset_peak().unwrap_err().kind(), io::ErrorKind::Unsupported);
    }
}
