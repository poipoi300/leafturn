//! The list of scenario invocations the report is built from.

/// One bench invocation: scenario name followed by its arguments.
pub type Invocation = Vec<String>;

fn inv(parts: &[&str]) -> Invocation {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

/// Every invocation of the full measurement, grouped by what it answers.
///
/// `libarchive` entries appear only when `with_libarchive` is set.
pub fn plan(with_libarchive: bool) -> Vec<Invocation> {
    let mut runs = Vec::new();
    let zip_backends: Vec<&str> = ["own-zip", "zip-crate"]
        .into_iter()
        .chain(with_libarchive.then_some("libarchive-cp932"))
        .collect();
    let seven_backends: Vec<&str> = ["sevenz-rust2", "sevenz-rust2-mt"]
        .into_iter()
        .chain(with_libarchive.then_some("libarchive-cp932"))
        .collect();

    // Index time, resident memory and bytes read.
    for fixture in ["zip-10k", "zip-1m", "zip-4gib-offsets"] {
        for backend in &zip_backends {
            runs.push(inv(&["index", backend, fixture]));
        }
    }
    for fixture in [
        "solid-128m-jpeglike",
        "solid-1g",
        "solid-1g-blocks",
        "solid-1g-highratio",
        "solid-128m-noise",
    ] {
        for backend in &seven_backends {
            runs.push(inv(&["index", backend, fixture]));
        }
    }
    if with_libarchive {
        for fixture in ["zip-10k", "zip-1m"] {
            runs.push(inv(&["index", "libarchive-index", fixture]));
        }
    }
    runs.push(inv(&["first-rows", "zip-1m", "100"]));
    runs.push(inv(&["first-rows", "zip-10k", "100"]));

    // Random member latency and bytes per member.
    for backend in &zip_backends {
        runs.push(inv(&["random-member", backend, "zip-10k", "300"]));
    }
    for backend in ["own-zip", "zip-crate"] {
        runs.push(inv(&["random-member", backend, "zip-1m", "300"]));
    }

    // Solid access: ten nearby members against the farthest alone.
    for fixture in ["solid-1g", "solid-1g-blocks"] {
        for backend in &seven_backends {
            runs.push(inv(&["solid", backend, fixture, "250", "naive"]));
            runs.push(inv(&["solid", backend, fixture, "950"]));
        }
    }
    if with_libarchive {
        for fixture in ["solid-1g", "solid-1g-blocks"] {
            for depth in ["250", "950"] {
                runs.push(inv(&["solid", "libarchive-skip", fixture, depth]));
            }
        }
        runs.push(inv(&[
            "solid",
            "libarchive-skip",
            "solid-1g-highratio",
            "950",
        ]));
    }
    for backend in seven_backends
        .iter()
        .copied()
        .chain(["sevenz-rust2-t2"])
        .chain(with_libarchive.then_some("libarchive-skip"))
    {
        runs.push(inv(&["solid", backend, "solid-128m-jpeglike", "950"]));
    }
    for backend in ["sevenz-rust2-t2", "sevenz-rust2-t4"] {
        runs.push(inv(&["solid", backend, "solid-1g", "950"]));
        runs.push(inv(&["solid", backend, "solid-128m-noise", "950"]));
    }
    for backend in &seven_backends {
        runs.push(inv(&["solid", backend, "solid-1g-highratio", "950"]));
        runs.push(inv(&["solid", backend, "solid-128m-noise", "950", "naive"]));
    }

    // Cancellation and progress.
    let cancelling: Vec<&str> = ["sevenz-rust2"]
        .into_iter()
        .chain(with_libarchive.then_some("libarchive-cp932"))
        .chain(with_libarchive.then_some("libarchive-8k"))
        .chain(with_libarchive.then_some("libarchive-skip"))
        .collect();
    for backend in &cancelling {
        for (fixture, delay) in [
            ("solid-1g", "300"),
            ("solid-1g", "2500"),
            ("solid-1g-highratio", "40"),
        ] {
            for via in ["both", "source"] {
                runs.push(inv(&["cancel", backend, fixture, "950", delay, via]));
            }
        }
    }
    for backend in ["own-zip", "zip-crate"] {
        runs.push(inv(&[
            "cancel",
            backend,
            "zip-4gib-offsets",
            "0",
            "5",
            "source",
        ]));
    }

    // Members that lie beyond 4 GiB.
    for backend in &zip_backends {
        runs.push(inv(&["tail-members", backend, "zip-4gib-offsets", "3"]));
    }

    // Names, order and duplicates.
    for backend in &zip_backends {
        for fixture in [
            "names-sjis",
            "names-utf8",
            "names-mixed",
            "names-duplicates",
        ] {
            runs.push(inv(&["names", backend, fixture]));
        }
        runs.push(inv(&["directory-order", backend]));
    }
    if with_libarchive {
        for fixture in ["names-sjis", "names-mixed"] {
            runs.push(inv(&["names", "libarchive", fixture]));
        }
    }
    for backend in &seven_backends {
        for fixture in ["names-7z", "duplicates-7z"] {
            runs.push(inv(&["names", backend, fixture]));
        }
    }

    // Nested archives: a window over a stored member against a spool.
    for backend in ["sevenz-rust2"]
        .into_iter()
        .chain(with_libarchive.then_some("libarchive-cp932"))
    {
        runs.push(inv(&["nested", backend, "1", "window", "900"]));
        runs.push(inv(&["nested", backend, "1", "spool", "900"]));
        runs.push(inv(&["nested", backend, "1", "window", "30"]));
        runs.push(inv(&["nested", backend, "1", "spool", "30"]));
        runs.push(inv(&["nested", backend, "3", "spool", "900"]));
    }
    for backend in ["own-zip", "zip-crate"] {
        runs.push(inv(&["nested", backend, "2", "window", "900"]));
    }
    if with_libarchive {
        // A RAR 5 sample stored in a ZIP (made by scripts/make_extra_fixtures.py).
        for mode in ["window", "spool"] {
            runs.push(inv(&[
                "nested",
                "libarchive-cp932",
                "1",
                mode,
                "500",
                "nested-rar.zip",
            ]));
        }
    }

    // Natural sort of every name.
    runs.push(inv(&["sort", "zip-10k"]));
    runs.push(inv(&["sort", "zip-1m"]));
    runs.push(inv(&["corpus"]));
    runs
}

/// Foreign archives (the RAR samples, encrypted archives) read by every
/// backend that might try, chosen by extension. `dir` is the directory under
/// the fixtures root that holds `files`.
pub fn foreign_plan(dir: &str, files: &[String], with_libarchive: bool) -> Vec<Invocation> {
    let mut runs = Vec::new();
    for file in files {
        let backends: &[&str] = if file.ends_with(".rar") {
            &["sevenz-rust2", "zip-crate"]
        } else if file.ends_with(".zip") {
            &["own-zip", "zip-crate"]
        } else if file.ends_with(".7z") {
            &["sevenz-rust2"]
        } else {
            continue;
        };
        let path = format!("{dir}/{file}");
        for backend in backends
            .iter()
            .copied()
            .chain(with_libarchive.then_some("libarchive-cp932"))
        {
            runs.push(inv(&["archive", backend, &path]));
        }
    }
    runs
}

/// How many times the driver repeats an invocation: cheap scenarios run
/// several times so that the report can show a median and a spread, solid
/// extractions run once because each is itself a repeated measurement.
pub fn repeats(run: &Invocation) -> usize {
    match run.first().map(String::as_str) {
        Some("index" | "first-rows" | "names" | "directory-order") => 5,
        Some("cancel" | "nested") => 3,
        _ => 1,
    }
}

/// The damaged-archive invocations for the files present in `damaged_files`.
pub fn damaged_plan(damaged_files: &[String], with_libarchive: bool) -> Vec<Invocation> {
    let mut runs = Vec::new();
    for file in damaged_files {
        let backends: Vec<&str> = if file.ends_with(".zip") {
            vec!["own-zip", "zip-crate"]
        } else if file.ends_with(".7z") {
            vec!["sevenz-rust2"]
        } else {
            continue;
        };
        for backend in backends
            .into_iter()
            .chain(with_libarchive.then_some("libarchive-cp932"))
        {
            runs.push(inv(&["damaged", backend, file]));
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::catalog::{IDS, file_name};
    use crate::registry;

    #[test]
    fn every_planned_backend_and_fixture_exists() {
        for with in [false, true] {
            for run in plan(with) {
                let scenario = run[0].as_str();
                let backend = match scenario {
                    "first-rows" | "sort" | "corpus" => None,
                    _ => Some(run[1].as_str()),
                };
                if let Some(backend) = backend {
                    if backend.starts_with("libarchive") {
                        assert!(with, "{run:?}");
                    } else {
                        assert!(registry::ids().contains(&backend), "{run:?}");
                    }
                }
                for part in &run[1..] {
                    if part.contains('-')
                        && file_name(part).is_none()
                        && !part.starts_with("sevenz")
                        && !part.starts_with("libarchive")
                        && !part.ends_with("zip")
                        && !part.starts_with("own")
                    {
                        // Options such as `zip-crate` are backends; anything else with a dash must be a fixture.
                        assert!(
                            ["zip-crate", "own-zip"].contains(&part.as_str()),
                            "{run:?}: {part}"
                        );
                    }
                }
                assert!(
                    [
                        "index",
                        "first-rows",
                        "random-member",
                        "solid",
                        "cancel",
                        "names",
                        "directory-order",
                        "nested",
                        "sort",
                        "corpus",
                        "tail-members"
                    ]
                    .contains(&scenario),
                    "{run:?}"
                );
            }
        }
        assert!(IDS.contains(&"solid-1g"));
    }

    #[test]
    fn the_libarchive_runs_are_only_planned_when_enabled() {
        let without = plan(false);
        let with = plan(true);
        assert!(
            without
                .iter()
                .all(|run| !run.iter().any(|part| part.starts_with("libarchive")))
        );
        assert!(with.len() > without.len());
    }

    #[test]
    fn a_zip_holding_a_rar_is_read_through_libarchive_by_window_and_by_spool() {
        let rar_rows = |with| {
            plan(with)
                .into_iter()
                .filter(|run| run.last().map(String::as_str) == Some("nested-rar.zip"))
                .map(|run| run[3].clone())
                .collect::<Vec<_>>()
        };
        assert!(rar_rows(false).is_empty());
        assert_eq!(rar_rows(true), ["window", "spool"]);
    }

    #[test]
    fn cheap_scenarios_repeat_and_expensive_ones_run_once() {
        let repeats_of =
            |parts: &[&str]| repeats(&parts.iter().map(|part| (*part).to_owned()).collect());
        assert_eq!(repeats_of(&["index", "own-zip", "zip-10k"]), 5);
        assert_eq!(repeats_of(&["cancel", "sevenz-rust2", "solid-1g"]), 3);
        assert_eq!(repeats_of(&["solid", "sevenz-rust2", "solid-1g"]), 1);
        assert_eq!(repeats(&Vec::new()), 1);
    }

    #[test]
    fn foreign_archives_are_offered_to_every_reader_that_might_open_them() {
        let files = vec!["a.rar".to_owned(), "rar-samples.manifest.json".to_owned()];
        assert_eq!(foreign_plan("rar", &files, false).len(), 2);
        let with = foreign_plan("rar", &files, true);
        assert_eq!(with.len(), 3);
        assert!(
            with.iter()
                .all(|run| run[0] == "archive" && run[2] == "rar/a.rar")
        );
    }

    #[test]
    fn damaged_files_are_paired_with_backends_by_extension() {
        let files = vec![
            "eocd-cut.zip".to_owned(),
            "tail-cut.7z".to_owned(),
            "healthy.txt".to_owned(),
        ];
        let runs = damaged_plan(&files, false);
        assert_eq!(runs.len(), 3);
        assert!(
            runs.iter()
                .any(|run| run[1] == "sevenz-rust2" && run[2] == "tail-cut.7z")
        );
        assert_eq!(damaged_plan(&files, true).len(), 5);
    }
}
