//! 7z fixtures: solid archives produced by the 7-Zip command line, and small
//! ones produced in process so tests need no external tool.

use super::content::{jpeg_like_bytes, member_bytes};
use super::hostname;
use serde::{Deserialize, Serialize};
use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};
use std::fs::File;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::process::Command;

/// How the compressor groups members into blocks that decode independently.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Blocks {
    /// One solid block holding every member (`-ms=on`).
    Whole,
    /// A new block after this many MiB of input (`-ms=<n>m`).
    Limit(u32),
    /// Every member is its own block (`-ms=off`).
    None,
}

/// Parameters of a solid fixture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SolidParams {
    /// Members to pack.
    pub members: u32,
    /// Bytes per member.
    pub member_len: usize,
    /// Seed of the content streams.
    pub seed: u64,
    /// Content freshness, 0..=256; see [`member_bytes`].
    pub freshness: u16,
    /// Use [`jpeg_like_bytes`] instead of `freshness`: noise that LZMA2 codes rather than stores.
    #[serde(default)]
    pub skewed: bool,
    /// Solid block structure.
    pub blocks: Blocks,
}

/// The archive path of member `n`: a directory entry's worth of structure.
pub fn member_name(n: u32) -> String {
    format!("p/{n:05}.jpg")
}

/// The bytes of member `n`.
pub fn member_content(params: &SolidParams, n: u32) -> Vec<u8> {
    if params.skewed {
        jpeg_like_bytes(params.seed, u64::from(n), params.member_len)
    } else {
        member_bytes(
            params.seed,
            u64::from(n),
            params.member_len,
            params.freshness,
        )
    }
}

/// The command-line 7-Zip found on this machine.
#[derive(Clone, Debug)]
pub struct Tool {
    /// Executable to run.
    pub program: PathBuf,
    /// First line of its banner, for the report.
    pub banner: String,
}

/// Finds `7zz`, `7z` or `7za` and records its banner.
pub fn find_tool() -> Option<Tool> {
    ["7zz", "7z", "7za"].iter().find_map(|name| {
        let output = Command::new(name).output().ok()?;
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let banner = text
            .lines()
            .find(|line| line.contains("7-Zip"))?
            .trim()
            .to_owned();
        Some(Tool {
            program: PathBuf::from(name),
            banner,
        })
    })
}

/// The `-ms` switch for `blocks`.
pub fn solid_switch(blocks: Blocks) -> String {
    match blocks {
        Blocks::Whole => "-ms=on".to_owned(),
        Blocks::Limit(mib) => format!("-ms={mib}m"),
        Blocks::None => "-ms=off".to_owned(),
    }
}

/// Packs the members with the command-line tool.
///
/// Members are written as loose files under `work/p/`, compressed with LZMA2
/// level 5, and removed again; `work` must be an empty scratch directory.
///
/// # Errors
///
/// Any IO error, or the tool's failure status.
pub fn build_with_tool(
    tool: &Tool,
    out: &Path,
    work: &Path,
    params: &SolidParams,
) -> io::Result<()> {
    // The tool runs inside `work`, so a relative output path would resolve there.
    let out = std::path::absolute(out)?;
    let out = out.as_path();
    let members = hostname::join(work, "p")?;
    std::fs::create_dir_all(&members)?;
    for n in 0..params.members {
        let data = member_content(params, n);
        std::fs::write(hostname::join(work, &member_name(n))?, data)?;
    }
    if out.exists() {
        std::fs::remove_file(out)?;
    }
    let status = Command::new(&tool.program)
        .current_dir(work)
        .args(["a", "-t7z", "-m0=lzma2", "-mx=5", "-mmt=on", "-bd", "-y"])
        .arg(solid_switch(params.blocks))
        .arg(out)
        .arg("p")
        .output()?;
    std::fs::remove_dir_all(&members)?;
    if status.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "7z failed: {}",
            String::from_utf8_lossy(&status.stdout)
        )))
    }
}

