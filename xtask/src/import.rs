//! `import-dry-run`: stage a NeeView profile directory or backup and print
//! what an import would do. Nothing is written anywhere.

use std::io::Write;
use std::path::Path;

use lt_settings::neeview::paths::{Entry, PathMap, PathMapError, PathStyle, Probe};
use lt_settings::neeview::schema::Schema;
use lt_settings::neeview::source::{Profile, SourceError};
use lt_settings::neeview::{ImportError, StagedProfile, dry_run};

/// Usage line shown when the arguments do not parse.
pub const USAGE: &str = "import-dry-run <profile dir | backup.nvzip> [--map '<windows prefix>=<native path>']... [--probe]";

/// Why a dry run could not be produced.
#[derive(Debug, thiserror::Error)]
pub enum ImportCliError {
    /// The arguments do not match [`USAGE`].
    #[error("usage: {USAGE}")]
    Usage,
    /// A `--map` rule is unusable.
    #[error(transparent)]
    Map(#[from] PathMapError),
    /// The profile cannot be read.
    #[error(transparent)]
    Source(#[from] SourceError),
    /// A save file cannot be imported.
    #[error(transparent)]
    Import(#[from] ImportError),
    /// The report could not be written.
    #[error("cannot write the report: {0}")]
    Output(#[from] std::io::Error),
}

struct FileSystem;

impl Probe for FileSystem {
    fn find(&self, native: &str) -> Option<Entry> {
        let metadata = std::fs::metadata(native).ok()?;
        Some(if metadata.is_dir() {
            Entry::Directory
        } else {
            Entry::File
        })
    }
}

/// Runs a dry run and writes its report, followed by the outcome of applying
/// the plan twice to an empty staged profile.
pub fn run(arguments: &[String], out: &mut dyn Write) -> Result<(), ImportCliError> {
    let mut source = None;
    let mut map = PathMap::new(PathStyle::native());
    let mut probe = false;
    let mut remaining = arguments.iter();
    while let Some(argument) = remaining.next() {
        match argument.as_str() {
            "--map" => map.add_rule(remaining.next().ok_or(ImportCliError::Usage)?)?,
            "--probe" => probe = true,
            path if source.is_none() && !path.starts_with("--") => source = Some(path),
            _ => return Err(ImportCliError::Usage),
        }
    }
    let profile = Profile::open(Path::new(source.ok_or(ImportCliError::Usage)?))?;
    let plan = dry_run(
        &profile,
        Schema::neeview_46_3(),
        &map,
        probe.then_some(&FileSystem as &dyn Probe),
    )?;

    write!(out, "{}", plan.report)?;
    let mut staged = StagedProfile::default();
    let first = plan.apply(&mut staged);
    let second = plan.apply(&mut staged);
    writeln!(out, "Source fingerprint: {}", plan.fingerprint.0)?;
    for (kind, tally) in &first.library.tallies {
        writeln!(
            out,
            "First apply, {kind:?}: {} inserted, {} conflicts",
            tally.inserted, tally.conflicts
        )?;
    }
    writeln!(out, "Second apply changes nothing: {}", second.is_noop())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn arguments(list: &[&str]) -> Vec<String> {
        list.iter().map(|&argument| argument.to_owned()).collect()
    }

    fn profile() -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("History.json"),
            r#"{ "Format": "NeeView.History/46.3.0", "Items": [
                { "Path": "D:\\Manga\\a.zip", "LastAccessTime": "2026-08-01T10:00:00+09:00", "Page": "001.jpg", "Props": "IsWide" } ] }"#,
        )
        .unwrap();
        directory
    }

    #[test]
    fn prints_the_report_and_proves_the_second_apply_is_a_noop() {
        let profile = profile();
        let native = profile.path().join("library");
        fs::create_dir(&native).unwrap();
        fs::write(native.join("a.zip"), b"zip").unwrap();
        let rule = format!(r"D:\Manga={}", native.display());
        let mut out = Vec::new();
        run(
            &arguments(&[profile.path().to_str().unwrap(), "--map", &rule, "--probe"]),
            &mut out,
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        for line in [
            "  history entries: 1",
            "Unresolved Windows roots: 0",
            "Mapped but not found: 0",
            "First apply, Book: 1 inserted, 0 conflicts",
            "Second apply changes nothing: true",
        ] {
            assert!(text.contains(line), "missing {line:?} in:\n{text}");
        }
    }

    #[test]
    fn unmapped_roots_and_missing_files_show_in_the_report() {
        let profile = profile();
        let mut out = Vec::new();
        run(&arguments(&[profile.path().to_str().unwrap()]), &mut out).unwrap();
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains(r"  D:\ (locations: 1)")
        );

        let mut out = Vec::new();
        let rule = format!(r"D:\={}", profile.path().join("absent").display());
        run(
            &arguments(&["--probe", "--map", &rule, profile.path().to_str().unwrap()]),
            &mut out,
        )
        .unwrap();
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains("Mapped but not found: 1")
        );
    }

    #[test]
    fn bad_arguments_and_unreadable_sources_are_errors() {
        let profile = profile();
        let path = profile.path().to_str().unwrap();
        let mut out = Vec::new();
        assert!(matches!(
            run(&arguments(&[]), &mut out),
            Err(ImportCliError::Usage)
        ));
        assert!(matches!(
            run(&arguments(&[path, "--map"]), &mut out),
            Err(ImportCliError::Usage)
        ));
        assert!(matches!(
            run(&arguments(&[path, "extra"]), &mut out),
            Err(ImportCliError::Usage)
        ));
        assert!(matches!(
            run(&arguments(&[path, "--verbose"]), &mut out),
            Err(ImportCliError::Usage)
        ));
        assert!(matches!(
            run(&arguments(&[path, "--map", "nonsense"]), &mut out),
            Err(ImportCliError::Map(_))
        ));
        assert!(matches!(
            run(&arguments(&["/no/such/profile"]), &mut out),
            Err(ImportCliError::Source(_))
        ));

        fs::write(profile.path().join("History.json"), "{").unwrap();
        let error = run(&arguments(&[path]), &mut out).unwrap_err();
        assert!(matches!(error, ImportCliError::Import(_)));
        assert!(error.to_string().starts_with("History.json"));
        assert_eq!(ImportCliError::Usage.to_string(), format!("usage: {USAGE}"));
    }

    struct Closed;

    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_closed_output_is_reported() {
        let profile = profile();
        let error = run(&arguments(&[profile.path().to_str().unwrap()]), &mut Closed).unwrap_err();
        assert!(matches!(error, ImportCliError::Output(_)));
    }
}
