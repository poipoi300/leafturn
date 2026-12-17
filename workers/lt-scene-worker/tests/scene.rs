//! Conformance and adversarial tests for the 3D scene (GLB/glTF) native worker.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lt_command::CommandId;
use lt_format_api::scene::MAX_SCENE_EDGE;
use lt_format_api::{
    AlphaMode, DecodeRequest, DecodeTarget, FormatProvider, FrameShape, FrameSink, Limit,
    MediaClass, PageView, PixelFormat, ProviderError, Region, SceneTick, Session,
};
use lt_format_host::scene::{SceneError, SceneStream, grant_source, scene_tick};
use lt_format_host::source::MemorySource;
use lt_format_host::worker::{WorkerProvider, WorkerSpec};
use lt_scene_worker::{
    BACKGROUND, Camera, Gpu, MAX_BUFFER_COUNT, MAX_MESHES, MAX_NODES, MAX_TEXTURES, Renderer,
    parse, render,
};

mod support;
use serde_json::json;
use support::{
    cube_bin, cube_data_uri_gltf, cube_glb, cube_gltf, cube_gltf_with_image_uri,
    cube_gltf_with_uri, cyclic_glb, diamond_dag_glb, glb, huge_scale_glb, indexed_triangle_glb,
    nan_glb,
};

fn format_worker_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_lt-scene-worker"))
}

fn stream_worker_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_lt-scene-stream"))
}

#[cfg(feature = "fixtures")]
fn fault_worker_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_lt-scene-fault"))
}

fn start_format_worker() -> WorkerProvider {
    let mut spec = WorkerSpec::new(format_worker_path());
    spec.memory_bytes = Some(2 << 30);
    spec.backoff = vec![
        Duration::from_millis(20),
        Duration::from_millis(50),
        Duration::from_millis(100),
    ];
    WorkerProvider::start(spec).expect("start lt-scene-worker")
}

#[derive(Debug, Default)]
struct MemorySink {
    shape: Option<FrameShape>,
    pixels: Vec<u8>,
    committed: bool,
}

impl FrameSink for MemorySink {
    fn reserve(&mut self, shape: FrameShape) -> Result<(), ProviderError> {
        let len = usize::try_from(
            shape
                .frame_bytes()
                .ok_or(ProviderError::LimitExceeded(Limit::OutputBytes))?,
        )
        .map_err(|_| ProviderError::LimitExceeded(Limit::OutputBytes))?;
        self.shape = Some(shape);
        self.pixels = vec![0; len];
        Ok(())
    }

    fn write_rows(&mut self, first_row: u32, pixels: &[u8]) -> Result<(), ProviderError> {
        let shape = self
            .shape
            .ok_or_else(|| ProviderError::OutputRejected("write before reserve".into()))?;
        let row = usize::try_from(shape.row_bytes().unwrap_or(0)).unwrap_or(0);
        let start = (first_row as usize) * row;
        self.pixels[start..start + pixels.len()].copy_from_slice(pixels);
        Ok(())
    }

    fn commit(&mut self) -> Result<(), ProviderError> {
        self.committed = true;
        Ok(())
    }
}

