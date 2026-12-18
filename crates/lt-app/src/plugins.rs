//! Third-party format plugins in the reader (RFC 176).
//!
//! A launch with a profile finds the plugins in its directories without
//! running anything. Only the program that will run, once it holds the
//! profile lock, starts the plugins the user approved, each exactly once:
//! every registry the reader builds shares those instances. `lt-app
//! plugins` shows a plugin's payload hash and request and enables exactly
//! what it showed.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command, value_parser};
use lt_format_api::{FormatProvider as _, MediaClass, ProviderInfo};
use lt_format_host::plugins::{
    Activation, Grant, Loader, ManagerConfig, PluginKind, PluginManager, PluginStatus, Roots,
    RunningPlugins, Store, TrustStore, WorkerBound, WorkerProbeError, printable, system_root,
};
use lt_format_host::registry::Registry;
use lt_format_host::wasm::WasmRuntime;
use lt_platform::profile::{Environment, Profile, ProfileMode};
use lt_settings::neeview::apply::ProfileTarget;

use crate::import::{profile_target, session_lock};

mod index;

pub(crate) use index::Catalog;
use index::IndexFetch;

/// Where one profile keeps its plugins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PluginPaths {
    /// The plugin directory the user drops plugins into.
    plugins: PathBuf,
    /// Whether that directory is the portable one beside the program.
    portable: bool,
    /// The approved-payload store.
    store: PathBuf,
    /// `plugins.toml`, beside the other config files.
    state: PathBuf,
}

impl PluginPaths {
    /// The plugin files of the profile in `target`. A portable profile keeps
    /// them beside the program and searches no user directory.
    pub(crate) fn new(target: &ProfileTarget, portable: bool) -> Self {
        Self {
            plugins: target.data_dir.join("plugins"),
            portable,
            store: target.data_dir.join("plugin-store"),
            state: target.config_dir.join("plugins.toml"),
        }
    }

    /// The plugin files of the profile the reader runs with.
    pub(crate) fn of(profile: &Profile) -> Self {
        Self::new(
            &profile_target(profile),
            profile.mode() == ProfileMode::Portable,
        )
    }

    /// The directories searched, in RFC 176 order: each `--plugin-dir`, the
    /// profile's own directory and the read-only system directory.
    fn roots(&self, command_line: &[PathBuf]) -> Roots {
        let own = Some(self.plugins.clone());
        let (portable, user) = if self.portable {
            (own, None)
        } else {
            (None, own)
        };
        Roots::new(command_line.iter().cloned(), portable, user, system_root())
    }

    /// Opens the plugin manager, trusting the `bundled` keys. It reads
    /// `plugins.toml` and the plugin directories and starts nothing.
    fn open(
        &self,
        command_line: &[PathBuf],
        bundled: &TrustStore,
    ) -> Result<PluginManager, String> {
        let config = ManagerConfig {
            state_path: Some(self.state.clone()),
            bundled_keys: bundled.clone(),
            builtins: builtins(),
            ..ManagerConfig::new(self.roots(command_line), Store::new(&self.store))
        }
        .with_native();
        PluginManager::open(config).map_err(|error| error.to_string())
    }
}

/// The still-image providers compiled into the reader, which the manager
/// lists and whose IDs no plugin may take.
fn builtins() -> Vec<ProviderInfo> {
    vec![
        lt_png::PngProvider::reader().info().clone(),
        lt_image::ImageProvider::reader().info().clone(),
        lt_image::SvgProvider::default().info().clone(),
        lt_image::AnimatedProvider::default().info().clone(),
    ]
}

/// Whether the reader runs plugins with `grant`: it adds plugins only to its
/// still-image registries (#333), so a plugin that may claim anything else
/// is not started.
fn serves_stills(grant: &Grant) -> bool {
    grant.media() == [MediaClass::Still]
}

/// `--plugin-dir` values, absolute against the current directory.
pub(crate) fn command_line_dirs(args: &ArgMatches) -> Vec<PathBuf> {
    args.get_many::<PathBuf>("plugin-dir")
        .into_iter()
        .flatten()
        .map(|dir| std::path::absolute(dir).unwrap_or_else(|_| dir.clone()))
        .collect()
}

