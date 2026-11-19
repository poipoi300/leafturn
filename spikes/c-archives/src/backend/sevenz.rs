//! `sevenz-rust2`: pure-Rust 7z, used block by block.

use super::{Backend, BackendError, EntryRow, OpenInfo, Opened, Sink, io_error};
use lt_source::{ByteSource, ReadAtCursor};
use sevenz_rust2::{Archive, BlockDecoder, Error, Password};
use std::io::{BufReader, Read};
use std::sync::Arc;

type Reader = BufReader<ReadAtCursor<Arc<dyn ByteSource>>>;

/// Reads 7z with `sevenz-rust2`, decoding only the blocks that hold requested members.
#[derive(Clone, Copy, Debug)]
pub struct SevenzRust {
    /// Decoder threads (LZMA2 streams written by multi-threaded encoders decode in parallel).
    pub threads: u32,
    /// Largest decoder dictionary or model, in KiB.
    pub memory_limit_kib: usize,
}

impl Backend for SevenzRust {
    fn id(&self) -> &'static str {
        "sevenz-rust2"
    }

    fn open(&self, source: Arc<dyn ByteSource>) -> Result<Box<dyn Opened>, BackendError> {
        let mut reader = BufReader::with_capacity(64 * 1024, ReadAtCursor::new(source));
        let password = Password::empty();
        let archive =
            Archive::read_with_memory_limit(&mut reader, &password, self.memory_limit_kib)
                .map_err(map_error)?;
        Ok(Box::new(OpenedSevenz {
            settings: *self,
            reader,
            archive,
            password,
        }))
    }
}

fn map_error(error: Error) -> BackendError {
    match error {
        Error::Io(inner, _) | Error::FileOpen(inner, _) => io_error(&inner),
        Error::PasswordRequired | Error::MaybeBadPassword(_) => {
            BackendError::Unsupported("password required".into())
        }
        Error::BadSignature(_)
        | Error::UnsupportedVersion { .. }
        | Error::ExternalUnsupported
        | Error::UnsupportedCompressionMethod(_)
        | Error::Unsupported(_) => BackendError::Unsupported(error.to_string()),
        Error::ChecksumVerificationFailed
        | Error::NextHeaderCrcMismatch
        | Error::BadTerminatedStreamsInfo(_)
        | Error::BadTerminatedUnpackInfo
        | Error::BadTerminatedPackInfo(_)
        | Error::BadTerminatedSubStreamsInfo
        | Error::BadTerminatedHeader(_) => BackendError::Corrupt(error.to_string()),
        Error::MaxMemLimited { .. } => BackendError::Limit(error.to_string()),
        // `Other` carries decoder verdicts such as "dist overflow" and "next header
        // offset out of range": malformed data, except for allocation failures.
        Error::Other(ref text) if text.contains("allocate") => {
            BackendError::Limit(error.to_string())
        }
        Error::Other(_) => BackendError::Corrupt(error.to_string()),
        Error::FileNotFound => BackendError::Other(error.to_string()),
    }
}

struct OpenedSevenz {
    settings: SevenzRust,
    reader: Reader,
    archive: Archive,
    password: Password,
}

impl Opened for OpenedSevenz {
    fn len(&self) -> usize {
        self.archive.files.len()
    }

    fn entry(&mut self, ordinal: u32) -> Option<EntryRow> {
        let file = self.archive.files.get(ordinal as usize)?;
        Some(EntryRow {
            ordinal,
            name: file.name().as_bytes().to_vec(),
            size: file.size(),
            is_dir: file.is_directory(),
        })
    }

    fn info(&self) -> OpenInfo {
        OpenInfo {
            format: "7z".into(),
            solid: self.archive.is_solid,
            blocks: self.archive.blocks.len(),
            resident_hint: None,
        }
    }