/// Waits until a replacement worker has said hello.
fn wait_for_restart(provider: &WorkerProvider) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while provider.restart_pending().unwrap() {
        assert!(
            std::time::Instant::now() < deadline,
            "the worker did not restart"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn mem_source(bytes: Vec<u8>) -> MemorySource {
    MemorySource(Arc::from(bytes))
}

fn decode_preview(
    provider: &mut WorkerProvider,
    bytes: Vec<u8>,
    target: DecodeTarget,
) -> Result<(MemorySink, lt_format_api::Description), ProviderError> {
    let mut session = provider.open(Box::new(mem_source(bytes)))?;
    decode_session(&mut *session, target)
}

fn decode_session(
    session: &mut dyn Session,
    target: DecodeTarget,
) -> Result<(MemorySink, lt_format_api::Description), ProviderError> {
    let desc = session.describe()?;
    let mut sink = MemorySink::default();
    session.decode(&DecodeRequest { index: 0, target }, &mut sink)?;
    Ok((sink, desc))
}

fn non_background_count(pixels: &[u8], bgra: bool) -> usize {
    let bg = if bgra {
        [BACKGROUND[2], BACKGROUND[1], BACKGROUND[0], 255]
    } else {
        [BACKGROUND[0], BACKGROUND[1], BACKGROUND[2], 255]
    };
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| **pixel != bg)
        .count()
}

fn foreground_centroid(pixels: &[u8], width: u32, height: u32, bgra: bool) -> (f32, f32) {
    let bg = if bgra {
        [BACKGROUND[2], BACKGROUND[1], BACKGROUND[0], 255]
    } else {
        [BACKGROUND[0], BACKGROUND[1], BACKGROUND[2], 255]
    };
    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    let mut count = 0_u64;
    for y in 0..height {
        for x in 0..width {
            let start = ((y * width + x) * 4) as usize;
            if pixels[start..start + 4] != bg {
                sum_x += f64::from(x);
                sum_y += f64::from(y);
                count += 1;
            }
        }
    }
    assert!(count > 0, "expected foreground pixels");
    #[allow(clippy::cast_possible_truncation)]
    ((sum_x / count as f64) as f32, (sum_y / count as f64) as f32)
}

fn tick(viewport: u32) -> SceneTick {
    SceneTick {
        dt_ms: 16,
        viewport_w: viewport,
        viewport_h: viewport,
        ..SceneTick::default()
    }
}

#[test]
fn preview_obeys_host_output_contract() {
    use lt_format_host::conformance::{decode, probe_is_pure};

    let mut provider = start_format_worker();
    let bytes = cube_glb();
    assert_eq!(
        probe_is_pure(&mut provider, &bytes[..64], Some("cube.glb"))
            .unwrap()
            .media,
        MediaClass::Model3d
    );
    for (target, edge) in [
        (DecodeTarget::Scaled(512), 512),
        (DecodeTarget::Scaled(1024), 512),
        (DecodeTarget::Full, 512),
    ] {
        let frame = decode(
            &mut provider,
            Box::new(mem_source(bytes.clone())),
            DecodeRequest { index: 0, target },
            512 * 512 * 4,
        )
        .unwrap();
        assert_eq!((frame.shape.width, frame.shape.height), (edge, edge));
    }
}

#[test]
fn glb_and_gltf_open_as_pages_with_bounded_still_preview() {
    let mut provider = start_format_worker();
    let info = provider.info();
    assert_eq!(info.id, "org.leafturn.scene");
    assert_eq!(info.media, vec![MediaClass::Model3d]);
    assert_eq!(info.extensions, vec!["glb", "gltf"]);

    // Probe checks: magic GLB, named glTF JSON, unnamed glTF JSON, and non-glTF bytes.
    let glb_bytes = cube_glb();
    let probe_glb = provider.probe(&glb_bytes[..64], Some("cube.glb")).unwrap();
    assert_eq!(probe_glb.score, 90);
    assert_eq!(probe_glb.media, MediaClass::Model3d);

    let (gltf_bytes, bin_bytes) = cube_gltf();
    let probe_gltf = provider.probe(&gltf_bytes, Some("cube.gltf")).unwrap();
    assert_eq!(probe_gltf.score, 80);
    let probe_unnamed = provider.probe(&gltf_bytes, None).unwrap();
    assert_eq!(probe_unnamed.score, 40);
    let probe_other = provider
        .probe(b"not a scene at all", Some("foo.png"))
        .unwrap();
    assert_eq!(probe_other.score, 0);

    // Full still preview of GLB.
    let (full_sink, desc) =
        decode_preview(&mut provider, glb_bytes.clone(), DecodeTarget::Full).unwrap();
    assert!(full_sink.committed);
    assert_eq!(desc.width, MAX_SCENE_EDGE);
    assert_eq!(desc.height, MAX_SCENE_EDGE);
    assert_eq!(desc.format, PixelFormat::Rgba8);
    assert_eq!(desc.alpha, AlphaMode::Opaque);
    assert_eq!(desc.page_count, 0);
    assert_eq!(desc.orientation, 0);
    assert_eq!(desc.color, lt_format_api::ColorInfo::default());
    assert!(non_background_count(&full_sink.pixels, false) > 400);
    assert!(
        full_sink
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[3] == 255)
    );

    let scene_session = provider
        .open_with_grants(Box::new(mem_source(glb_bytes.clone())), BTreeMap::new())
        .unwrap();
    let bounds = scene_session.scene_bounds().expect("scene bounds reported");
    assert_eq!(bounds.triangles, 12);
    assert_eq!(bounds.meshes, 1);
    assert_eq!(bounds.nodes, 1);
    assert_eq!((bounds.min_x, bounds.max_x), (-1000, 1000));

    // Scaled preview (clamped to 512).
    let (scaled_sink, _) =
        decode_preview(&mut provider, glb_bytes.clone(), DecodeTarget::Scaled(48)).unwrap();
    assert_eq!(scaled_sink.shape.unwrap().width, 48);
    assert!(non_background_count(&scaled_sink.pixels, false) > 100);

    // Unsupported decode modes fail cleanly.
    assert!(matches!(
        decode_preview(&mut provider, glb_bytes.clone(), DecodeTarget::Scaled(0)),
        Err(ProviderError::OutputRejected(_))
    ));
    let mut session = provider.open(Box::new(mem_source(glb_bytes))).unwrap();
    let mut sink = MemorySink::default();
    assert!(matches!(
        session.decode(
            &DecodeRequest {
                index: 1,
                target: DecodeTarget::Full,
            },
            &mut sink,
        ),
        Err(ProviderError::OutputRejected(_))
    ));
    assert_eq!(
        session.decode(
            &DecodeRequest {
                index: 0,
                target: DecodeTarget::Region(Region {
                    x: 0,
                    y: 0,
                    width: 8,
                    height: 8,
                }),
            },
            &mut sink,
        ),
        Err(ProviderError::Unsupported)
    );
    assert_eq!(session.list(0, 10), Err(ProviderError::Unsupported));
    assert_eq!(session.page_geometry(0), Err(ProviderError::Unsupported));
    assert_eq!(
        session.decode_view(
            &PageView {
                index: 0,
                edge: MAX_SCENE_EDGE,
                window: Region {
                    x: 0,
                    y: 0,
                    width: 8,
                    height: 8,
                },
            },
            &mut sink,
        ),
        Err(ProviderError::Unsupported)
    );
    assert_eq!(session.outline(0, 10), Err(ProviderError::Unsupported));
    assert_eq!(session.describe().unwrap(), desc);

    // Indexed triangle with material baseColorFactor opens cleanly too.
    let (tri_sink, _) =
        decode_preview(&mut provider, indexed_triangle_glb(), DecodeTarget::Full).unwrap();
    assert!(non_background_count(&tri_sink.pixels, false) > 50);

    // glTF with granted external ByteSource renders identically to the GLB.
    let mut grants = BTreeMap::new();
    grant_source(&mut grants, "./cube.bin", &mem_source(bin_bytes), 1 << 20).unwrap();
    let mut gltf_session = provider
        .open_with_grants(Box::new(mem_source(gltf_bytes)), grants)
        .unwrap();
    let (gltf_sink, _) = decode_session(&mut gltf_session, DecodeTarget::Full).unwrap();
    assert_eq!(gltf_sink.pixels, full_sink.pixels);

    // glTF with inline data: URI (> 1024 chars) renders identically with zero grants.
    let (data_sink, _) =
        decode_preview(&mut provider, cube_data_uri_gltf(), DecodeTarget::Full).unwrap();
    assert_eq!(data_sink.pixels, full_sink.pixels);
}