/// The `--plugin-dir` option, for the reader and for `lt-app plugins`.
pub(crate) fn plugin_dir_arg() -> Arg {
    Arg::new("plugin-dir")
        .long("plugin-dir")
        .value_name("DIR")
        .action(ArgAction::Append)
        .value_parser(value_parser!(PathBuf))
        .help(
            "Also look for plugins in DIR, or treat DIR as one plugin; may be given more than once",
        )
}

/// The confined Wasm worker, installed beside the reader.
const WASM_WORKER: &str = "lt-wasm-worker";

/// How the reader starts its Wasm plugins.
enum WasmStart {
    /// Now, with this loader.
    Now(Loader),
    /// Not yet: the probe of the confined worker `helper` got no answer,
    /// for `reason`. The worker is asked again in the background, and Wasm
    /// plugins start in it if it answers; until then none runs.
    Held { helper: PathBuf, reason: String },
}

/// What starts the reader's Wasm plugins: the confined worker `helper` when
/// `probe` finds the system can run it, and the reader's own Wasm engine
/// from `runtime` only when the system answers that it cannot, saying why
/// on standard error. The banner names each unsigned plugin that runs
/// inside the reader. A probe that gets no answer holds Wasm plugins for
/// the worker (#387). The choice is the system's alone: a plugin whose
/// worker fails to start does not run.
fn wasm_loader(
    helper: Result<PathBuf, String>,
    probe: impl FnOnce(&Path) -> Result<WorkerBound, WorkerProbeError>,
    runtime: impl FnOnce() -> Result<Arc<WasmRuntime>, String>,
) -> Result<WasmStart, String> {
    let reason = match helper {
        Ok(helper) => match probe(&helper) {
            Ok(bound) => {
                return Ok(WasmStart::Now(
                    Loader::new().with_wasm_worker(helper, bound),
                ));
            }
            Err(WorkerProbeError::NoAnswer(reason)) => {
                return Ok(WasmStart::Held { helper, reason });
            }
            Err(WorkerProbeError::Unavailable(reason)) => reason,
        },
        Err(reason) => reason,
    };
    eprintln!(
        "Wasm plugins run inside Leafturn, not in a confined worker — {}",
        printable(&reason)
    );
    runtime().map(|runtime| WasmStart::Now(Loader::new().with_wasm(runtime)))
}

/// The pauses before each new probe of a worker that did not answer: with
/// the probes, under three minutes in all, long enough for a user manager
/// slow to answer at login or on a loaded machine.
const ASK_AGAIN_AFTER: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(8),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// How long each new probe waits for an answer. It is off the reader's
/// startup, so it can wait longer than the first.
const ASK_AGAIN_WITHIN: Duration = Duration::from_secs(15);

/// Asks the confined worker `helper` again with `probe`, after each pause
/// of [`ASK_AGAIN_AFTER`] taken with `pause`, until the system answers or
/// the tries run out.
///
/// # Errors
///
/// The system's answer that the worker cannot run, or the last probe's
/// reason when none answered.
fn ask_again(
    helper: &Path,
    mut probe: impl FnMut(&Path, Duration) -> Result<WorkerBound, WorkerProbeError>,
    mut pause: impl FnMut(Duration),
) -> Result<WorkerBound, WorkerProbeError> {
    let mut unanswered = WorkerProbeError::NoAnswer(String::new());
    for delay in ASK_AGAIN_AFTER {
        pause(delay);
        match probe(helper, ASK_AGAIN_WITHIN) {
            Err(error @ WorkerProbeError::NoAnswer(_)) => unanswered = error,
            answer => return answer,
        }
    }
    Err(unanswered)
}

/// What the banner says while Wasm plugins wait for the confined worker.
const HELD: &str = "Wasm plugins are off until the confined worker answers";