    fn extract(&mut self, wanted: &[u32], sink: &mut dyn Sink) -> Result<(), BackendError> {
        let Some(&last_wanted) = wanted.last() else {
            return Ok(());
        };
        let map = &self.archive.stream_map;
        let mut blocks: Vec<usize> = wanted
            .iter()
            .filter_map(|&ordinal| {
                map.file_block_index
                    .get(ordinal as usize)
                    .copied()
                    .flatten()
            })
            .collect();
        blocks.dedup();
        for block in blocks {
            let first = self.archive.stream_map.block_first_file_index[block];
            let decoder = BlockDecoder::new_with_memory_limit(
                self.settings.threads,
                self.settings.memory_limit_kib,
                block,
                &self.archive,
                &self.password,
                &mut self.reader,
            );
            let mut position = first;
            let mut failure: Option<BackendError> = None;
            let completed = decoder.for_each_entries(&mut |entry, data| {
                let ordinal = u32::try_from(position).unwrap_or(u32::MAX);
                position += 1;
                let result = if wanted.binary_search(&ordinal).is_ok() {
                    deliver(data, ordinal, sink)
                } else if ordinal < last_wanted {
                    drain(data, ordinal, sink)
                } else {
                    return Ok(false);
                };
                if let Err(error) = result {
                    failure = Some(error);
                    return Ok(false);
                }
                if entry.is_directory() {
                    return Ok(true);
                }
                Ok(ordinal < last_wanted)
            });
            if let Some(error) = failure {
                return Err(error);
            }
            completed.map_err(map_error)?;
        }
        Ok(())
    }
}

fn deliver(mut data: &mut dyn Read, ordinal: u32, sink: &mut dyn Sink) -> Result<(), BackendError> {
    super::pump(
        &mut data,
        sink,
        |sink, chunk| sink.data(ordinal, chunk),
        |error| io_error(&error),
    )
    .map(drop)
}