/// Packs the members in process with `sevenz-rust2`; meant for small tests.
/// [`Blocks::Limit`] starts a new block once a block holds that many MiB.
///
/// # Errors
///
/// Any IO or encoder error.
pub fn build_in_process(out: &Path, params: &SolidParams) -> io::Result<()> {
    let mut writer = ArchiveWriter::new(File::create(out)?).map_err(io::Error::other)?;
    let data = |n: u32| member_content(params, n);
    match params.blocks {
        Blocks::None => {
            for n in 0..params.members {
                writer
                    .push_archive_entry(
                        ArchiveEntry::new_file(&member_name(n)),
                        Some(Cursor::new(data(n))),
                    )
                    .map_err(io::Error::other)?;
            }
        }
        Blocks::Whole | Blocks::Limit(_) => {
            let block_bytes = match params.blocks {
                Blocks::Limit(mib) => u64::from(mib) << 20,
                _ => u64::MAX,
            };
            let mut start = 0;
            while start < params.members {
                let mut end = start;
                let mut bytes = 0_u64;
                while end < params.members && bytes < block_bytes {
                    bytes += params.member_len as u64;
                    end += 1;
                }
                let entries: Vec<_> = (start..end)
                    .map(|n| ArchiveEntry::new_file(&member_name(n)))
                    .collect();
                let readers: Vec<_> = (start..end)
                    .map(|n| SourceReader::new(Cursor::new(data(n))))
                    .collect();
                writer
                    .push_archive_entries(entries, readers)
                    .map_err(io::Error::other)?;
                start = end;
            }
        }
    }
    writer.finish().map_err(io::Error::other)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::manifest::testing::ScratchDir;
    use super::*;
    use sevenz_rust2::{ArchiveReader, Password};

    fn read_all(path: &Path) -> Vec<(String, Vec<u8>)> {
        let mut reader = ArchiveReader::open(path, Password::empty()).unwrap();
        let mut seen = Vec::new();
        reader
            .for_each_entries(|entry, data| {
                let mut bytes = Vec::new();
                data.read_to_end(&mut bytes)?;
                seen.push((entry.name().to_owned(), bytes));
                Ok(true)
            })
            .unwrap();
        seen
    }

    #[test]
    fn member_names_sit_in_one_directory_and_sort_as_numbers() {
        assert_eq!(member_name(7), "p/00007.jpg");
        assert!(member_name(9) < member_name(10));
    }

    #[test]
    fn solid_switches_name_each_block_policy() {
        assert_eq!(solid_switch(Blocks::Whole), "-ms=on");
        assert_eq!(solid_switch(Blocks::Limit(64)), "-ms=64m");
        assert_eq!(solid_switch(Blocks::None), "-ms=off");
    }

    #[test]
    fn the_in_process_builder_round_trips_solid_and_non_solid_archives() {
        let dir = ScratchDir::new("sevenz");
        for blocks in [Blocks::Whole, Blocks::None] {
            let params = SolidParams {
                members: 6,
                member_len: 20_000,
                seed: 5,
                freshness: 128,
                skewed: false,
                blocks,
            };
            let path = dir.path().join(format!("{blocks:?}.7z"));
            build_in_process(&path, &params).unwrap();
            let members: Vec<_> = read_all(&path)
                .into_iter()
                .filter(|(_, bytes)| !bytes.is_empty())
                .collect();
            assert_eq!(members.len(), 6);
            for (n, (name, bytes)) in members.iter().enumerate() {
                assert_eq!(name, &member_name(crate::ordinal(n)));
                assert_eq!(bytes, &member_bytes(5, n as u64, 20_000, 128));
            }
            let solid = ArchiveReader::open(&path, Password::empty()).unwrap();
            assert_eq!(solid.archive().is_solid, blocks == Blocks::Whole);
        }
    }

    #[test]
    fn the_command_line_tool_builds_the_same_members_when_it_is_installed() {
        let Some(tool) = find_tool() else {
            return;
        };
        assert!(tool.banner.contains("7-Zip"));
        let dir = ScratchDir::new("sevenz-cli");
        let params = SolidParams {
            members: 5,
            member_len: 30_000,
            seed: 9,
            freshness: 200,
            skewed: false,
            blocks: Blocks::Whole,
        };
        let path = dir.path().join("cli.7z");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        build_with_tool(&tool, &path, &work, &params).unwrap();
        assert!(!work.join("p").exists());
        let members: Vec<_> = read_all(&path)
            .into_iter()
            .filter(|(_, bytes)| !bytes.is_empty())
            .collect();
        assert_eq!(members.len(), 5);
        for (n, (name, bytes)) in members.iter().enumerate() {
            assert_eq!(name, &member_name(crate::ordinal(n)));
            assert_eq!(bytes, &member_bytes(9, n as u64, 30_000, 200));
        }
    }

    #[test]
    fn a_relative_output_path_is_resolved_against_the_caller_not_the_work_directory() {
        let Some(tool) = find_tool() else {
            return;
        };
        let dir = ScratchDir::new("sevenz-relative");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let params = SolidParams {
            members: 2,
            member_len: 1_000,
            seed: 3,
            freshness: 256,
            skewed: false,
            blocks: Blocks::Whole,
        };
        let relative = PathBuf::from("lt-spike-c-relative-output-test.7z");
        let result = build_with_tool(&tool, &relative, &work, &params);
        let produced = std::path::absolute(&relative).unwrap();
        let exists = produced.exists();
        let _ = std::fs::remove_file(&produced);
        result.unwrap();
        assert!(exists);
    }

    #[test]
    fn a_failing_tool_invocation_is_reported() {
        let tool = Tool {
            program: PathBuf::from("false"),
            banner: String::new(),
        };
        let dir = ScratchDir::new("sevenz-fail");
        let params = SolidParams {
            members: 1,
            member_len: 10,
            seed: 1,
            freshness: 0,
            skewed: false,
            blocks: Blocks::None,
        };
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let result = build_with_tool(&tool, &dir.path().join("x.7z"), &work, &params);
        assert!(result.is_err());
    }
}