#[test]
fn interactive_ticks_drive_orbit_zoom_pan_reset_and_respect_current_page() {
    let mut stream = SceneStream::open(
        &stream_worker_path(),
        &cube_glb(),
        "cube.glb",
        BTreeMap::new(),
    )
    .expect("open scene stream");
    assert_eq!(stream.info().container, "gltf");
    assert_eq!(stream.bounds().unwrap().triangles, 12);
    assert!(stream.is_current());

    // Zero frames emitted while idle with no Tick.
    stream.expect_silent(Duration::from_millis(80)).unwrap();

    // Inactive page: zero ticks sent via dispatch_command; direct tick fails with Inactive.
    stream.set_current(false);
    assert!(!stream.is_current());
    assert_eq!(
        stream
            .dispatch_command(CommandId::SceneOrbitRight, 96, 96)
            .unwrap(),
        None
    );
    assert!(matches!(stream.tick(tick(96)), Err(SceneError::Inactive)));
    stream.expect_silent(Duration::from_millis(50)).unwrap();

    // Active page: render initial framed view.
    stream.set_current(true);
    let initial = stream.tick(tick(96)).unwrap();
    let initial_cov = non_background_count(&initial, true);
    assert!(
        initial_cov > 400,
        "initial coverage too small: {initial_cov}"
    );

    // Orbit 180° around Y: reveals opposite cube faces (visibly distinct pixels).
    let orbited = stream
        .tick(SceneTick {
            orbit_yaw: 180_000,
            ..tick(96)
        })
        .unwrap();
    assert_ne!(orbited, initial, "orbit must change rendered pixels");
    assert!(non_background_count(&orbited, true) > 400);

    // Reset restores exact initial framing pixels.
    let reset = stream
        .tick(SceneTick {
            reset: true,
            ..tick(96)
        })
        .unwrap();
    assert_eq!(reset, initial, "reset must restore exact initial framing");

    // Zoom in increases projected foreground pixel coverage; zoom out decreases it.
    let zoomed_in = stream
        .tick(SceneTick {
            zoom: 450,
            ..tick(96)
        })
        .unwrap();
    let zoomed_in_cov = non_background_count(&zoomed_in, true);
    assert!(
        zoomed_in_cov > initial_cov,
        "zoom in should enlarge cube: {zoomed_in_cov} vs {initial_cov}"
    );
    let zoomed_out = stream
        .tick(SceneTick {
            reset: true,
            zoom: -600,
            ..tick(96)
        })
        .unwrap();
    let zoomed_out_cov = non_background_count(&zoomed_out, true);
    assert!(
        zoomed_out_cov < initial_cov,
        "zoom out should shrink cube: {zoomed_out_cov} vs {initial_cov}"
    );

    // Pan shifts foreground centroid horizontally and vertically.
    let (cx0, cy0) = foreground_centroid(&initial, 96, 96, true);
    let panned_x = stream
        .tick(SceneTick {
            reset: true,
            pan_x: 1_500,
            ..tick(96)
        })
        .unwrap();
    let (cx1, _) = foreground_centroid(&panned_x, 96, 96, true);
    assert!(
        (cx1 - cx0).abs() > 8.0,
        "horizontal pan should shift centroid: {cx0} -> {cx1}"
    );
    let panned_y = stream
        .tick(SceneTick {
            reset: true,
            pan_y: 1_500,
            ..tick(96)
        })
        .unwrap();
    let (_, cy1) = foreground_centroid(&panned_y, 96, 96, true);
    assert!(
        (cy1 - cy0).abs() > 8.0,
        "vertical pan should shift centroid: {cy0} -> {cy1}"
    );

    // Wire all 11 standard scene commands through dispatch_command.
    assert_eq!(
        stream
            .dispatch_command(CommandId::NextPage, 96, 96)
            .unwrap(),
        None
    );
    let reset_via_cmd = stream
        .dispatch_command(CommandId::SceneCameraReset, 96, 96)
        .unwrap()
        .expect("scene reset produces a frame");
    assert_eq!(reset_via_cmd, initial);
    for command in [
        CommandId::SceneOrbitLeft,
        CommandId::SceneOrbitRight,
        CommandId::SceneOrbitUp,
        CommandId::SceneOrbitDown,
        CommandId::ScenePanLeft,
        CommandId::ScenePanRight,
        CommandId::ScenePanUp,
        CommandId::ScenePanDown,
        CommandId::SceneZoomIn,
        CommandId::SceneZoomOut,
    ] {
        assert!(scene_tick(command, 64, 64).is_some());
        let frame = stream
            .dispatch_command(command, 64, 64)
            .unwrap()
            .expect("scene command produces a frame");
        assert_eq!(frame.len(), 64 * 64 * 4);
    }

    // Out-of-bounds tick is rejected without killing the stream.
    assert!(matches!(
        stream.tick(SceneTick {
            viewport_w: 1024,
            viewport_h: 64,
            ..tick(64)
        }),
        Err(SceneError::Provider(ProviderError::LimitExceeded(
            Limit::OutputBytes
        )))
    ));
}