/// The plugins of one program: what discovery found, then, once the
/// program holds its profile, the plugins it started. Cloning shares them.
///
/// Each value is one fixed set of plugins, so a registry and the cache key
/// of what it decodes always agree. Wasm plugins held for the confined
/// worker start later in a new set, which [`Self::current`] returns.
#[derive(Clone, Default)]
pub(crate) struct AppPlugins(Arc<Plugins>);

#[derive(Default)]
struct Plugins {
    /// The manager, or why it did not open, until the plugins start.
    found: Option<Result<Arc<PluginManager>, String>>,
    /// The extensions active plugins list: before they start, those a book
    /// named on the command line may have; once started, those of the
    /// plugins that did.
    extensions: Vec<String>,
    running: RunningPlugins,
    fingerprint: String,
    /// Why some plugins do not run, for the banner.
    notice: Option<&'static str>,
    /// While Wasm plugins wait for the confined worker, what replaces these.
    held: Option<Held>,
    /// What the reader's unattended fetch of the plugin index needs.
    index: IndexFetch,
}

/// The plugins that replace a set holding its Wasm plugins for the
/// confined worker.
struct Held {
    /// The plugins once the held Wasm plugins started, or the reader gave
    /// up on the worker.
    later: OnceLock<AppPlugins>,
    /// Closed once `later` is set.
    settled: async_channel::Receiver<()>,
}

/// Publishes what replaces `plugins` as it drops, and then closes their
/// channel: the answer it was given, or, if the thread asking the worker
/// panicked or never started, that Wasm plugins are off for the session.
struct Settle {
    plugins: AppPlugins,
    answer: Option<AppPlugins>,
    _settle: async_channel::Sender<()>,
}

impl Settle {
    /// Publishes `answer` and closes the channel.
    fn publish(mut self, answer: AppPlugins) {
        self.answer = Some(answer);
    }
}

impl Drop for Settle {
    fn drop(&mut self) {
        let later = self.answer.take().unwrap_or_else(|| {
            let error = WorkerProbeError::NoAnswer("asking the worker again failed".into());
            off_for_session(&self.plugins.0, &error)
        });
        let held = (self.plugins.0.held.as_ref()).expect("a Settle is made only for held plugins");
        // Only this guard sets it.
        let _ = held.later.set(later);
    }
}

impl Plugins {
    /// The plugins `running` started, with `notice` on the banner and the
    /// `index` state of the set they start from or replace.
    fn started(running: RunningPlugins, notice: Option<&'static str>, index: IndexFetch) -> Self {
        Self {
            extensions: running
                .plugins()
                .iter()
                .flat_map(|started| started.provider.info().extensions.iter().cloned())
                .collect(),
            fingerprint: running.fingerprint(),
            running,
            notice,
            index,
            ..Self::default()
        }
    }
}

impl AppPlugins {
    /// Finds the plugins of `paths`, without starting any. Without a
    /// profile there is no approval to honour, and nothing is found.
    pub(crate) fn discover(paths: Option<&PluginPaths>, command_line: &[PathBuf]) -> Self {
        let Some(paths) = paths else {
            if !command_line.is_empty() {
                eprintln!(
                    "--plugin-dir needs a Leafturn profile, and --settings and --library name files outside it, so no plugin runs."
                );
            }
            return Self::default();
        };
        let found = paths
            .open(command_line, Catalog::official().keys())
            .map(Arc::new);
        let extensions = found
            .as_ref()
            .map(|manager| {
                manager
                    .statuses()
                    .iter()
                    .filter(|status| {
                        status.plugin.is_some()
                            && manager
                                .active_grant(&status.id)
                                .is_some_and(|grant| serves_stills(&grant))
                    })
                    .flat_map(|status| status.extensions.iter().cloned())
                    .collect()
            })
            .unwrap_or_default();
        Self(Arc::new(Plugins {
            found: Some(found),
            extensions,
            index: IndexFetch {
                paths: Some(paths.clone()),
                due: false,
            },
            ..Plugins::default()
        }))
    }

