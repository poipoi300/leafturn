//! The reader sniffs a bounded head locally, then hands SVG to the codec worker.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use lt_format_api::{
    ByteSource, FormatProvider, ProbeResult, ProviderError, ProviderInfo, Session,
};
use lt_format_api::{
    DecodeRequest, DecodeTarget, Description, FrameShape, FrameSink, Limit, ReadError,
};
use lt_format_host::worker::{WorkerProvider, WorkerSession, WorkerSpec};
use lt_image::{MAX_SVG_BYTES, MAX_SVG_FRAME_BYTES, MAX_SVG_TRANSFER_BYTES, SvgProvider};

/// Poll step while the worker finishes its launch or replacement hello.
const RESTART_POLL: Duration = Duration::from_millis(25);

#[derive(Default)]
pub(super) struct SvgWorker(lt_image::SvgProvider);

impl FormatProvider for SvgWorker {
    fn info(&self) -> &ProviderInfo {
        self.0.info()
    }

    fn probe(&mut self, head: &[u8], name: Option<&str>) -> Result<ProbeResult, ProviderError> {
        self.0.probe(head, name)
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        Ok(Box::new(open_in(worker()?, source)?))
    }
}

fn open_in(
    worker: &WorkerProvider,
    source: Box<dyn ByteSource>,
) -> Result<SvgSession, ProviderError> {
    if source.len().is_some_and(|bytes| bytes > MAX_SVG_BYTES) {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    let source = SpoolSource(Arc::new(Mutex::new(source)));
    let open = || worker.open_with_grants(Box::new(source.clone()), Default::default());
    let session = match open() {
        Err(ProviderError::WorkerGone) => {
            wait_for_worker(|| worker.restart_pending())?;
            open()
        }
        result => result,
    }?;
    Ok(SvgSession {
        session,
        frame: None,
    })
}

/// Waits for a launch or replacement before a call is retried once. All
/// sessions share one worker, whose calls fail fast with `WorkerGone` while
/// the supervisor launches it or replaces it after any session's failure.
/// Backoff and hello deadlines bound the wait.
fn wait_for_worker(pending: impl Fn() -> Result<bool, ProviderError>) -> Result<(), ProviderError> {
    while pending()? {
        std::thread::sleep(RESTART_POLL);
    }
    Ok(())
}

fn worker() -> Result<&'static WorkerProvider, ProviderError> {
    static WORKER: OnceLock<Result<WorkerProvider, ProviderError>> = OnceLock::new();
    WORKER.get_or_init(start).as_ref().map_err(Clone::clone)
}

fn start() -> Result<WorkerProvider, ProviderError> {
    Ok(start_worker(spec(worker_program()?)))
}

fn worker_program() -> Result<PathBuf, ProviderError> {
    let program = std::env::current_exe()
        .map_err(|error| ProviderError::DependencyMissing(error.to_string()))?;
    let worker = program.with_file_name("lt-svg-worker");
    // Cargo may put test executables under deps/ or in the build directory.
    #[cfg(test)]
    let worker = program
        .ancestors()
        .skip(1)
        .map(|directory| directory.join("lt-svg-worker"))
        .find(|candidate| candidate.is_file())
        .unwrap_or(worker);
    Ok(worker)
}

fn spec(program: PathBuf) -> WorkerSpec {
    let mut spec = WorkerSpec::new(program);
    spec.arena_bytes = MAX_SVG_FRAME_BYTES;
    spec.spool_bytes = MAX_SVG_BYTES;
    spec.transient_output_bytes = Some(MAX_SVG_TRANSFER_BYTES);
    spec
}

fn start_worker(spec: WorkerSpec) -> WorkerProvider {
    WorkerProvider::start_bundled_in_background(spec, SvgProvider::default().info().clone())
}

/// Withhold the descriptor so spooling goes through the reader's mount
/// and cancellation checks, even for loose files. Shared so that a retried
/// open can spool the source again.
#[derive(Clone)]
struct SpoolSource(Arc<Mutex<Box<dyn ByteSource>>>);

impl SpoolSource {
    fn source(&self) -> std::sync::MutexGuard<'_, Box<dyn ByteSource>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ByteSource for SpoolSource {
    fn len(&self) -> Option<u64> {
        self.source().len()
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        let read = self.source().read_at(offset, bytes)?;
        if self
            .len()
            .is_some_and(|len| read as u64 > len.saturating_sub(offset))
        {
            return Err(ReadError::BudgetExhausted);
        }
        Ok(read)
    }
}