#[test]
fn external_buffer_grants_are_strictly_enforced() {
    let mut provider = start_format_worker();

    // Create a real file on disk to prove the worker can never touch it directly.
    let dir = tempfile::tempdir().unwrap();
    let secret_path = dir.path().join("cube.bin");
    std::fs::write(&secret_path, cube_bin()).unwrap();

    // Host grant_source rejects unsafe URIs and oversized sources.
    let mut bad_grants = BTreeMap::new();
    for bad in [
        "../escape.bin",
        "/etc/passwd",
        "file:///etc/passwd",
        "http://example.com/a.bin",
        "data:application/octet-stream;base64,AQID",
    ] {
        assert!(
            grant_source(&mut bad_grants, bad, &mem_source(vec![1, 2, 3]), 1024).is_err(),
            "grant_source must reject {bad}"
        );
    }
    assert!(matches!(
        grant_source(&mut bad_grants, "big.bin", &mem_source(vec![0; 128]), 64),
        Err(ProviderError::LimitExceeded(Limit::ReadBytes))
    ));

    // Granted relative subdirectory buffer works in both lt:format and lt:stream@1.
    let (sub_gltf, bin) = cube_gltf_with_uri("sub/cube.bin");
    let mut format_grants = BTreeMap::new();
    grant_source(
        &mut format_grants,
        "sub/cube.bin",
        &mem_source(bin.clone()),
        1 << 20,
    )
    .unwrap();
    assert!(
        provider
            .open_with_grants(Box::new(mem_source(sub_gltf.clone())), format_grants)
            .is_ok()
    );

    let mut stream_grants = BTreeMap::new();
    grant_source(
        &mut stream_grants,
        "sub/cube.bin",
        &mem_source(bin.clone()),
        1 << 20,
    )
    .unwrap();
    let mut stream =
        SceneStream::open(&stream_worker_path(), &sub_gltf, "cube.gltf", stream_grants)
            .expect("granted external buffer opens in stream");
    let frame = stream.tick(tick(64)).unwrap();
    assert!(non_background_count(&frame, true) > 100);

    // Granted external image URI succeeds; ungranted or hostile image URI fails.
    let (img_gltf, bin) = cube_gltf_with_image_uri("tex/albedo.png");
    let mut img_grants = BTreeMap::new();
    grant_source(&mut img_grants, "cube.bin", &mem_source(bin), 1 << 20).unwrap();
    grant_source(
        &mut img_grants,
        "tex/albedo.png",
        &mem_source(vec![0x89, b'P', b'N', b'G']),
        1 << 20,
    )
    .unwrap();
    assert!(
        provider
            .open_with_grants(Box::new(mem_source(img_gltf.clone())), img_grants)
            .is_ok()
    );

    // Ungranted image fails.
    assert!(matches!(
        decode_preview(&mut provider, img_gltf, DecodeTarget::Full),
        Err(ProviderError::Corrupt(_))
    ));

    // Ungranted relative URI, traversal, absolute path to real file, file://, http(s)://,
    // percent-encoded traversal, and oversized data: URI all fail strictly!
    let abs_uri = secret_path.to_str().unwrap().to_owned();
    let file_uri = format!("file://{abs_uri}");
    let huge_data_uri = format!(
        "data:application/octet-stream;base64,{}",
        "AAAA".repeat((lt_format_api::scene::MAX_DATA_URI / 3) + 4)
    );
    for hostile_uri in [
        "cube.bin".to_owned(),
        "../escape.bin".to_owned(),
        "..%2Fescape.bin".to_owned(),
        "/etc/passwd".to_owned(),
        abs_uri,
        file_uri,
        "http://example.invalid/cube.bin".to_owned(),
        "https://example.invalid/cube.bin".to_owned(),
        huge_data_uri,
    ] {
        let (doc, _) = cube_gltf_with_uri(&hostile_uri);
        let format_res = decode_preview(&mut provider, doc.clone(), DecodeTarget::Full);
        assert!(
            matches!(
                format_res,
                Err(ProviderError::Corrupt(_) | ProviderError::LimitExceeded(Limit::ReadBytes))
            ),
            "lt:format must reject {hostile_uri}, got {format_res:?}"
        );
        let stream_res =
            SceneStream::open(&stream_worker_path(), &doc, "hostile.gltf", BTreeMap::new());
        assert!(
            matches!(
                stream_res,
                Err(SceneError::Provider(
                    ProviderError::Corrupt(_) | ProviderError::LimitExceeded(Limit::ReadBytes)
                ))
            ),
            "lt:stream must reject {hostile_uri}"
        );
    }
}

