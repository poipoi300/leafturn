//! Argument handling for the three binaries.

use crate::environment;
use crate::fixtures::catalog::{self, IDS, Scale, Store};
use crate::fixtures::sevenz::find_tool;
use crate::matrix::{self, Invocation};
use crate::scenarios;
use serde_json::{Value, json};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

/// How long one scenario may run before the driver kills it.
const RUN_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// How often the driver records that it is still alive during a long run.
const HEARTBEAT: Duration = Duration::from_secs(30);
/// Address-space limit for child runs, in KiB, so a hostile archive fails
/// loudly instead of exhausting the machine.
const CHILD_ADDRESS_SPACE_KIB: u64 = 12 * 1024 * 1024;

fn fail(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::from(2)
}

/// `fixtures <dir> <full|tiny> [id...]`.
pub fn fixtures_main(args: Vec<String>) -> ExitCode {
    let [dir, scale, ids @ ..] = args.as_slice() else {
        return fail("usage: fixtures <dir> <full|tiny> [id...]");
    };
    let scale = match scale.as_str() {
        "full" => Scale::Full,
        "tiny" => Scale::Tiny,
        other => return fail(&format!("scale must be full or tiny, not {other}")),
    };
    let store = Store {
        root: PathBuf::from(dir),
    };
    let tool = find_tool();
    let wanted: Vec<&str> = if ids.is_empty() {
        IDS.to_vec()
    } else {
        ids.iter().map(String::as_str).collect()
    };
    for id in wanted {
        let started = Instant::now();
        match catalog::generate(id, &store, scale, tool.as_ref()) {
            Ok(manifests) => {
                for manifest in &manifests {
                    println!(
                        "{id}: {} bytes, sha256 {}, {:.1}s",
                        manifest.bytes,
                        manifest.sha256,
                        started.elapsed().as_secs_f64()
                    );
                }
                if manifests.is_empty() {
                    println!("{id}: done, {:.1}s", started.elapsed().as_secs_f64());
                }
            }
            Err(error) => return fail(&format!("{id}: {error}")),
        }
    }
    ExitCode::SUCCESS
}

/// `bench <fixtures-dir> <scenario> [args...]`: prints one JSON line.
pub fn bench_main(args: Vec<String>) -> ExitCode {
    let [dir, scenario @ ..] = args.as_slice() else {
        return fail("usage: bench <fixtures-dir> <scenario> [args...]");
    };
    let store = Store {
        root: PathBuf::from(dir),
    };
    match scenarios::run(scenario, &store) {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            println!("{}", json!({"scenario_error": message, "args": scenario}));
            ExitCode::from(1)
        }
    }
}

/// `driver <fixtures-dir> <results.jsonl> [filter]`.
pub fn driver_main(args: Vec<String>) -> ExitCode {
    let [dir, out, rest @ ..] = args.as_slice() else {
        return fail("usage: driver <fixtures-dir> <results.jsonl> [filter]");
    };
    let filter = rest.first().map(String::as_str);
    let store = Store {
        root: PathBuf::from(dir),
    };
    let bench = match std::env::current_exe() {
        Ok(path) => path.with_file_name(format!("bench{}", std::env::consts::EXE_SUFFIX)),
        Err(error) => return fail(&format!("cannot locate bench: {error}")),
    };
    let mut results = match OpenOptions::new().create(true).append(true).open(out) {
        Ok(file) => file,
        Err(error) => return fail(&format!("{out}: {error}")),
    };
    let with_libarchive = cfg!(feature = "libarchive");
    let listed = |name: &str| list_names(&store.path(name));
    let (damaged, rar, encrypted) = match (listed("damaged"), listed("rar"), listed("encrypted")) {
        (Ok(damaged), Ok(rar), Ok(encrypted)) => (damaged, rar, encrypted),
        (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
            return fail(&format!("cannot list fixtures: {error}"));
        }
    };
    let mut runs = matrix::plan(with_libarchive);
    runs.extend(matrix::damaged_plan(&damaged, with_libarchive));
    runs.extend(matrix::foreign_plan("rar", &rar, with_libarchive));
    runs.extend(matrix::foreign_plan(
        "encrypted",
        &encrypted,
        with_libarchive,
    ));
    let runs = select(runs, filter);
    let mut write = |value: &Value| -> std::io::Result<()> {
        writeln!(results, "{value}")?;
        results.sync_data()
    };
    if write(&json!({"event": "environment", "environment": environment::describe(&store.root), "planned_runs": runs.len()})).is_err() {
        return fail("cannot write results");
    }
    let mut failures = 0;
    for run in &runs {
        for repetition in 0..matrix::repeats(run) {
            let mut record = execute(&bench, &store.root, run, &mut write);
            record["repetition"] = json!(repetition);
            failures += usize::from(record["exit_code"] != json!(0));
            if write(&record).is_err() {
                return fail("cannot write results");
            }
        }
    }
    println!("{} runs, {failures} with a non-zero exit", runs.len());
    ExitCode::SUCCESS
}

