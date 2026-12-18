//! The plugin index in the reader (RFC 176): the index this build fetches
//! and the keys that alone may sign it, `lt-app plugins fetch`, `install`
//! and `interval`, and the reader's overdue fetch.

use std::io::Write;
use std::thread::JoinHandle;
use std::time::SystemTime;

use clap::{Arg, ArgMatches, Command};
use lt_format_host::plugins::{
    Activation, FetchPolicy, Index, IndexSource, KeyOrigin, PluginManager, TrustStore, printable,
};
use lt_plugin_fetch::HttpsSource;

use super::{AppPlugins, PluginPaths};

/// The official plugin index: where it is, and the keys Leafturn ships with
/// it. A bundled key, index or plugin, also makes a plugin it signs
/// `signed`, and lets it use the reserved `org.leafturn` IDs.
struct OfficialIndex<'a> {
    /// The index's `https` URL. Its signature is the same path with
    /// `.minisig` added.
    url: &'a str,
    /// The keys that alone may sign the index. At least one.
    index_keys: &'a [IndexKey<'a>],
    /// Each key's name and minisign public key, in base64, for keys that
    /// sign plugins and may not sign the index.
    plugin_keys: &'a [(&'a str, &'a str)],
}

/// A key Leafturn ships to sign the official index.
struct IndexKey<'a> {
    name: &'a str,
    /// The minisign public key, in base64.
    key: &'a str,
    /// The serial of the newest official index published when the release
    /// is cut, and never above it. An older index is refused, even on a
    /// profile's first fetch, so an old signed index cannot be replayed to
    /// it (#369). The first official index carries serial 1, so a release
    /// cut before any index is published sets 1.
    floor: u64,
}

/// The index this build fetches. Where it is hosted and who keeps its key
/// are still to be decided (#368), so this build bundles no key and names
/// no index: no index can be fetched or trusted.
const OFFICIAL: Option<OfficialIndex<'static>> = None;

/// What the reader's unattended fetch of the index needs. Every set of
/// plugins a launch starts carries it, including those that replace a set
/// holding Wasm plugins for the confined worker.
#[derive(Clone, Debug, Default)]
pub(super) struct IndexFetch {
    /// Where the profile keeps its plugins.
    pub(super) paths: Option<PluginPaths>,
    /// Whether an unattended fetch was due when the plugins started.
    pub(super) due: bool,
}

/// Where the index comes from, and the keys that alone may sign it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Catalog {
    source: Option<HttpsSource>,
    keys: TrustStore,
}

impl Catalog {
    /// The index this build ships, [`OFFICIAL`].
    pub(crate) fn official() -> Self {
        Self::of(OFFICIAL.as_ref()).expect("a test reads OFFICIAL")
    }

    /// The catalog of `official`, which names a fetchable URL, at least one
    /// index key, and keys that read.
    fn of(official: Option<&OfficialIndex>) -> Result<Self, String> {
        let Some(official) = official else {
            return Ok(Self::default());
        };
        if official.index_keys.is_empty() {
            return Err(format!("{} names no key to sign it", official.url));
        }
        let mut keys = TrustStore::default();
        for key in official.index_keys {
            if key.floor == 0 {
                return Err(format!(
                    "index key {} has floor 0; the first official index carries serial 1",
                    key.name
                ));
            }
            keys.add_index_key(key.name, key.key, key.floor)
                .map_err(|error| error.to_string())?;
        }
        for (name, key) in official.plugin_keys {
            keys.add(name, key, KeyOrigin::Bundled)
                .map_err(|error| error.to_string())?;
        }
        Ok(Self {
            source: Some(HttpsSource::new(official.url)?),
            keys,
        })
    }

    /// The keys the application bundles.
    pub(crate) const fn keys(&self) -> &TrustStore {
        &self.keys
    }

    fn source(&self) -> Result<&HttpsSource, String> {
        self.source
            .as_ref()
            .ok_or_else(|| "This build names no plugin index to fetch.".to_owned())
    }
}

/// The index subcommands of `lt-app plugins`.
pub(super) fn commands() -> [Command; 3] {
    [
        Command::new("fetch").about("Fetch the plugin index and list the plugins it offers"),
        Command::new("install")
            .about(
                "Install or update a plugin the index lists; nothing new runs until you review it",
            )
            .arg(Arg::new("id").value_name("ID").required(true)),
        Command::new("interval")
            .about("Show or set how often the reader fetches the index")
            .arg(
                Arg::new("days")
                    .value_name("DAYS|manual")
                    .help("Fetch every DAYS days, 1 to 90, or only when asked with `manual`"),
            ),
    ]
}

/// Whether `command` changes `plugins.toml` and so takes the profile lock.
pub(super) fn changes(command: &str, args: &ArgMatches) -> bool {
    match command {
        "fetch" | "install" => true,
        "interval" => args.contains_id("days"),
        _ => false,
    }
}