#[test]
fn malformed_glbs_fail_cleanly() {
    let mut provider = start_format_worker();

    // Truncated, bad magic/version, NaN, huge scale, cyclic node graph, diamond DAG.
    let hostile_docs: Vec<(&str, Vec<u8>)> = vec![
        ("truncated header", b"glTF\x02\x00".to_vec()),
        ("wrong glb version", {
            let mut b = cube_glb();
            b[4..8].copy_from_slice(&1_u32.to_le_bytes());
            b
        }),
        ("truncated body", {
            let mut b = cube_glb();
            b.truncate(b.len() - 10);
            b
        }),
        ("corrupt json", glb("{not json", &[])),
        ("nan vertex", nan_glb()),
        ("huge scale", huge_scale_glb()),
        ("cyclic node graph", cyclic_glb()),
        ("diamond dag", diamond_dag_glb()),
    ];
    for (label, bytes) in hostile_docs {
        let err = decode_preview(&mut provider, bytes.clone(), DecodeTarget::Full).unwrap_err();
        assert!(
            matches!(err, ProviderError::Corrupt(_) | ProviderError::Truncated),
            "{label}: unexpected {err:?}"
        );
        let stream_err =
            SceneStream::open(&stream_worker_path(), &bytes, "bad.glb", BTreeMap::new());
        assert!(
            matches!(
                stream_err,
                Err(SceneError::Provider(
                    ProviderError::Corrupt(_) | ProviderError::Truncated
                ))
            ),
            "{label}: stream did not fail cleanly"
        );
    }
}