/// The sorted file names in `dir`; a directory that does not exist is empty
/// (the RAR samples are optional), any other failure is an error.
fn list_names(dir: &Path) -> std::io::Result<Vec<String>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        names.push(name.into_string().map_err(|name| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{name:?} is not valid UTF-8"),
            )
        })?);
    }
    names.sort();
    Ok(names)
}

/// Keeps the invocations whose joined arguments contain any of the
/// comma-separated alternatives in `filter`.
pub fn select(runs: Vec<Invocation>, filter: Option<&str>) -> Vec<Invocation> {
    match filter {
        None => runs,
        Some(text) => runs
            .into_iter()
            .filter(|run| {
                let joined = run.join(" ");
                text.split(',').any(|part| joined.contains(part))
            })
            .collect(),
    }
}

/// The command that runs `bench` under an address-space limit.
pub fn child_command(bench: &Path, fixtures: &Path, run: &Invocation) -> Command {
    if cfg!(unix) {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!(
                "ulimit -v {CHILD_ADDRESS_SPACE_KIB} || {{ echo 'cannot set the address-space limit' >&2; exit 125; }}; exec \"$0\" \"$@\""
            ))
            .arg(bench)
            .arg(fixtures)
            .args(run);
        command
    } else {
        let mut command = Command::new(bench);
        command.arg(fixtures).args(run);
        command
    }
}