/// Runs the index subcommand `command`.
pub(super) fn execute(
    command: &str,
    args: &ArgMatches,
    manager: &mut PluginManager,
    catalog: &Catalog,
    out: &mut dyn Write,
) -> Result<(), String> {
    let mut write = |text: String| writeln!(out, "{text}").map_err(|error| error.to_string());
    match command {
        "fetch" => {
            let index = fetch(manager, catalog)?;
            if index.entries.is_empty() {
                write("The index lists no plugins.".to_owned())?;
            }
            for entry in &index.entries {
                write(format!(
                    "{}\t{}\t{}\t{}\t{}",
                    entry.id,
                    printable(&entry.version),
                    entry.kind.name(),
                    if entry.installs_here() {
                        "installable"
                    } else if entry.loads_here() {
                        "not installable here"
                    } else {
                        "for another Leafturn API"
                    },
                    printable(&entry.summary)
                ))?;
            }
        }
        "install" => {
            let id = args.get_one::<String>("id").expect("required");
            let source = catalog.source()?;
            fetch(manager, catalog)?;
            let dir = manager
                .install_indexed(id, source)
                .map_err(|error| error.to_string())?;
            let status = manager.status(id).expect("an install scans again");
            write(format!(
                "Installed {id} {} in {}.\nStatus: {}",
                printable(&status.version),
                printable(&dir.display().to_string()),
                status.activation.label()
            ))?;
            // A first install is off, and an update waits for review while
            // the approved version, if any, keeps running.
            if status.activation != Activation::Enabled {
                write(format!("Review it with `show {id}`."))?;
            }
        }
        "interval" => match args.get_one::<String>("days") {
            None => write(policy_text(manager.fetch_policy(), catalog))?,
            Some(days) => {
                let policy = parse_policy(days)?;
                manager
                    .set_fetch_policy(policy)
                    .map_err(|error| error.to_string())?;
                write(policy_text(policy, catalog))?;
            }
        },
        _ => unreachable!("clap accepts only the commands above"),
    }
    Ok(())
}

/// Fetches and verifies the index, and records its serial and the time.
fn fetch<'a>(manager: &'a mut PluginManager, catalog: &Catalog) -> Result<&'a Index, String> {
    manager
        .refresh_index(catalog.source()?, SystemTime::now())
        .map_err(|error| error.to_string())
}

fn parse_policy(days: &str) -> Result<FetchPolicy, String> {
    if days == "manual" {
        return Ok(FetchPolicy::Manual);
    }
    days.parse()
        .ok()
        .and_then(FetchPolicy::interval)
        .ok_or_else(|| format!("{days} is not 1 to 90 days, or manual."))
}

/// What `interval` prints for `policy`.
fn policy_text(policy: FetchPolicy, catalog: &Catalog) -> String {
    let when = match policy {
        FetchPolicy::Manual => "The plugin index is fetched only when you ask.".to_owned(),
        FetchPolicy::Interval { days: 1 } => {
            "The reader fetches the plugin index once a day.".to_owned()
        }
        FetchPolicy::Interval { days } => {
            format!("The reader fetches the plugin index every {days} days.")
        }
    };
    match catalog.source() {
        Ok(_) => when,
        Err(error) => format!("{when} {error}"),
    }
}

/// An index and its signature already fetched, handed to the manager as a
/// source.
struct Fetched(Vec<u8>, String);

impl IndexSource for Fetched {
    fn fetch(&self) -> Result<(Vec<u8>, String), String> {
        Ok((self.0.clone(), self.1.clone()))
    }
}

/// Fetches the index from `source` and records it in `paths`' profile once
/// one of `keys` signed it. The download comes first: `plugins.toml` is read
/// and saved only once it is over, so the save cannot undo a change made
/// while the download ran.
fn refresh(paths: &PluginPaths, source: &dyn IndexSource, keys: &TrustStore) -> Result<(), String> {
    let (index, signature) = source.fetch()?;
    let fetched = Fetched(index, signature);
    paths
        .open(&[], keys)?
        .refresh_index(&fetched, SystemTime::now())
        .map(|_| ())
        .map_err(|error| error.to_string())
}

impl AppPlugins {
    /// Fetches the index on a thread of its own when the user opted into an
    /// interval and the last fetch is that old, so a reader start never
    /// waits for it. Call it only once the program holds the profile lock.
    /// A failure is one line on standard error; the next start tries again.
    /// Returns the thread, which ends with the fetch's outcome, or `None`
    /// when nothing is fetched: the plugins have not started, the profile
    /// has no interval or is not due, or the build names no index.
    ///
    /// The thread saves `plugins.toml` from a fresh read, which is safe while
    /// nothing else in the reader writes it after the plugins start.
    pub(crate) fn refresh_index_if_due(
        &self,
        catalog: &Catalog,
    ) -> Option<JoinHandle<Result<(), String>>> {
        let paths = self.0.index.paths.clone().filter(|_| self.0.index.due)?;
        let source = catalog.source.clone()?;
        let keys = catalog.keys.clone();
        std::thread::Builder::new()
            .name("plugin-index".to_owned())
            .spawn(move || {
                refresh(&paths, &source, &keys).inspect_err(|error| {
                    eprintln!("Could not fetch the plugin index — {}", printable(error));
                })
            })
            .inspect_err(|error| eprintln!("Could not fetch the plugin index — {error}"))
            .ok()
    }
}

#[cfg(test)]
mod tests;