#[test]
fn grants_and_bounds_follow_each_session_across_restart() {
    let mut spec = WorkerSpec::new(format_worker_path());
    spec.backoff = vec![Duration::ZERO];
    let mut provider = WorkerProvider::start(spec).unwrap();
    let uri = "cube%25%3F%23.bin";
    let (doc, bin) = cube_gltf_with_uri(uri);
    let mut twice = bin.clone();
    for coord in twice.as_chunks_mut::<4>().0.iter_mut().take(36 * 3) {
        let value = f32::from_le_bytes(*coord);
        coord.copy_from_slice(&(2.0 * value).to_le_bytes());
    }
    let grants = |bytes| {
        let mut grants = BTreeMap::new();
        grant_source(&mut grants, uri, &mem_source(bytes), 1 << 20).unwrap();
        grants
    };
    let mut stream = SceneStream::open(
        &stream_worker_path(),
        &doc,
        "cube.gltf",
        grants(bin.clone()),
    )
    .unwrap();
    assert_eq!(stream.tick(tick(64)).unwrap().len(), 64 * 64 * 4);

    let mut one = provider
        .open_with_grants(Box::new(mem_source(doc.clone())), grants(bin))
        .unwrap();
    let mut two = provider
        .clone()
        .open_with_grants(Box::new(mem_source(doc.clone())), grants(twice))
        .unwrap();
    assert!(matches!(
        provider.open(Box::new(mem_source(doc))),
        Err(ProviderError::Corrupt(_))
    ));
    assert_eq!(one.scene_bounds().unwrap().max_x, 1000);
    assert_eq!(two.scene_bounds().unwrap().max_x, 2000);

    let pid = provider.pid().unwrap();
    // SAFETY: this test owns the worker process and SIGKILL sends it no data.
    assert_eq!(unsafe { libc::kill(pid.cast_signed(), libc::SIGKILL) }, 0);
    assert_eq!(one.describe(), Err(ProviderError::WorkerGone));
    // The replacement starts on the supervisor's backoff thread.
    wait_for_restart(&provider);
    one.describe().unwrap();
    two.describe().unwrap();
    assert_ne!(provider.pid(), Some(pid));
    assert_eq!(one.scene_bounds().unwrap().max_x, 1000);
    assert_eq!(two.scene_bounds().unwrap().max_x, 2000);
}

