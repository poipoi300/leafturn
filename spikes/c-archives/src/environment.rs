//! What machine and filesystem the numbers came from.

use serde_json::{Value, json};
use std::path::Path;

/// The `model name` line of the first processor in `/proc/cpuinfo` text.
pub fn parse_cpu_model(cpuinfo: &str) -> Option<String> {
    cpuinfo
        .lines()
        .find_map(|line| line.strip_prefix("model name"))
        .and_then(|rest| rest.split_once(':'))
        .map(|(_, model)| model.trim().to_owned())
}

/// `MemTotal` in KiB from `/proc/meminfo` text.
pub fn parse_mem_total_kib(meminfo: &str) -> Option<u64> {
    meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))
        .and_then(|rest| rest.trim().strip_suffix("kB"))
        .and_then(|number| number.trim().parse().ok())
}

/// The device, filesystem type and options of the mount containing `path`,
/// from `/proc/mounts` text (the longest matching mount point wins).
pub fn mount_of(mounts: &str, path: &Path) -> Option<(String, String, String)> {
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((
                fields.next()?,
                fields.next()?,
                fields.next()?,
                fields.next()?,
            ))
        })
        .filter(|(_, point, _, _)| path.starts_with(point))
        .max_by_key(|(_, point, _, _)| point.len())
        .map(|(device, _, kind, options)| (device.to_owned(), kind.to_owned(), options.to_owned()))
}

/// A description of this machine for the results file.
pub fn describe(fixtures: &Path) -> Value {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let mount = mount_of(
        &read("/proc/mounts"),
        &fixtures
            .canonicalize()
            .unwrap_or_else(|_| fixtures.to_path_buf()),
    );
    json!({
        "cpu": parse_cpu_model(&read("/proc/cpuinfo")),
        "logical_cpus": std::thread::available_parallelism().map(|n| n.get()).ok(),
        "mem_total_kib": parse_mem_total_kib(&read("/proc/meminfo")),
        "kernel": read("/proc/sys/kernel/osrelease").trim(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "fixtures_mount": mount.map(|(device, kind, options)| json!({"device": device, "fs": kind, "options": options})),
        "seven_zip": crate::fixtures::sevenz::find_tool().map(|tool| tool.banner),
        "libarchive": libarchive_version(),
        "backends": crate::registry::ids(),
        "crate_version": env!("CARGO_PKG_VERSION"),
    })
}

fn libarchive_version() -> Option<String> {
    #[cfg(feature = "libarchive")]
    {
        Some(crate::backend::libarchive::version())
    }
    #[cfg(not(feature = "libarchive"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpuinfo_and_meminfo_lines_are_parsed() {
        let cpuinfo = "processor\t: 0\nmodel name\t: AMD Test 9000\nflags\t: a b\n";
        assert_eq!(parse_cpu_model(cpuinfo).as_deref(), Some("AMD Test 9000"));
        assert_eq!(parse_cpu_model("nothing"), None);
        assert_eq!(
            parse_mem_total_kib("MemTotal:       16384 kB\nMemFree: 1 kB\n"),
            Some(16384)
        );
        assert_eq!(parse_mem_total_kib("MemFree: 1 kB"), None);
    }

    #[test]
    fn the_longest_matching_mount_point_is_chosen() {
        let mounts = "/dev/a / ext4 rw,relatime 0 0\n/dev/b /home xfs rw 0 0\n/dev/c /home/fixtures btrfs ro 0 0\ntmpfs /tmp tmpfs rw 0 0\n";
        let found = mount_of(mounts, Path::new("/home/fixtures/x/y.zip")).unwrap();
        assert_eq!(found, ("/dev/c".into(), "btrfs".into(), "ro".into()));
        let other = mount_of(mounts, Path::new("/home/user/file")).unwrap();
        assert_eq!(other.1, "xfs");
        assert_eq!(mount_of("", Path::new("/x")), None);
    }

    #[test]
    fn describe_reports_the_platform_and_backends() {
        let value = describe(Path::new("."));
        assert_eq!(value["os"], std::env::consts::OS);
        assert!(value["backends"].as_array().unwrap().len() >= 4);
        assert!(value["crate_version"].is_string());
    }
}
