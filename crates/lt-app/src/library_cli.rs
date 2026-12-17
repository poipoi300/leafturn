//! Headless library management for a selected Leafturn profile.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    process::ExitCode,
};

use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command, value_parser};
use lt_catalog::{
    journal::now,
    playlist::PlaylistFile,
    store::{BookResolution, BookmarkNodeId, BookmarkNodeKind, Catalog, SearchQuery},
};
use lt_platform::profile::{Environment, Profile, ProfileMode};
use lt_settings::neeview::{
    apply::ProfileTarget,
    source::{Limits, open_save_file},
};

use crate::import::{profile_target, same_profile_file, session_lock};

mod backup;

pub(super) fn command() -> Command {
    let parent = Arg::new("parent")
        .long("parent")
        .value_name("FOLDER_ID")
        .value_parser(value_parser!(i64).range(1..))
        .help("Use this bookmark folder instead of the root");
    Command::new("library")
        .about("Search and manage a Leafturn profile's library without opening the reader")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .arg(path("profile", "DIR").long("profile").required(false))
        .arg(flag("native", "Use the native profile"))
        .arg(flag("portable", "Use the profile beside the executable"))
        .group(
            ArgGroup::new("target")
                .args(["profile", "native", "portable"])
                .required(true),
        )
        .subcommand(
            Command::new("search")
                .about("Search all library records")
                .arg(text("query", "QUERY")),
        )
        .subcommand(
            Command::new("bookmarks")
                .about("List a bookmark folder's children and their IDs")
                .arg(parent.clone()),
        )
        .subcommand(
            write_command("bookmark-folder", "Create a bookmark folder")
                .arg(text("name", "NAME"))
                .arg(parent.clone()),
        )
        .subcommand(
            write_command("bookmark-add", "Bookmark an existing book in a folder")
                .arg(path("book", "BOOK"))
                .arg(parent),
        )
        .subcommand(Command::new("playlists").about("List playlists and their entry counts"))
        .subcommand(
            write_command(
                "playlist-import",
                "Import a NeeView playlist into the library",
            )
            .arg(path("source", "SOURCE.NVPLS"))
            .arg(text("name", "NAME.NVPLS"))
            .arg(flag(
                "replace",
                "Replace the existing playlist's entries and clear its saved page marks",
            )),
        )
        .subcommand(
            write_command(
                "playlist-export",
                "Export a playlist to a new NeeView .nvpls file",
            )
            .arg(text("name", "NAME.NVPLS"))
            .arg(path("destination", "DESTINATION.NVPLS")),
        )
        .subcommand(
            write_command(
                "backup-export",
                "Back up the library, settings and keymap to a new ZIP",
            )
            .arg(path("archive", "BACKUP.ZIP")),
        )
        .subcommand(
            write_command(
                "backup-restore",
                "Restore a verified ZIP into a new --profile directory",
            )
            .arg(path("archive", "BACKUP.ZIP")),
        )
}

fn text(id: &'static str, label: &'static str) -> Arg {
    Arg::new(id).value_name(label).required(true)
}

fn path(id: &'static str, label: &'static str) -> Arg {
    text(id, label).value_parser(value_parser!(PathBuf))
}

fn flag(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .action(ArgAction::SetTrue)
        .help(help)
}

fn write_command(name: &'static str, about: &'static str) -> Command {
    Command::new(name)
        .about(about)
        .arg(flag("apply", "Allow this command to write").required(true))
}