#[cfg(feature = "fixtures")]
#[test]
fn tickless_unsolicited_frame_kills_worker_immediately() {
    // Path 1: detected during idle silence wait (`expect_silent`).
    let mut faulty = SceneStream::open(
        &fault_worker_path(),
        &cube_glb(),
        "cube.glb",
        BTreeMap::new(),
    )
    .expect("faulty worker completes bind before breaking tick rule");
    let pid = faulty.pid().expect("worker pid before kill");
    let err = faulty.expect_silent(Duration::from_secs(2)).unwrap_err();
    assert!(
        matches!(err, SceneError::TicklessFrame),
        "expected TicklessFrame, got {err:?}"
    );
    assert_eq!(faulty.pid(), None);
    // Confirm the OS process is actually dead and reaped (ESRCH).
    // SAFETY: signal 0 only checks whether `pid` exists.
    assert_eq!(unsafe { libc::kill(pid.cast_signed(), 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    assert!(matches!(
        faulty.tick(tick(64)),
        Err(SceneError::Provider(ProviderError::WorkerGone))
    ));
    assert!(matches!(
        faulty.expect_silent(Duration::from_millis(10)),
        Err(SceneError::Provider(ProviderError::WorkerGone))
    ));

    // Path 2: unsolicited frame queued BEFORE host calls `tick()` is still caught and killed!
    let mut faulty2 = SceneStream::open(
        &fault_worker_path(),
        &cube_glb(),
        "cube.glb",
        BTreeMap::new(),
    )
    .expect("second faulty worker completes bind");
    let pid2 = faulty2.pid().expect("second worker pid");
    let err2 = faulty2.tick(tick(64)).unwrap_err();
    assert!(
        matches!(err2, SceneError::TicklessFrame),
        "tick() must catch pre-existing unsolicited frame, got {err2:?}"
    );
    assert_eq!(faulty2.pid(), None);
    // SAFETY: signal 0 only checks whether `pid2` exists.
    assert_eq!(unsafe { libc::kill(pid2.cast_signed(), 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[test]
fn offscreen_wgpu_and_cpu_fallback_render_matching_shaded_views() {
    let scene = parse(&cube_glb(), |_| unreachable!()).unwrap();
    let camera = Camera::framed();

    // No-adapter path returns None and CPU rasterizer produces shaded pixels.
    assert!(Gpu::open_with(wgpu::Backends::empty()).is_none());
    let cpu_rgba = render(&scene, &camera, 64, 64, false);
    let cpu_bgra = render(&scene, &camera, 64, 64, true);
    assert_eq!(cpu_rgba.len(), 64 * 64 * 4);
    assert_eq!(cpu_bgra.len(), 64 * 64 * 4);
    // RGBA and BGRA swap R and B channels exactly.
    for (r, b) in cpu_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(cpu_bgra.as_chunks::<4>().0)
    {
        assert_eq!([r[2], r[1], r[0], r[3]], *b);
    }
    let cpu_cov = non_background_count(&cpu_rgba, false);
    assert!(cpu_cov > 200);

    // Unconfined offscreen wgpu path (when an adapter is available on the host).
    if let Some(gpu) = Gpu::open() {
        assert!(gpu.render(&scene, &camera, 0, 64, false).is_err());
        assert!(
            gpu.render(&scene, &camera, MAX_SCENE_EDGE + 1, 64, false)
                .is_err()
        );
        let gpu_rgba = gpu.render(&scene, &camera, 64, 64, false).unwrap();
        let gpu_bgra = gpu.render(&scene, &camera, 64, 64, true).unwrap();
        let gpu_cov = non_background_count(&gpu_rgba, false);
        assert!(
            gpu_cov.abs_diff(cpu_cov) < cpu_cov / 5,
            "wgpu coverage {gpu_cov} diverged from CPU coverage {cpu_cov}"
        );
        // Verify front-face depth ordering matches CPU at the center pixel (not inside-out!).
        let center = (32 * 64 + 32) * 4;
        let cpu_px = &cpu_rgba[center..center + 4];
        let gpu_px = &gpu_rgba[center..center + 4];
        assert!(
            cpu_px
                .iter()
                .zip(gpu_px.iter())
                .all(|(a, b)| a.abs_diff(*b) <= 6),
            "front-face shading mismatch at center: cpu={cpu_px:?} gpu={gpu_px:?}"
        );
        for (r, b) in gpu_rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(gpu_bgra.as_chunks::<4>().0)
        {
            assert_eq!([r[2], r[1], r[0], r[3]], *b);
        }
    }

    // Renderer wrapper works cleanly regardless of adapter presence.
    let mut renderer = Renderer::open();
    let out = renderer.render(&scene, &camera, 48, 48, false).unwrap();
    assert!(non_background_count(&out, false) > 100);

    // Unconfined format worker exercises Renderer::open() end-to-end as well.
    let mut unconfined_spec = WorkerSpec::new(format_worker_path());
    unconfined_spec.confine = false;
    unconfined_spec.memory_bytes = None;
    let mut unconfined = WorkerProvider::start(unconfined_spec).unwrap();
    let (sink, _) = decode_preview(&mut unconfined, cube_glb(), DecodeTarget::Scaled(48)).unwrap();
    assert!(non_background_count(&sink.pixels, false) > 100);

    // Nonexistent worker binary reports SceneError::Start cleanly.
    assert!(matches!(
        SceneStream::open(
            &PathBuf::from("/nonexistent/lt-scene-stream"),
            &cube_glb(),
            "cube.glb",
            BTreeMap::new(),
        ),
        Err(SceneError::Start(_))
    ));
}

#[test]
fn a_scene_without_explicit_roots_walks_each_node_once() {
    let (json, bin) = cube_gltf();
    let mut root: serde_json::Value = serde_json::from_slice(&json).unwrap();
    root["nodes"] = json!([
        {"translation": [3, 0, 0], "children": [1]},
        {"mesh": 0}
    ]);
    root.as_object_mut().unwrap().remove("scenes");
    root.as_object_mut().unwrap().remove("scene");
    let parse_fixture =
        |root: &serde_json::Value| parse(root.to_string().as_bytes(), |_| Ok(bin.clone()));
    let scene = parse_fixture(&root).unwrap();
    assert_eq!(scene.bounds.triangles, 12);
    assert_eq!((scene.bounds.min_x, scene.bounds.max_x), (2000, 4000));

    for key in ["extensionsRequired", "nodes", "images", "textures"] {
        let mut invalid = root.clone();
        invalid[key] = json!(false);
        assert!(
            matches!(parse_fixture(&invalid), Err(ProviderError::Corrupt(_))),
            "{key}"
        );
    }
    let mut invalid = root.clone();
    invalid["nodes"][0]["children"] = json!(false);
    assert!(matches!(
        parse_fixture(&invalid),
        Err(ProviderError::Corrupt(_))
    ));
    let mut invalid = root;
    invalid["meshes"][0]["primitives"][0]["mode"] = json!("TRIANGLES");
    assert!(matches!(
        parse_fixture(&invalid),
        Err(ProviderError::Corrupt(_))
    ));
}

#[test]
fn a_referenced_material_requires_objects_for_its_definition_and_pbr_properties() {
    let (json, bin) = cube_gltf();
    let mut root: serde_json::Value = serde_json::from_slice(&json).unwrap();
    root["meshes"][0]["primitives"][0]["material"] = json!(0);
    for material in [json!(false), json!({"pbrMetallicRoughness": []})] {
        root["materials"] = json!([material]);
        assert!(matches!(
            parse(root.to_string().as_bytes(), |_| Ok(bin.clone())),
            Err(ProviderError::Corrupt(_))
        ));
    }
    root["materials"] = json!([{}]);
    assert!(parse(root.to_string().as_bytes(), |_| Ok(bin.clone())).is_ok());
}

#[test]
fn parser_enforces_all_structural_and_resource_budgets() {
    let no_grant = |_: &str| Err(ProviderError::Corrupt("ungranted".into()));

    // Wrong glTF version, extensionsRequired, missing fields, unknown GLB chunk.
    let wrong_ver = json!({"asset": {"version": "1.0"}}).to_string();
    assert!(parse(wrong_ver.as_bytes(), no_grant).is_err());

    let with_ext = json!({
        "asset": {"version": "2.0"},
        "extensionsRequired": ["KHR_draco_mesh_compression"]
    })
    .to_string();
    assert!(parse(with_ext.as_bytes(), no_grant).is_err());

    // Too many buffers.
    let many_buffers = json!({
        "asset": {"version": "2.0"},
        "buffers": vec![json!({"byteLength": 0}); MAX_BUFFER_COUNT + 1],
    })
    .to_string();
    assert!(matches!(
        parse(many_buffers.as_bytes(), no_grant),
        Err(ProviderError::LimitExceeded(Limit::ReadBytes))
    ));

    // Too many meshes, nodes, textures.
    let bin = cube_bin();
    let too_many_meshes = json!({
        "asset": {"version": "2.0"},
        "buffers": [{"byteLength": bin.len()}],
        "accessors": [],
        "meshes": vec![json!({"primitives": []}); MAX_MESHES + 1],
    });
    assert!(matches!(
        parse(&glb(&too_many_meshes.to_string(), &bin), no_grant),
        Err(ProviderError::LimitExceeded(Limit::ReadBytes))
    ));

    let too_many_nodes = json!({
        "asset": {"version": "2.0"},
        "buffers": [{"byteLength": bin.len()}],
        "accessors": [],
        "meshes": [],
        "nodes": vec![json!({}); MAX_NODES + 1],
    });
    assert!(matches!(
        parse(&glb(&too_many_nodes.to_string(), &bin), no_grant),
        Err(ProviderError::LimitExceeded(Limit::ReadBytes))
    ));

    let too_many_textures = json!({
        "asset": {"version": "2.0"},
        "buffers": [{"byteLength": bin.len()}],
        "textures": vec![json!({}); MAX_TEXTURES + 1],
        "accessors": [],
        "meshes": [],
    });
    assert!(matches!(
        parse(&glb(&too_many_textures.to_string(), &bin), no_grant),
        Err(ProviderError::LimitExceeded(Limit::ReadBytes))
    ));

    // Node mixing matrix and TRS, non-TRIANGLES primitive, sparse accessor, non-string URI.
    let mix_trs = json!({
        "asset": {"version": "2.0"},
        "buffers": [{"byteLength": bin.len()}],
        "accessors": [],
        "meshes": [],
        "nodes": [{"matrix": [1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1], "translation": [1,0,0]}],
    });
    assert!(parse(&glb(&mix_trs.to_string(), &bin), no_grant).is_err());

    let non_string_uri = json!({
        "asset": {"version": "2.0"},
        "buffers": [{"byteLength": 12, "uri": 42}],
    })
    .to_string();
    assert!(parse(non_string_uri.as_bytes(), no_grant).is_err());

    let sparse_accessor = json!({
        "asset": {"version": "2.0"},
        "buffers": [{"byteLength": bin.len()}],
        "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 36}],
        "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "sparse": {}}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}],
    });
    assert!(parse(&glb(&sparse_accessor.to_string(), &bin), no_grant).is_err());

    let lines_mode = json!({
        "asset": {"version": "2.0"},
        "buffers": [{"byteLength": bin.len()}],
        "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 36}],
        "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "mode": 1}]}],
    });
    assert!(parse(&glb(&lines_mode.to_string(), &bin), no_grant).is_err());

    // Valid node with translation + rotation + scale + matrix works cleanly.
    let half_turn = std::f64::consts::FRAC_1_SQRT_2;
    let transformed = json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [
            {"translation": [1.0, 2.0, -1.0], "rotation": [0.0, half_turn, 0.0, half_turn], "scale": [2.0, 2.0, 2.0], "children": [1]},
            {"matrix": [1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1], "mesh": 0}
        ],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "mode": 4}]}],
        "accessors": [{"bufferView": 0, "componentType": 5126, "count": 36, "type": "VEC3"}],
        "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 432}],
        "buffers": [{"byteLength": bin.len()}]
    });
    let scene = parse(&glb(&transformed.to_string(), &bin), no_grant).unwrap();
    assert_eq!(scene.bounds.triangles, 12);
    assert_eq!(scene.bounds.nodes, 2);
}