    /// Starts the approved plugins discovery found, once, and reports on
    /// standard error what did not start. A manager that did not open starts
    /// nothing and leaves `plugins.toml` as it is.
    #[must_use]
    pub(crate) fn start(self) -> Self {
        self.start_beside(std::env::current_exe())
    }

    /// [`Self::start`] for the reader `program`, whose confined Wasm worker
    /// is installed beside it.
    fn start_beside(self, program: io::Result<PathBuf>) -> Self {
        self.start_with(
            |wasm| {
                if !wasm {
                    return Ok(WasmStart::Now(Loader::new()));
                }
                let helper = program
                    .map(|program| program.with_file_name(WASM_WORKER))
                    .map_err(|error| error.to_string());
                wasm_loader(helper, Loader::probe_wasm_worker, || {
                    WasmRuntime::new(None).map_err(|error| error.to_string())
                })
            },
            |helper| ask_again(helper, Loader::probe_wasm_worker_within, std::thread::sleep),
        )
    }

    /// Starts the plugins with what `loader` chooses for Wasm plugins.
    /// Wasm plugins it holds start in the background once `reprobe` finds
    /// the confined worker can run them.
    fn start_with(
        self,
        loader: impl FnOnce(bool) -> Result<WasmStart, String>,
        reprobe: impl FnOnce(&Path) -> Result<WorkerBound, WorkerProbeError> + Send + 'static,
    ) -> Self {
        let Some(found) = &self.0.found else {
            return self;
        };
        let manager = match found {
            Ok(manager) => Arc::clone(manager),
            Err(error) => {
                eprintln!("Plugins are off — {}", for_terminal(&error.to_string()));
                return Self::default();
            }
        };
        // A Wasm engine only for a Wasm plugin the reader will start.
        let wasm = manager.statuses().iter().any(|status| {
            status.is_active()
                && manager
                    .active_grant(&status.id)
                    .is_some_and(|grant| serves_stills(&grant))
                && manager
                    .approval(&status.id)
                    .is_some_and(|approval| approval.kind == PluginKind::Wasm)
        });
        let stills = |_: PluginKind, grant: &Grant| serves_stills(grant);
        let (running, failures, held) = match loader(wasm) {
            Ok(WasmStart::Now(loader)) => {
                let (running, failures) = manager.start_active(&loader, stills);
                (running, failures, None)
            }
            Ok(WasmStart::Held { helper, reason }) => {
                eprintln!("{HELD} — {}", printable(&reason));
                let (running, failures) = manager.start_active(&Loader::new(), |kind, grant| {
                    kind != PluginKind::Wasm && serves_stills(grant)
                });
                (running, failures, Some(helper))
            }
            Err(error) => {
                eprintln!("Wasm plugins cannot run — {error}");
                let (running, failures) = manager.start_active(&Loader::new(), stills);
                (running, failures, None)
            }
        };
        report(failures);
        let index = IndexFetch {
            paths: self.0.index.paths.clone(),
            due: manager.index_due(SystemTime::now()),
        };
        let Some(helper) = held else {
            return Self(Arc::new(Plugins::started(running, None, index)));
        };
        let (settle, settled) = async_channel::bounded(1);
        let started = Self(Arc::new(Plugins {
            held: Some(Held {
                later: OnceLock::new(),
                settled,
            }),
            ..Plugins::started(running, Some(HELD), index)
        }));
        let settle = Settle {
            plugins: started.clone(),
            answer: None,
            _settle: settle,
        };
        let asking = std::thread::Builder::new()
            .name("lt-wasm-probe".into())
            .spawn(move || {
                let held = &settle.plugins.0;
                let answer = match reprobe(&helper) {
                    Ok(bound) => started_in_worker(&manager, held, helper, bound),
                    Err(error) => off_for_session(held, &error),
                };
                settle.publish(answer);
            });
        if let Err(error) = asking {
            eprintln!("The confined worker cannot be asked again — {error}");
        }
        started
    }

