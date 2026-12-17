//! Work and cancellation on the same cursor used by the confined 7z worker.

use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use lt_format_host::source::{FileSource, MemorySource, MeteredSource};

use super::envelope::{Coder, Envelope, EnvelopeSource, Packed};
use super::*;

struct Zeroes(u64);

impl ByteSource for Zeroes {
    fn len(&self) -> Option<u64> {
        Some(self.0)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        let size = buf
            .len()
            .min(usize::try_from(self.0.saturating_sub(offset)).unwrap());
        buf[..size].fill(0);
        Ok(size)
    }
}

fn solid_copy(members: &[u64]) -> EnvelopeSource {
    let size = members.iter().sum();
    let coder = Coder {
        id: &[0],
        properties: &[],
        unpack_size: size,
    };
    EnvelopeSource::new(
        Packed::Live {
            source: Arc::new(Mutex::new(Box::new(Zeroes(size)))),
            budget: Arc::new(AtomicU64::new(u64::MAX)),
            start: 0,
        },
        size,
        Envelope::new(&[coder], size, members, 0),
    )
    .unwrap()
}

#[test]
fn reads_past_the_old_packed_and_expanded_solid_limits() {
    let source = solid_copy(&[24 << 20, 24 << 20, 24 << 20, 2]);
    let mut session = SevenzSession::open(Box::new(source)).unwrap();
    assert_eq!(session.read_member(3, 2), Ok(vec![0; 2]));
}

#[test]
fn refuses_large_solid_groups_before_expanding_them() {
    let source = solid_copy(&[2, 2 << 30]);
    let mut session = SevenzSession::open(Box::new(source)).unwrap();
    assert_eq!(
        session.read_member(0, 2),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
}

#[test]
fn a_spent_read_budget_does_not_reject_already_buffered_bytes() {
    let source = || Box::new(solid_copy(&[2, 2]));
    let (metered, meter) = MeteredSource::new(source(), u64::MAX);
    SevenzSession::open(Box::new(metered)).unwrap();
    let budget = meter.bytes() + 4;
    let (metered, meter) = MeteredSource::new(source(), budget);
    let mut session = SevenzSession::open(Box::new(metered)).unwrap();
    assert_eq!(session.read_member(1, 2), Ok(vec![0; 2]));
    assert_eq!(meter.bytes(), budget);
}

#[derive(Default)]
struct SeekWitness {
    started: Option<Instant>,
    first_data: Option<Instant>,
    cancel_after_first: bool,
    bytes_read: usize,
}

struct ObservedSource {
    inner: Box<dyn ByteSource>,
    witness: Arc<Mutex<SeekWitness>>,
}

impl ByteSource for ObservedSource {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        let mut witness = self.witness.lock().unwrap();
        if buf.is_empty() && witness.cancel_after_first && witness.first_data.is_some() {
            return Err(ReadError::Cancelled);
        }
        let count = self.inner.read_at(offset, buf)?;
        if count != 0 && witness.started.is_some() {
            witness.first_data.get_or_insert_with(Instant::now);
            witness.bytes_read += count;
        }
        Ok(count)
    }
}

fn observe(source: impl ByteSource + 'static) -> (SevenzSession, Arc<Mutex<SeekWitness>>) {
    let witness = Arc::new(Mutex::new(SeekWitness::default()));
    let source = ObservedSource {
        inner: Box::new(source),
        witness: Arc::clone(&witness),
    };
    (SevenzSession::open(Box::new(source)).unwrap(), witness)
}

fn start_seek(witness: &Mutex<SeekWitness>, cancel_after_first: bool) {
    *witness.lock().unwrap() = SeekWitness {
        started: Some(Instant::now()),
        first_data: None,
        cancel_after_first,
        bytes_read: 0,
    };
}

#[test]
fn reports_cancellation_while_reads_are_satisfied_from_the_packed_buffer() {
    let size = 2 * READ_CHUNK;
    let archive = include_bytes!("../../tests/fixtures/cursor-cancel.7z").as_slice();
    let (mut session, witness) = observe(MemorySource(archive.into()));
    let packed = usize::try_from(session.archive.pack_sizes()[0]).unwrap();
    assert!(packed < READ_CHUNK as usize);
    start_seek(&witness, true);
    assert_eq!(session.read_member(0, size), Err(ProviderError::Cancelled));
    assert_eq!(witness.lock().unwrap().bytes_read, packed);
    assert!(session.cursor.is_none());
    start_seek(&witness, false);
    assert_eq!(session.read_member(0, size), Ok(vec![0; size as usize]));
}

#[test]
#[ignore = "requires full Spike C archives in LEAFTURN_SOLID_FIXTURES"]
fn full_solid_cursors_expand_once_and_check_the_source_during_a_seek() {
    let root = std::env::var_os("LEAFTURN_SOLID_FIXTURES").expect("full fixture directory");
    const MEMBER_BYTES: u32 = 2_621_440;
    for (name, block_count) in [("solid-1g.7z", 1), ("solid-1g-blocks.7z", 17)] {
        let path = Path::new(&root).join(name);
        let file = || FileSource::open(&path).unwrap();
        let (mut session, witness) = observe(file());
        assert_eq!(session.archive.blocks.len(), block_count);
        let starts = &session.archive.stream_map.block_first_file_index;
        let ends = starts
            .iter()
            .copied()
            .skip(1)
            .chain([session.archive.files.len()]);
        let spans: Vec<_> = starts
            .iter()
            .copied()
            .zip(ends)
            .map(|(start, end)| start..end)
            .collect();
        assert_eq!(spans.iter().map(std::ops::Range::len).sum::<usize>(), 410);

        let last = u64::try_from(spans.last().unwrap().end - 1).unwrap();
        start_seek(&witness, true);
        assert_eq!(
            session.read_member(last, MEMBER_BYTES),
            Err(ProviderError::Cancelled)
        );
        let cancelled = Instant::now();
        let observed = witness.lock().unwrap();
        let first_data = observed.first_data.unwrap();
        let first_progress = first_data - observed.started.unwrap();
        let cancel_ack = cancelled - first_data;
        drop(observed);
        assert!(
            first_progress <= Duration::from_millis(250),
            "{name}: first packed read {first_progress:?}"
        );
        assert!(
            cancel_ack <= Duration::from_millis(50),
            "{name}: direct cancel {cancel_ack:?}"
        );
        start_seek(&witness, false);

        let mut baseline = SevenzSession::open(Box::new(file())).unwrap();
        for span in spans {
            // Three separate API calls spanning one restart group. Enter a fresh
            // block at its first member, skip the middle, and reach the end.
            for index in [span.start, span.start.midpoint(span.end - 1), span.end - 1] {
                let bytes = session.read_member(index as u64, MEMBER_BYTES).unwrap();
                assert_eq!(bytes.len(), MEMBER_BYTES as usize);
            }
            baseline
                .read_member((span.end - 1) as u64, MEMBER_BYTES)
                .unwrap();
        }
        let expanded = session.decoded_for_tests;
        let one_pass = baseline.decoded_for_tests;
        assert_eq!(one_pass, 410 * u64::from(MEMBER_BYTES));
        assert!(
            expanded * 100 <= one_pass * 115,
            "{name}: {expanded} vs. {one_pass}"
        );
        eprintln!(
            "{name}: {expanded}/{one_pass} expanded bytes, first packed read {first_progress:?}, direct cancel {cancel_ack:?}"
        );
    }
}