pub(super) fn run(args: &ArgMatches) -> ExitCode {
    match execute(args, &Environment::from_process(), &mut io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn execute(
    args: &ArgMatches,
    env: &Environment,
    out: &mut impl Write,
) -> Result<(), Box<dyn std::error::Error>> {
    let explicit_dir = args.get_one::<PathBuf>("profile");
    let profile = if let Some(directory) = explicit_dir {
        ProfileTarget::single(directory)
    } else {
        let mode = if args.get_flag("portable") {
            ProfileMode::Portable
        } else {
            ProfileMode::Native
        };
        profile_target(&Profile::resolve(mode, env)?)
    };
    for directory in [&profile.config_dir, &profile.data_dir] {
        // Recursive creation can make an absent component before `..`
        // resolvable after the catalog's identity has already been checked.
        if directory
            .components()
            .any(|part| part == Component::ParentDir)
            && !directory.is_dir()
        {
            return Err(format!(
                "{} cannot contain '..' until the directory exists",
                directory.display()
            )
            .into());
        }
    }
    let library = profile.library_path();
    for (mode, flag) in [
        (ProfileMode::Native, "--native"),
        (ProfileMode::Portable, "--portable"),
    ] {
        if let Ok(known) = Profile::resolve(mode, env)
            && same_profile_file(&library, &known.library_path())
            && !same_profile_file(&profile.config_dir, known.instance_directory())
        {
            let message = if explicit_dir.is_some() {
                format!(
                    "That directory refers to another Leafturn profile's library. Use {flag} to select its configuration and data directories together."
                )
            } else {
                "The native and portable profiles share a library but have different configuration directories.".to_owned()
            };
            return Err(message.into());
        }
    }
    let (command, args) = args.subcommand().expect("a library command is required");

    match command {
        "search" => {
            let catalog = Catalog::open_read_only(&library)?;
            for result in catalog.search(&SearchQuery::new(value::<String>(args, "query")))? {
                writeln!(
                    out,
                    "{:?}\t{:?}\t{:?}",
                    result.hit.kind(),
                    result.title,
                    result.detail
                )?;
            }
        }
        "bookmarks" => {
            let catalog = Catalog::open_read_only(&library)?;
            for node in catalog.bookmark_children(parent_id(args))? {
                match node.kind {
                    BookmarkNodeKind::Folder { name, .. } => {
                        writeln!(out, "{}\tfolder\t{name:?}", node.id.get())?;
                    }
                    BookmarkNodeKind::Book { book, name, .. } => {
                        let resolution = catalog.book(book)?.map(|book| book.resolution);
                        let title = match (name, resolution) {
                            (Some(name), _) => name,
                            (None, Some(BookResolution::Mapped { path, .. })) => {
                                path.to_string_lossy().into_owned()
                            }
                            (None, _) => catalog
                                .origins(book)?
                                .into_iter()
                                .next()
                                .map_or_else(String::new, |origin| origin.spelling),
                        };
                        writeln!(out, "{}\tbook\t{title:?}", node.id.get())?;
                    }
                }
            }
        }
        "bookmark-folder" => {
            let _lock = session_lock(&profile)?;
            let mut catalog = open_for_write(&profile)?;
            let node = catalog.write(|writer| {
                writer.add_bookmark_folder(parent_id(args), value::<String>(args, "name"), None)
            })?;
            writeln!(out, "{}", node.get())?;
        }
        "bookmark-add" => {
            let book = value::<PathBuf>(args, "book");
            let book =
                fs::canonicalize(book).map_err(|error| format!("{}: {error}", book.display()))?;
            let _lock = session_lock(&profile)?;
            let mut catalog = open_for_write(&profile)?;
            let node = catalog.write(|writer| {
                let book = writer.native_book(&book)?;
                writer.add_bookmark(parent_id(args), book, None, now())
            })?;
            writeln!(out, "{}", node.get())?;
        }
        "playlists" => {
            let catalog = Catalog::open_read_only(&library)?;
            for playlist in catalog.playlists()? {
                writeln!(out, "{}\t{:?}", playlist.entries, playlist.file_name)?;
            }
        }
        "playlist-import" => {
            let path = value::<PathBuf>(args, "source");
            let file = read_playlist(path)?;
            let name = value::<String>(args, "name");
            let _lock = session_lock(&profile)?;
            let mut catalog = open_for_write(&profile)?;
            let id = catalog.write(|writer| {
                if !args.get_flag("replace") {
                    writer.create_playlist(name)?;
                }
                writer.load_playlist(name, &file)
            })?;
            writeln!(out, "{}", id.get())?;
        }
        "playlist-export" => {
            let catalog = Catalog::open_read_only(&library)?;
            let name = value::<String>(args, "name");
            let id = catalog
                .find_playlist(name)?
                .ok_or_else(|| format!("No playlist named {name:?}"))?;
            let file = catalog.export_playlist(id)?;
            let destination = value::<PathBuf>(args, "destination");
            let dir = destination
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let mut staged = tempfile::NamedTempFile::new_in(dir)?;
            staged.write_all(&file.to_bytes())?;
            staged.as_file().sync_all()?;
            staged
                .persist_noclobber(destination)
                .map_err(|error| error.error)?;
        }
        "backup-export" => {
            let _lock = session_lock(&profile)?;
            backup::export(&profile, value::<PathBuf>(args, "archive"))?;
        }
        "backup-restore" => {
            let directory =
                explicit_dir.ok_or("backup-restore requires --profile with a new directory")?;
            backup::restore(directory, value::<PathBuf>(args, "archive"))?;
        }
        _ => unreachable!("the parser defines every library command"),
    }
    Ok(())
}

fn value<'a, T: Clone + Send + Sync + 'static>(args: &'a ArgMatches, id: &str) -> &'a T {
    args.get_one::<T>(id).expect("a required argument")
}

fn parent_id(args: &ArgMatches) -> Option<BookmarkNodeId> {
    args.get_one::<i64>("parent")
        .copied()
        .map(BookmarkNodeId::new)
}

fn read_playlist(path: &Path) -> Result<PlaylistFile, Box<dyn std::error::Error>> {
    let limit = Limits::default().file_bytes;
    let file = open_save_file(path)?;
    let too_large = || format!("{} exceeds the {limit}-byte playlist limit", path.display());
    if file.metadata()?.len() > limit {
        return Err(too_large().into());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(too_large().into());
    }
    Ok(PlaylistFile::parse(&bytes)?)
}

fn open_for_write(profile: &ProfileTarget) -> Result<Catalog, Box<dyn std::error::Error>> {
    fs::create_dir_all(&profile.data_dir)?;
    Ok(Catalog::open(&profile.library_path())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_and_portable_cannot_share_a_library_under_different_locks() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path();
        let env = Environment {
            os: lt_platform::profile::Os::Linux,
            home: Some(path.to_owned()),
            xdg_config_home: Some(path.join("config")),
            xdg_data_home: Some(path.to_owned()),
            app_data: None,
            executable_directory: Some(path.join("leafturn")),
        };
        for selector in ["--portable", "--native"] {
            let args = command()
                .try_get_matches_from(["library", selector, "bookmark-folder", "Manga", "--apply"])
                .unwrap();
            let error = execute(&args, &env, &mut Vec::new()).unwrap_err();
            assert!(error.to_string().contains("share a library"));
        }
        assert!(!path.join("leafturn").exists());
        assert!(!path.join("config").exists());
    }

    #[test]
    fn profile_file_identity_detects_a_hard_link() {
        let home = tempfile::tempdir().unwrap();
        let library = home.path().join("library.sqlite");
        let alias = home.path().join("alias.sqlite");
        fs::write(&library, "synthetic library").unwrap();
        fs::hard_link(&library, &alias).unwrap();
        assert!(same_profile_file(&library, &alias));
    }
}
