//! `plugin`: what a third-party plugin author runs. `validate` and
//! `conformance` check a plugin directory the way Leafturn would,
//! `componentize` wraps a `wasm32-unknown-unknown` build as an `lt:format`
//! component, and `sync-wit` refreshes the copy of the WIT the SDK ships.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::Path;

use lt_format_host::plugins::{
    Fixture, KeyOrigin, PayloadHash, TrustError, TrustStore, conform, validate,
};
use lt_format_host::wasm::{LoadError, WasmRuntime};

/// Usage lines shown when the arguments do not parse.
pub const USAGE: &str = "plugin validate <dir> [--key <minisign.pub>]...
       plugin conformance <dir> <sample>[=<frame sha256>]...
       plugin componentize <core.wasm> <component.wasm>
       plugin sync-wit";

/// The WIT package Leafturn hosts.
const WIT: &str = "wit/lt-format@1";
/// The SDK's copy of it.
const SDK_WIT: &str = "sdk/wit/lt-format@1";

/// Why a plugin task did not complete.
#[derive(Debug, thiserror::Error)]
pub enum PluginCliError {
    /// The arguments do not match [`USAGE`].
    #[error("usage: {USAGE}")]
    Usage,
    /// A file could not be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// A `--key` file holds no usable key.
    #[error("--key {path}: {source}")]
    Key {
        /// The file.
        path: String,
        /// Why the key is refused.
        source: TrustError,
    },
    /// Wasmtime could not start.
    #[error("cannot start Wasmtime: {0}")]
    Runtime(#[from] LoadError),
    /// A core module could not be wrapped as a component.
    #[error("{path} does not componentize: {message}")]
    Componentize {
        /// The core module.
        path: String,
        /// What `wit-component` reported.
        message: String,
    },
    /// The conformance runner could not start the plugin.
    #[error("the plugin did not start: {0}")]
    Start(String),
    /// The validator found problems that keep the plugin disabled.
    #[error("{0} problem(s) keep the plugin from being enabled")]
    Invalid(usize),
    /// Conformance checks failed.
    #[error("{0} conformance check(s) failed")]
    Nonconforming(usize),
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> PluginCliError + '_ {
    move |source| PluginCliError::Io {
        path: path.display().to_string(),
        source,
    }
}

fn line(out: &mut dyn Write, text: impl std::fmt::Display) -> Result<(), PluginCliError> {
    writeln!(out, "{text}").map_err(io(Path::new("<output>")))
}

/// Runs the plugin task named by `arguments`, against the workspace at
/// `root` for `sync-wit`, reporting to `out`. Other paths are taken as
/// given.
///
/// # Errors
///
/// [`PluginCliError`] when the task cannot run or what it checks fails.
pub fn run(arguments: &[String], root: &Path, out: &mut dyn Write) -> Result<(), PluginCliError> {
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["validate", dir, options @ ..] => validate_dir(Path::new(dir), options, out),
        ["conformance", dir, samples @ ..] if !samples.is_empty() => {
            conformance(Path::new(dir), samples, out)
        }
        ["componentize", core, component] => {
            componentize(Path::new(core), Path::new(component), out)
        }
        ["sync-wit"] => sync_wit(root, out),
        _ => Err(PluginCliError::Usage),
    }
}

/// Trusts each `--key` file, named after the file.
fn trust(options: &[&str]) -> Result<TrustStore, PluginCliError> {
    let mut trust = TrustStore::default();
    let mut options = options.iter();
    while let Some(option) = options.next() {
        let (&"--key", Some(path)) = (option, options.next()) else {
            return Err(PluginCliError::Usage);
        };
        let file = Path::new(path);
        let text = fs::read_to_string(file).map_err(io(file))?;
        let name: String = file
            .file_name()
            .unwrap_or(file.as_os_str())
            .to_string_lossy()
            .chars()
            .take(64)
            .collect();
        trust
            .add(&name, &text, KeyOrigin::Pinned)
            .map_err(|source| PluginCliError::Key {
                path: (*path).to_owned(),
                source,
            })?;
    }
    Ok(trust)
}