    /// The latest plugins: these, or those that replaced them once the
    /// confined worker answered or the reader gave up on it.
    pub(crate) fn current(&self) -> Self {
        self.0
            .held
            .as_ref()
            .and_then(|held| held.later.get())
            .unwrap_or(self)
            .clone()
    }

    /// Closes once [`Self::current`] changes, while Wasm plugins wait for
    /// the confined worker.
    pub(crate) fn settled(&self) -> Option<async_channel::Receiver<()>> {
        self.0.held.as_ref().map(|held| held.settled.clone())
    }

    /// Adds the started plugins to `registry`, after its built-in
    /// providers. A plugin that panicked in an earlier call is left out; its
    /// panic was reported when it happened.
    pub(crate) fn register_into(&self, registry: &mut Registry) {
        // Registries are built per page, so a refusal is not reported here:
        // the manager keeps built-in IDs from plugins, and a panic was
        // reported when it happened.
        let _ = self.0.running.register_into(registry);
    }

    /// Whether an active plugin lists `path`'s extension.
    pub(crate) fn lists(&self, path: &Path) -> bool {
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                self.0
                    .extensions
                    .iter()
                    .any(|listed| listed.eq_ignore_ascii_case(extension))
            })
    }

    /// The started plugins and their payload hashes, for decode cache keys.
    pub(crate) fn fingerprint(&self) -> &str {
        &self.0.fingerprint
    }

    /// What the reader's banner says while unsigned plugins run, after why
    /// Wasm plugins do not, if they do not.
    pub(crate) fn banner(&self) -> Option<String> {
        banner_text(self.0.notice, self.0.running.banner())
    }
}

/// The banner: `notice`, why some plugins do not run, then `running`, what
/// the running plugins' banner says.
fn banner_text(notice: Option<&str>, running: Option<String>) -> Option<String> {
    match (notice, running) {
        (Some(notice), Some(running)) => Some(format!("{notice}. {running}")),
        (Some(notice), None) => Some(notice.to_owned()),
        (None, running) => running,
    }
}

/// The plugins once the confined worker `helper` answered that it can run
/// Wasm plugins held by `bound`, replacing the `held` set a reader ran
/// while it held them: those plugins and the Wasm plugins `manager` starts
/// in the worker.
fn started_in_worker(
    manager: &PluginManager,
    held: &Plugins,
    helper: PathBuf,
    bound: WorkerBound,
) -> AppPlugins {
    eprintln!("The confined worker answered; Wasm plugins start in it");
    let loader = Loader::new().with_wasm_worker(helper, bound);
    let (wasm, failures) = manager.start_active(&loader, |kind, grant| {
        kind == PluginKind::Wasm && serves_stills(grant)
    });
    report(failures);
    AppPlugins(Arc::new(Plugins::started(
        held.running.clone().merged(wasm),
        None,
        held.index.clone(),
    )))
}

/// The plugins once the reader gave up on the confined worker for `error`,
/// replacing the `held` set a reader ran while it held its Wasm plugins:
/// those plugins alone. Wasm plugins never run in the reader once a probe got no
/// answer, since a refusal after that can still be about timing.
fn off_for_session(held: &Plugins, error: &WorkerProbeError) -> AppPlugins {
    let notice = if error.is_definite() {
        "Wasm plugins are off for this session: the confined worker cannot run"
    } else {
        "Wasm plugins are off for this session: the confined worker did not answer"
    };
    eprintln!("{notice} — {}", printable(&error.to_string()));
    AppPlugins(Arc::new(Plugins::started(
        held.running.clone(),
        Some(notice),
        held.index.clone(),
    )))
}

/// Reports each plugin that did not start on standard error, one line each:
/// the error can carry the plugin's own text.
fn report(failures: Vec<(String, lt_format_host::plugins::PluginError)>) {
    for (id, error) in failures {
        eprintln!(
            "Plugin {id} did not start — {}",
            printable(&error.to_string())
        );
    }
}

/// The still-image providers each registry gets: the built-ins, SVG when the
/// settings allow it, and the plugins the program started.
#[derive(Clone)]
pub(crate) struct StillProviders {
    pub svg: bool,
    pub plugins: AppPlugins,
}