fn execute(
    bench: &Path,
    fixtures: &Path,
    run: &Invocation,
    write: &mut dyn FnMut(&Value) -> std::io::Result<()>,
) -> Value {
    let started = Instant::now();
    let mut command = child_command(bench, fixtures, run);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return json!({"event": "run", "args": run, "spawn_error": error.to_string()}),
    };
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let out_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let err_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let mut last_beat = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        if started.elapsed() > RUN_TIMEOUT {
            let _ = child.kill();
            timed_out = true;
            break child.wait().ok();
        }
        if last_beat.elapsed() >= HEARTBEAT {
            let _ = write(
                &json!({"event": "heartbeat", "running": run, "elapsed_s": started.elapsed().as_secs()}),
            );
            last_beat = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    let result: Option<Value> = stdout
        .lines()
        .last()
        .and_then(|line| serde_json::from_str(line).ok());
    let tail: String = stderr
        .chars()
        .rev()
        .take(400)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    json!({
        "event": "run",
        "args": run,
        "wall_s": started.elapsed().as_secs_f64(),
        "exit_code": status.and_then(|status| status.code()),
        "timed_out": timed_out,
        "loadavg_at_end": std::fs::read_to_string("/proc/loadavg").ok().map(|text| text.trim().to_owned()),
        "result": result,
        "stderr_tail": tail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::fixtures::manifest::testing::ScratchDir;

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    #[test]
    fn missing_or_bad_arguments_exit_with_status_two_without_panicking() {
        assert_eq!(fixtures_main(args(&[])), ExitCode::from(2));
        assert_eq!(fixtures_main(args(&["/tmp/x", "huge"])), ExitCode::from(2));
        assert_eq!(bench_main(args(&[])), ExitCode::from(2));
        assert_eq!(driver_main(args(&["only-one"])), ExitCode::from(2));
    }

    // Reads /proc for memory and CPU, which only Linux has.
    #[cfg(target_os = "linux")]
    #[test]
    fn tiny_fixtures_generate_and_the_bench_prints_a_scenario_result() {
        let dir = ScratchDir::new("cli");
        let root = dir.path().to_string_lossy().into_owned();
        assert_eq!(
            fixtures_main(args(&[&root, "tiny", "zip-10k", "damaged"])),
            ExitCode::SUCCESS
        );
        assert!(dir.path().join("zip-10k.manifest.json").exists());
        assert_eq!(
            fixtures_main(args(&[&root, "tiny", "no-such-fixture"])),
            ExitCode::from(2)
        );
        assert_eq!(
            bench_main(args(&[&root, "index", "own-zip", "zip-10k"])),
            ExitCode::SUCCESS
        );
        assert_eq!(
            bench_main(args(&[&root, "index", "own-zip", "nothing"])),
            ExitCode::from(1)
        );
    }

    #[test]
    fn the_driver_filter_selects_by_joined_arguments() {
        let runs = vec![
            vec![
                "index".to_owned(),
                "own-zip".to_owned(),
                "zip-10k".to_owned(),
            ],
            vec![
                "solid".to_owned(),
                "sevenz-rust2".to_owned(),
                "solid-1g".to_owned(),
            ],
        ];
        assert_eq!(select(runs.clone(), None).len(), 2);
        assert_eq!(select(runs.clone(), Some("solid")).len(), 1);
        assert_eq!(select(runs.clone(), Some("nothing")).len(), 0);
        assert_eq!(select(runs, Some("nothing,own-zip")).len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_child_runs_under_an_address_space_limit_and_its_result_is_recorded() {
        let dir = ScratchDir::new("cli-exec");
        let fixtures = dir.path().to_path_buf();
        let run = vec!["printf".to_owned(), "{\"ok\": true}".to_owned()];
        // `printf` stands in for the bench binary: it prints its first non-fixture argument.
        let mut lines = Vec::new();
        let record = execute(Path::new("/usr/bin/env"), &fixtures, &run, &mut |value| {
            lines.push(value.clone());
            Ok(())
        });
        assert_eq!(record["event"], "run");
        assert_eq!(record["timed_out"], false);
        assert!(record["exit_code"].is_number());
        let spawn_failure = execute(
            Path::new("/nonexistent/bench"),
            &fixtures,
            &run,
            &mut |_| Ok(()),
        );
        assert_eq!(spawn_failure["event"], "run");
        assert_ne!(spawn_failure["exit_code"], 0);
    }

    #[cfg(unix)]
    #[test]
    fn the_whole_driver_writes_an_environment_line_and_one_record_per_run() {
        let dir = ScratchDir::new("cli-driver");
        let root = dir.path().to_string_lossy().into_owned();
        assert_eq!(
            fixtures_main(args(&[&root, "tiny", "zip-10k"])),
            ExitCode::SUCCESS
        );
        let results = dir.path().join("results.jsonl");
        // The driver looks for `bench` beside the test executable; absent there
        // each run records a failed spawn or exit, which is still a record.
        let code = driver_main(args(&[
            &root,
            &results.to_string_lossy(),
            "index own-zip zip-10k",
        ]));
        assert_eq!(code, ExitCode::SUCCESS);
        let text = std::fs::read_to_string(&results).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["event"], "environment");
        assert_eq!(lines[0]["planned_runs"], 1);
        assert_eq!(lines[1]["event"], "run");
    }
}
