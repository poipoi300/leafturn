//! `memwatch PID OUT.jsonl [SECONDS]`: samples a process's RSS and GPU memory
//! until it exits.

use std::process::Command;
use std::time::Duration;

use spike_b_atlas_compositor::procmem::watch;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(pid), Some(out)) = (
        args.first().and_then(|p| p.parse::<u32>().ok()),
        args.get(1),
    ) else {
        eprintln!("usage: memwatch PID OUT.jsonl [SECONDS]");
        std::process::exit(2);
    };
    let interval = Duration::from_secs_f64(args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5.0));
    let mut file = std::fs::File::create(out).expect("output opens");
    let nvidia = || {
        let output = Command::new("nvidia-smi")
            .args(["-q", "-d", "PIDS"])
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let alive = || std::path::Path::new(&format!("/proc/{pid}")).exists();
    watch(pid, &mut file, interval, nvidia, alive).expect("output writes");
}