impl StillProviders {
    /// The built-in providers alone.
    #[cfg(test)]
    pub(crate) fn builtin(svg: bool) -> Self {
        Self {
            svg,
            plugins: AppPlugins::default(),
        }
    }
}

/// `lt-app plugins`: review, enable and turn off plugins without the reader.
pub(crate) fn command() -> Command {
    let id = || Arg::new("id").value_name("ID").required(true);
    Command::new("plugins")
        .about("Review and enable a Leafturn profile's plugins without opening the reader")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .arg(
            Arg::new("profile")
                .long("profile")
                .value_name("DIR")
                .value_parser(value_parser!(PathBuf))
                .help("Use the profile in DIR"),
        )
        .arg(flag("native", "Use the native profile"))
        .arg(flag("portable", "Use the profile beside the executable"))
        .group(
            ArgGroup::new("target")
                .args(["profile", "native", "portable"])
                .required(true),
        )
        .arg(plugin_dir_arg())
        .subcommand(Command::new("list").about("List every plugin found and whether it runs"))
        .subcommand(
            Command::new("show")
                .about("Show what a plugin is and asks for, and the code that enables exactly that")
                .arg(id()),
        )
        .subcommand(
            Command::new("enable")
                .about("Enable a plugin, or accept its update, exactly as `show` showed it")
                .arg(id())
                .arg(
                    Arg::new("review")
                        .long("review")
                        .value_name("CODE")
                        .required(true)
                        .help("The review code `show` printed"),
                ),
        )
        .subcommand(
            Command::new("disable")
                .about("Turn a plugin off and keep its approval")
                .arg(id()),
        )
        .subcommand(
            Command::new("forget")
                .about("Turn a plugin off and drop its approval")
                .arg(id()),
        )
        .subcommands(index::commands())
}

fn flag(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .action(ArgAction::SetTrue)
        .help(help)
}

/// `text` for a terminal, line by line, with the control and invisible
/// characters a manifest, a payload or a folder name can carry escaped.
fn for_terminal(text: &str) -> String {
    text.lines().map(printable).collect::<Vec<_>>().join("\n")
}

/// Runs `lt-app plugins`.
pub(crate) fn run(args: &ArgMatches) -> ExitCode {
    match execute(args, &Environment::from_process(), &mut io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", for_terminal(&error));
            ExitCode::FAILURE
        }
    }
}

fn execute(args: &ArgMatches, env: &Environment, out: &mut impl Write) -> Result<(), String> {
    execute_with(args, env, out, &Catalog::official())
}