struct SvgSession {
    session: WorkerSession,
    frame: Option<FrameShape>,
}

impl Session for SvgSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        let description = match self.session.describe() {
            Err(ProviderError::WorkerGone) => {
                wait_for_worker(|| self.session.restart_pending())?;
                self.session.describe()
            }
            result => result,
        }?;
        if !description.vector {
            return Err(ProviderError::OutputRejected(
                "an SVG page must be vector".into(),
            ));
        }
        self.frame = Some(FrameShape {
            width: description.width,
            height: description.height,
            format: description.format,
            alpha: description.alpha,
        });
        Ok(description)
    }

    fn working_set(&self, target: DecodeTarget) -> Option<u64> {
        let mut frame = self.frame?;
        match target {
            DecodeTarget::Full => {}
            DecodeTarget::Scaled(edge) => {
                (frame.width, frame.height) =
                    lt_format_api::vector_size(frame.width, frame.height, edge.max(1));
            }
            DecodeTarget::Region(_) => return None,
        };
        // The worker's address-space limit covers renderer scratch and the
        // arena mapping. The reader charges the largest publication until
        // the supervisor discards its pages. The validated frame has its
        // own reservation.
        self.session
            .transient_output_workspace(frame.frame_bytes()?)
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let mut first = Watched {
            sink: &mut *sink,
            touched: false,
        };
        match self.session.decode(request, &mut first) {
            // Nothing reached the sink, so a fresh attempt cannot mix frames.
            Err(ProviderError::WorkerGone) if !first.touched => {}
            result => return result,
        }
        wait_for_worker(|| self.session.restart_pending())?;
        self.session.decode(request, sink)
    }
}

/// Records whether a decode reached the sink.
struct Watched<'a> {
    sink: &'a mut dyn FrameSink,
    touched: bool,
}