fn drain(mut data: &mut dyn Read, ordinal: u32, sink: &mut dyn Sink) -> Result<(), BackendError> {
    super::pump(
        &mut data,
        sink,
        |sink, chunk| sink.discarded(ordinal, chunk.len() as u64),
        |error| io_error(&error),
    )
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::super::testing::Collect;
    use super::*;
    use crate::fixtures::content::member_bytes;
    use crate::fixtures::manifest::testing::ScratchDir;
    use crate::fixtures::sevenz::{Blocks, SolidParams, build_in_process, member_name};
    use lt_source::FileSource;

    const MEMBER_LEN: usize = 600 * 1024;

    fn backend() -> SevenzRust {
        SevenzRust {
            threads: 1,
            memory_limit_kib: 256 * 1024,
        }
    }

    fn fixture(dir: &ScratchDir, blocks: Blocks) -> Arc<dyn ByteSource> {
        let path = dir.path().join(format!("{blocks:?}.7z"));
        let params = SolidParams {
            members: 6,
            member_len: MEMBER_LEN,
            seed: 4,
            freshness: 8,
            skewed: false,
            blocks,
        };
        build_in_process(&path, &params).unwrap();
        Arc::new(FileSource::open(&path).unwrap())
    }

    fn expected(ordinal: u32) -> Vec<u8> {
        member_bytes(4, u64::from(ordinal), MEMBER_LEN, 8)
    }

    #[test]
    fn a_solid_archive_lists_its_members_in_archive_order() {
        let dir = ScratchDir::new("sz-list");
        let mut opened = backend().open(fixture(&dir, Blocks::Whole)).unwrap();
        let info = opened.info();
        assert_eq!(
            (info.format.as_str(), info.solid, info.blocks),
            ("7z", true, 1)
        );
        let names: Vec<_> = (0..crate::ordinal(opened.len()))
            .map(|n| String::from_utf8(opened.entry(n).unwrap().name).unwrap())
            .collect();
        let want: Vec<_> = (0..6).map(member_name).collect();
        assert_eq!(names, want);
        assert_eq!(opened.entry(0).unwrap().size, MEMBER_LEN as u64);
        assert!(opened.entry(99).is_none());
        assert!(!opened.is_empty());
    }

    #[test]
    fn one_forward_pass_delivers_wanted_members_and_drains_the_ones_between() {
        let dir = ScratchDir::new("sz-solid");
        let mut opened = backend().open(fixture(&dir, Blocks::Whole)).unwrap();
        let mut sink = Collect::new();
        opened.extract(&[1, 4], &mut sink).unwrap();
        assert_eq!(sink.bytes_of(1), expected(1));
        assert_eq!(sink.bytes_of(4), expected(4));
        let drained: Vec<u32> = sink.discarded.iter().map(|(o, _)| *o).collect();
        assert!(drained.iter().all(|o| [0, 2, 3].contains(o)));
        assert!(
            !drained.contains(&5),
            "members after the last wanted one are not decoded"
        );
    }

    #[test]
    fn independent_blocks_let_a_far_member_skip_earlier_blocks() {
        let dir = ScratchDir::new("sz-blocks");
        let mut opened = backend().open(fixture(&dir, Blocks::Limit(1))).unwrap();
        assert!(opened.info().blocks >= 3);
        let mut sink = Collect::new();
        opened.extract(&[5], &mut sink).unwrap();
        assert_eq!(sink.bytes_of(5), expected(5));
        let drained: Vec<u32> = sink.discarded.iter().map(|(o, _)| *o).collect();
        assert!(
            !drained.contains(&0) && !drained.contains(&1),
            "{drained:?}"
        );
    }

    #[test]
    fn a_non_solid_archive_extracts_members_directly() {
        let dir = ScratchDir::new("sz-plain");
        let mut opened = backend().open(fixture(&dir, Blocks::None)).unwrap();
        assert!(!opened.info().solid);
        let mut sink = Collect::new();
        opened.extract(&[3, 5], &mut sink).unwrap();
        assert_eq!(sink.bytes_of(3), expected(3));
        assert_eq!(sink.bytes_of(5), expected(5));
        assert!(sink.discarded.is_empty());
        opened.extract(&[], &mut sink).unwrap();
    }

    #[test]
    fn cancelling_stops_the_pass_with_a_cancelled_error() {
        let dir = ScratchDir::new("sz-cancel");
        let mut opened = backend().open(fixture(&dir, Blocks::Whole)).unwrap();
        let mut sink = Collect::new();
        sink.cancel.cancel();
        assert_eq!(
            opened.extract(&[4], &mut sink).unwrap_err(),
            BackendError::Cancelled
        );
        let mut late = Collect::new();
        late.cancel_after_chunks = Some(2);
        assert_eq!(
            opened.extract(&[0], &mut late).unwrap_err(),
            BackendError::Cancelled
        );
    }

    #[test]
    fn bytes_that_are_not_7z_are_unsupported_and_a_tiny_memory_limit_is_a_limit() {
        let junk: Arc<dyn ByteSource> = Arc::new(vec![0_u8; 64]);
        assert!(matches!(
            backend().open(junk),
            Err(BackendError::Unsupported(_))
        ));
        let dir = ScratchDir::new("sz-limit");
        let tight = SevenzRust {
            threads: 1,
            memory_limit_kib: 1,
        };
        let source = fixture(&dir, Blocks::Whole);
        let outcome = tight.open(source).and_then(|mut opened| {
            let mut sink = Collect::new();
            opened.extract(&[0], &mut sink)
        });
        assert!(outcome.is_err());
        assert_eq!(backend().id(), "sevenz-rust2");
    }

    #[test]
    fn library_errors_map_to_categories() {
        use std::io::ErrorKind;
        let cases = [
            (Error::PasswordRequired, "unsupported"),
            (Error::BadSignature([0; 6]), "unsupported"),
            (Error::ExternalUnsupported, "unsupported"),
            (
                Error::UnsupportedCompressionMethod("x".into()),
                "unsupported",
            ),
            (Error::Unsupported("x".into()), "unsupported"),
            (
                Error::MaybeBadPassword(ErrorKind::InvalidData.into()),
                "unsupported",
            ),
            (Error::ChecksumVerificationFailed, "corrupt"),
            (Error::NextHeaderCrcMismatch, "corrupt"),
            (Error::BadTerminatedUnpackInfo, "corrupt"),
            (Error::BadTerminatedHeader(1), "corrupt"),
            (
                Error::MaxMemLimited {
                    max_kb: 1,
                    actaul_kb: 2,
                },
                "limit",
            ),
            (Error::Other("x".into()), "corrupt"),
            (
                Error::Other("cannot allocate the name index".into()),
                "limit",
            ),
            (Error::FileNotFound, "other"),
            (
                Error::Io(ErrorKind::UnexpectedEof.into(), "x".into()),
                "corrupt",
            ),
            (
                Error::FileOpen(ErrorKind::NotFound.into(), "f".into()),
                "other",
            ),
        ];
        for (error, category) in cases {
            let shown = format!("{error}");
            assert_eq!(map_error(error).category(), category, "{shown}");
        }
    }
}