/// Runs `lt-app plugins` with the index of `catalog`.
fn execute_with(
    args: &ArgMatches,
    env: &Environment,
    out: &mut impl Write,
    catalog: &Catalog,
) -> Result<(), String> {
    let (target, portable) = match args.get_one::<PathBuf>("profile") {
        Some(dir) => (ProfileTarget::single(dir), false),
        None => {
            let mode = if args.get_flag("portable") {
                ProfileMode::Portable
            } else {
                ProfileMode::Native
            };
            let profile = Profile::resolve(mode, env).map_err(|error| error.to_string())?;
            (profile_target(&profile), mode == ProfileMode::Portable)
        }
    };
    let paths = PluginPaths::new(&target, portable);
    let command_line = command_line_dirs(args);
    let (command, args) = args.subcommand().expect("a plugins command is required");
    let id = || args.get_one::<String>("id").map_or("", String::as_str);
    // A change needs the profile lock, so it never races the reader or
    // another change over `plugins.toml`; while a reader runs, it fails.
    let changes = match command {
        "enable" | "disable" | "forget" => true,
        other => index::changes(other, args),
    };
    let _lock = changes.then(|| session_lock(&target)).transpose()?;
    let mut manager = paths.open(&command_line, catalog.keys())?;
    let write = |out: &mut dyn Write, text: String| {
        writeln!(out, "{text}").map_err(|error| error.to_string())
    };
    match command {
        "list" => {
            for status in plugins(&manager) {
                write(
                    out,
                    format!(
                        "{}\t{}\t{}\t{}",
                        status.id,
                        printable(&status.version),
                        status.trust.label(),
                        status.activation.label()
                    ),
                )?;
            }
            // An approval outlives its folder; `forget` drops it.
            for (id, approval) in manager.approvals() {
                if manager.status(id).is_none() {
                    write(
                        out,
                        format!(
                            "{id}\t-\t{}\tApproved, but not found{}",
                            approval.trust.label(),
                            if approval.enabled {
                                "; runs if it returns"
                            } else {
                                ""
                            }
                        ),
                    )?;
                }
            }
        }
        "show" => {
            for line in describe(plugin(&manager, id())?) {
                write(out, line)?;
            }
        }
        "enable" => {
            let id = id();
            let status = plugin(&manager, id)?;
            let review = status.review().ok_or_else(|| {
                format!("{id} cannot be enabled until its problems are fixed; see `show`")
            })?;
            let code = args.get_one::<String>("review").expect("required");
            if !code.trim().eq_ignore_ascii_case(&review.code()) {
                return Err(format!(
                    "{id} is not what that review code was shown for: its files changed, or the code is mistyped. Run `show` again and check what it asks for."
                ));
            }
            manager.enable(&review).map_err(|error| error.to_string())?;
            write(
                out,
                format!(
                    "Enabled {id} with payload {}. The reader runs it from its next start.",
                    review.hash
                ),
            )?;
        }
        "disable" => {
            let id = id();
            plugin(&manager, id)?;
            manager.disable(id).map_err(|error| error.to_string())?;
            write(
                out,
                format!("Turned {id} off. The reader stops running it at its next start."),
            )?;
        }
        "forget" => {
            let id = id();
            if manager.approval(id).is_none() {
                plugin(&manager, id)?;
            }
            manager.forget(id).map_err(|error| error.to_string())?;
            write(out, format!("Forgot the approval of {id}."))?;
        }
        other => index::execute(other, args, &mut manager, catalog, out)?,
    }
    Ok(())
}

/// The discovered plugins, in ID order; built-in providers are not plugins.
fn plugins(manager: &PluginManager) -> impl Iterator<Item = &PluginStatus> {
    manager
        .statuses()
        .iter()
        .filter(|status| status.plugin.is_some())
}

fn plugin<'a>(manager: &'a PluginManager, id: &str) -> Result<&'a PluginStatus, String> {
    plugins(manager)
        .find(|status| status.id == id)
        .ok_or_else(|| format!("No plugin is called {id}. `list` shows the plugins found."))
}

/// What `show` prints: everything a review covers, then how to accept it.
fn describe(status: &PluginStatus) -> Vec<String> {
    let detail = status
        .plugin
        .as_ref()
        .expect("plugins() keeps plugins only");
    let mut lines = vec![format!("{} — {}", status.id, printable(&status.name))];
    lines.extend(
        status
            .facts()
            .into_iter()
            .map(|(label, text)| format!("{label}: {text}")),
    );
    lines.push(format!("Status: {}", status.activation.label()));
    lines.push("Asks for:".to_owned());
    lines.extend(
        detail
            .requested
            .describe()
            .into_iter()
            .map(|line| format!("  {line}")),
    );
    let section = |lines: &mut Vec<String>, title: &str, items: Vec<String>| {
        if !items.is_empty() {
            lines.push(title.to_owned());
            lines.extend(items.into_iter().map(|line| format!("  {line}")));
        }
    };
    section(
        &mut lines,
        "Update waiting for review:",
        status.pending_lines(),
    );
    section(&mut lines, "Cannot be enabled:", status.problem_lines());
    if let Some(review) = status.review()
        && status.activation != Activation::Enabled
    {
        lines.push(format!(
            "Review code: {}  (enable exactly this with `enable {} --review {}`)",
            review.code(),
            status.id,
            review.code()
        ));
    }
    lines
}

#[cfg(test)]
pub(crate) mod tests;