fn validate_dir(dir: &Path, options: &[&str], out: &mut dyn Write) -> Result<(), PluginCliError> {
    let trust = trust(options)?;
    let runtime = WasmRuntime::new(None)?;
    let report = validate(dir, &trust, &runtime);
    for note in &report.notes {
        line(out, note)?;
    }
    for warning in &report.warnings {
        line(out, format_args!("warning: {warning}"))?;
    }
    for error in &report.errors {
        line(out, format_args!("error: {error}"))?;
    }
    if report.passed() {
        line(out, "passed")
    } else {
        Err(PluginCliError::Invalid(report.errors.len()))
    }
}

/// Reads `<path>[=<frame sha256>]`. The suffix counts as a hash only when
/// it is 64 hexadecimal digits, so any other `=` stays part of the path.
fn sample(argument: &str) -> Result<Fixture, PluginCliError> {
    let pinned = argument
        .rsplit_once('=')
        .and_then(|(path, hash)| Some((path, *PayloadHash::parse(hash)?.bytes())));
    let (path, expected) = pinned.map_or((argument, None), |(path, hash)| (path, Some(hash)));
    let path = Path::new(path);
    let bytes = fs::read(path).map_err(io(path))?;
    Ok(Fixture {
        name: path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned(),
        bytes,
        expected,
    })
}

fn conformance(dir: &Path, samples: &[&str], out: &mut dyn Write) -> Result<(), PluginCliError> {
    let fixtures = samples
        .iter()
        .map(|argument| sample(argument))
        .collect::<Result<Vec<_>, _>>()?;
    let report = conform(dir, &fixtures, WasmRuntime::new(None)?).map_err(PluginCliError::Start)?;
    let mut failed = 0;
    for outcome in &report.outcomes {
        match &outcome.result {
            Ok(found) => line(out, format_args!("ok    {}: {found}", outcome.check))?,
            Err(why) => {
                failed += 1;
                line(out, format_args!("FAIL  {}: {why}", outcome.check))?;
            }
        }
    }
    if failed == 0 {
        Ok(())
    } else {
        Err(PluginCliError::Nonconforming(failed))
    }
}

/// Wraps a core module as a component, as `wasm-tools component new` does,
/// and prints the hash to pin in `plugin.sha256`.
fn componentize(core: &Path, component: &Path, out: &mut dyn Write) -> Result<(), PluginCliError> {
    let module = fs::read(core).map_err(io(core))?;
    let encoded = wit_component::ComponentEncoder::default()
        .module(&module)
        .and_then(|encoder| encoder.validate(true).encode())
        .map_err(|error| PluginCliError::Componentize {
            path: core.display().to_string(),
            message: format!("{error:#}"),
        })?;
    fs::write(component, &encoded).map_err(io(component))?;
    line(
        out,
        format_args!(
            "wrote {}: {} bytes, SHA-256 {}",
            component.display(),
            encoded.len(),
            PayloadHash::of(&encoded)
        ),
    )
}

/// The names of the `.wit` files in `dir`.
fn wit_files(dir: &Path) -> Result<Vec<OsString>, PluginCliError> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).map_err(io(dir))? {
        let path = entry.map_err(io(dir))?.path();
        if path.extension().is_some_and(|extension| extension == "wit")
            && let Some(name) = path.file_name()
        {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

/// Makes the SDK's WIT package an exact copy of the hosted one. A stale
/// file would stay part of the package `wit-bindgen` reads, so it goes.
fn sync_wit(root: &Path, out: &mut dyn Write) -> Result<(), PluginCliError> {
    let source = root.join(WIT);
    let target = root.join(SDK_WIT);
    let names = wit_files(&source)?;
    fs::create_dir_all(&target).map_err(io(&target))?;
    for name in &names {
        let (from, to) = (source.join(name), target.join(name));
        let text = fs::read(&from).map_err(io(&from))?;
        fs::write(&to, text).map_err(io(&to))?;
    }
    for stale in wit_files(&target)? {
        if !names.contains(&stale) {
            let path = target.join(stale);
            fs::remove_file(&path).map_err(io(&path))?;
        }
    }
    line(
        out,
        format_args!("copied {} file(s) from {WIT} to {SDK_WIT}", names.len()),
    )
}

#[cfg(test)]
mod tests;