impl FrameSink for Watched<'_> {
    fn reserve(&mut self, shape: FrameShape) -> Result<(), ProviderError> {
        self.touched = true;
        self.sink.reserve(shape)
    }

    fn write_rows(&mut self, first_row: u32, pixels: &[u8]) -> Result<(), ProviderError> {
        self.touched = true;
        self.sink.write_rows(first_row, pixels)
    }

    fn commit(&mut self) -> Result<(), ProviderError> {
        self.touched = true;
        self.sink.commit()
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::os::unix::fs::MetadataExt as _;
    use std::process::Command;
    use std::time::Duration;

    use super::*;
    use lt_format_api::{FrameBuf, OutputContract};
    use lt_format_host::{
        conformance::{decode, frame_hash},
        source::{FileSource, MemorySource},
    };

    const RECT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32">
        <rect x="4" y="3" width="28" height="16" fill="blue" fill-opacity="0.4"/>
    </svg>"#;
    const TEXT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32">
        <text x="4" y="28" font-size="20" font-family="Leafturn SVG Fixture">A</text>
    </svg>"#;
    // The generated test face draws its only glyph as a rectangle from
    // (100, 0) to (700, 700) in a 1,000-unit em.
    const GLYPH: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32">
        <rect x="6" y="14" width="12" height="14"/>
    </svg>"#;
    const FULL: DecodeRequest = DecodeRequest {
        index: 0,
        target: DecodeTarget::Full,
    };

    fn memory(bytes: &[u8]) -> Box<dyn ByteSource> {
        Box::new(MemorySource(bytes.into()))
    }

    #[test]
    fn the_svg_worker_is_confined_and_matches_full_and_scaled_pixels() {
        let fonts = tempfile::tempdir().unwrap();
        fs::write(
            fonts.path().join("fixture.ttf"),
            include_bytes!("../../../fixtures/svg/worker-glyph.ttf"),
        )
        .unwrap();
        let config = fonts.path().join("fonts.conf");
        fs::write(
            &config,
            format!(
                "<fontconfig><dir>{}</dir></fontconfig>",
                fonts.path().display()
            ),
        )
        .unwrap();
        let mut spec = spec(worker_program().unwrap());
        spec.env
            .push(("FONTCONFIG_FILE".into(), config.into_os_string()));
        let mut worker = start_worker(spec);
        wait_for_worker(|| worker.restart_pending()).unwrap();
        let mut worker_session = worker.open(memory(RECT)).unwrap();
        let pid = worker.pid().unwrap();
        assert_ne!(pid, std::process::id());
        let confinement = worker.stats().confinement;
        assert!(confinement.no_new_privs && confinement.seccomp && confinement.landlock_abi >= 1);
        let limits = std::fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
        let address_space = limits
            .lines()
            .find_map(|line| line.strip_prefix("Max address space"))
            .unwrap();
        assert_eq!(
            address_space.split_whitespace().collect::<Vec<_>>(),
            ["1073741824", "1073741824", "bytes"]
        );

        let mut reference = SvgProvider::default();
        let mut reference_session = reference.open(memory(RECT)).unwrap();
        assert_eq!(worker_session.describe(), reference_session.describe());
        for target in [DecodeTarget::Full, DecodeTarget::Scaled(256)] {
            let request = DecodeRequest { target, ..FULL };
            let expected =
                decode(&mut reference, memory(RECT), request, MAX_SVG_FRAME_BYTES).unwrap();
            let actual = decode(&mut worker, memory(RECT), request, MAX_SVG_FRAME_BYTES).unwrap();
            assert_eq!(frame_hash(&actual), frame_hash(&expected));
        }

        let expected = decode(&mut reference, memory(GLYPH), FULL, MAX_SVG_FRAME_BYTES).unwrap();
        let actual = decode(&mut worker, memory(TEXT), FULL, MAX_SVG_FRAME_BYTES).unwrap();
        assert_eq!(
            frame_hash(&actual),
            frame_hash(&expected),
            "SVG text pixels differ"
        );
    }

    #[test]
    fn svg_publications_release_their_pages_before_the_next_chunk() {
        let mut spec = spec(worker_program().unwrap());
        // Distinguish this arena from other workers in the same test process.
        spec.arena_bytes += 4096;
        let arena_bytes = spec.arena_bytes;
        let worker = start_worker(spec);
        wait_for_worker(|| worker.restart_pending()).unwrap();
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="2049" height="2048">
            <rect width="2049" height="2048" fill="blue"/>
        </svg>"#;
        let mut session = worker
            .open_with_grants(memory(svg), Default::default())
            .unwrap();
        let description = session.describe().unwrap();
        let arena = fs::read_dir("/proc/self/fd")
            .unwrap()
            .flatten()
            .find_map(|entry| {
                let path = entry.path();
                let target = path.read_link().ok()?;
                (target.to_str()? == "/memfd:lt-worker-arena (deleted)"
                    && path.metadata().ok()?.len() == arena_bytes)
                    .then(|| File::open(path).unwrap())
            })
            .unwrap();
        let mut sink = ArenaMeter {
            output: FrameBuf::new(
                OutputContract::for_request(&description, 0, FULL.target, MAX_SVG_FRAME_BYTES)
                    .unwrap(),
            ),
            arena,
            peak: session.transient_output_workspace(2049 * 2048 * 4).unwrap(),
            page: session.transient_output_workspace(1).unwrap(),
            row_bytes: 2049 * 4,
            writes: 0,
        };
        session.decode(&FULL, &mut sink).unwrap();
        assert!(sink.writes > 1);
        assert_eq!(sink.arena.metadata().unwrap().blocks(), 0);
        assert!(sink.output.finish().is_ok());
    }

    struct ArenaMeter {
        output: FrameBuf,
        arena: File,
        peak: u64,
        page: u64,
        row_bytes: u64,
        writes: usize,
    }

    impl FrameSink for ArenaMeter {
        fn reserve(&mut self, shape: FrameShape) -> Result<(), ProviderError> {
            self.output.reserve(shape)
        }

        fn write_rows(&mut self, first: u32, pixels: &[u8]) -> Result<(), ProviderError> {
            let resident = self.arena.metadata().unwrap().blocks() * 512;
            let start = u64::from(first) * self.row_bytes;
            let end = start + pixels.len() as u64;
            let span = end.next_multiple_of(self.page) - start / self.page * self.page;
            assert_eq!(resident, span, "only the current publication is backed");
            assert!(resident <= self.peak);
            self.writes += 1;
            self.output.write_rows(first, pixels)
        }

        fn commit(&mut self) -> Result<(), ProviderError> {
            self.output.commit()
        }
    }

    #[test]
    fn a_stalled_svg_decode_is_killed_and_the_session_reopens() {
        let mut spec = spec(worker_program().unwrap());
        spec.deadlines.decode = Duration::from_millis(300);
        let worker = start_worker(spec);
        // The reader's session waits for the first launch and the
        // replacement, which fail fast at the supervisor.
        let mut session = open_in(&worker, memory(RECT)).unwrap();
        let pid = worker.pid().unwrap();
        let description = session.describe().unwrap();
        let contract =
            OutputContract::for_request(&description, 0, FULL.target, MAX_SVG_FRAME_BYTES).unwrap();
        let mut output = FrameBuf::new(contract);
        assert!(
            Command::new("kill")
                .args(["-STOP", &pid.to_string()])
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            session.decode(&FULL, &mut output),
            Err(ProviderError::LimitExceeded(Limit::Deadline))
        );
        assert!(output.finish().is_err());
        assert_eq!(worker.pid(), None);
        let mut output = FrameBuf::new(contract);
        session.decode(&FULL, &mut output).unwrap();
        let frame = output.finish().unwrap();
        let expected = decode(
            &mut SvgProvider::default(),
            memory(RECT),
            FULL,
            MAX_SVG_FRAME_BYTES,
        )
        .unwrap();
        assert_eq!(frame_hash(&frame), frame_hash(&expected));
        assert_ne!(worker.pid(), Some(pid));
        assert_eq!(worker.stats().spawns, 2);
        assert_eq!(worker.stats().deadline_kills, 1);
    }

    #[test]
    fn a_decode_queued_behind_a_killed_worker_runs_on_its_replacement() {
        let mut spec = spec(worker_program().unwrap());
        spec.deadlines.decode = Duration::from_millis(600);
        let worker = start_worker(spec);
        let mut stalled = open_in(&worker, memory(RECT)).unwrap();
        let mut queued = open_in(&worker, memory(RECT)).unwrap();
        let description = stalled.describe().unwrap();
        assert_eq!(queued.describe().unwrap(), description);
        let contract =
            OutputContract::for_request(&description, 0, FULL.target, MAX_SVG_FRAME_BYTES).unwrap();
        let pid = worker.pid().unwrap();
        assert!(
            Command::new("kill")
                .args(["-STOP", &pid.to_string()])
                .status()
                .unwrap()
                .success()
        );
        let run = |session: &mut SvgSession| {
            let mut output = FrameBuf::new(contract);
            session
                .decode(&FULL, &mut output)
                .map(|()| output.finish().unwrap())
        };
        let outcomes = std::thread::scope(|scope| {
            let first = scope.spawn(|| run(&mut stalled));
            // Whichever decode reaches the stopped worker first is killed.
            // The other waits for the supervisor and finds the worker gone
            // when it gets its turn.
            std::thread::sleep(Duration::from_millis(200));
            let second = run(&mut queued);
            (first.join().unwrap(), second)
        });
        let (frame, killed) = match outcomes {
            (Ok(frame), Err(error)) | (Err(error), Ok(frame)) => (frame, error),
            (first, second) => panic!(
                "expected one killed and one rendered decode, got {:?} and {:?}",
                first.err(),
                second.err()
            ),
        };
        assert_eq!(killed, ProviderError::LimitExceeded(Limit::Deadline));
        let expected = decode(
            &mut SvgProvider::default(),
            memory(RECT),
            FULL,
            MAX_SVG_FRAME_BYTES,
        )
        .unwrap();
        assert_eq!(frame_hash(&frame), frame_hash(&expected));
        assert_eq!(worker.stats().spawns, 2);
    }

    #[test]
    fn a_failed_svg_worker_launch_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("lt-svg-worker");
        let mut spec = spec(missing.clone());
        spec.backoff = vec![Duration::from_millis(300); 2];
        let mut worker = start_worker(spec);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while worker.stats().failures == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the launch did not fail"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(
            worker.open(memory(RECT)),
            Err(ProviderError::WorkerGone)
        ));
        assert_eq!(worker.stats().failures, 1);
        std::os::unix::fs::symlink(worker_program().unwrap(), missing).unwrap();
        assert!(open_in(&worker, memory(RECT)).is_ok());
    }

    #[test]
    fn an_svg_publication_over_the_host_limit_fails_the_decode() {
        let mut spec = spec(worker_program().unwrap());
        spec.transient_output_bytes = Some(32);
        let mut worker = start_worker(spec);
        wait_for_worker(|| worker.restart_pending()).unwrap();
        let result = decode(&mut worker, memory(RECT), FULL, MAX_SVG_FRAME_BYTES);
        assert!(result.is_err());
        assert_eq!(worker.pid(), None);
        assert!(worker.stats().failures > 0);
    }

    #[test]
    fn spooling_rejects_an_svg_that_grew_past_its_reserved_length() {
        use std::io::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("page.svg");
        std::fs::write(&path, RECT).unwrap();
        let source = FileSource::open(&path).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        let result = SvgWorker::default().open(Box::new(source));
        assert!(matches!(
            result,
            Err(ProviderError::LimitExceeded(Limit::ReadBytes))
        ));
    }
}
