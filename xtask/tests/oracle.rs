//! End-to-end checks for the fixture generator, shot decoder, and command replay.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::imageops::{
    FilterType, crop_imm, flip_horizontal, flip_vertical, overlay, resize, rotate90, rotate180,
    rotate270,
};
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use xtask::oracle::fixtures;
use xtask::oracle::shot::{Half, VisiblePage, decode_png};
use xtask::oracle::trace::{DecodedShots, Observation, Trace};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

fn sample() -> PathBuf {
    root().join("oracle/samples/divide-reverse-mid-page-rtl")
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn png(image: RgbImage) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(image)
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

fn page(page_id: u16, half: Half, rotation: u16, mirrored: bool) -> VisiblePage {
    VisiblePage {
        page_id,
        half,
        rotation,
        mirrored,
    }
}

#[test]
fn oracle_fixture_manifest_and_decoder_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let fixtures = dir.path().join("fixtures");
    fixtures::generate(&fixtures, "round-trip-test").unwrap();
    let manifest = fs::read(fixtures.join("manifest.json")).unwrap();
    let index: Value = serde_json::from_slice(&manifest).unwrap();
    let book = index["books"]
        .as_array()
        .unwrap()
        .iter()
        .find(|book| book["name"] == "wide-insert-12")
        .unwrap();
    let folder = book["forms"]["folder"]["path"].as_str().unwrap();
    let pages = book["pages"].as_array().unwrap();
    let id = u16::try_from(pages[4]["id"].as_u64().unwrap()).unwrap();
    let bytes = fs::read(fixtures.join(folder).join("005.png")).unwrap();
    assert_eq!(pages[4]["sha256"], hash(&bytes));
    assert_eq!(
        decode_png(&bytes).unwrap(),
        [page(id, Half::Whole, 0, false)]
    );
    let image = image::load_from_memory(&bytes).unwrap().into_rgb8();
    let left = crop_imm(&image, 0, 0, 800, 1200).to_image();
    let right = crop_imm(&image, 800, 0, 800, 1200).to_image();
    let left = resize(&left, 200, 300, FilterType::Triangle);
    let right = resize(&right, 200, 300, FilterType::Triangle);
    let shot_bytes = png(rotate90(&right));
    let shot = "s0001_1_p005R.png";
    let trace_dir = dir.path().join("capture");
    fs::create_dir_all(trace_dir.join("shots")).unwrap();
    fs::write(trace_dir.join("shots").join(shot), &shot_bytes).unwrap();
    let fingerprint = hash(&manifest);
    let data = json!({
        "schema": "leafturn.oracle.trace/1", "id": "round-trip-test", "layer": "command",
        "fixtures": { "manifest_sha256": fingerprint },
        "initial": { "dir": "initial", "setup": [] },
        "steps": [{ "phase": "steps", "n": 1, "input": {"do": "command", "name": "LoadAs"},
            "shot": shot, "executed": true, "error": null, "observe": null }],
        "shots": { shot: hash(&shot_bytes) }
    });
    let trace_bytes = serde_json::to_vec(&data).unwrap();
    fs::write(trace_dir.join("trace.json"), &trace_bytes).unwrap();
    let trace = Trace::parse(&trace_bytes, &manifest).unwrap();
    assert_eq!(
        trace.decode_shots(&trace_dir).unwrap()[shot],
        [page(id, Half::Right, 90, false)]
    );
    assert_eq!(
        decode_png(&png(rotate270(&left))).unwrap(),
        [page(id, Half::Left, 270, false)]
    );
    assert_eq!(
        decode_png(&png(rotate180(&left))).unwrap(),
        [page(id, Half::Left, 180, false)]
    );
    assert_eq!(
        decode_png(&png(flip_horizontal(&left))).unwrap(),
        [page(id, Half::Left, 0, true)]
    );
    assert_eq!(
        decode_png(&png(flip_vertical(&right))).unwrap(),
        [page(id, Half::Right, 180, true)]
    );

    // The manifest is fingerprinted as bytes, even when JSON content is equivalent.
    let mismatched = [manifest.as_slice(), b" "].concat();
    assert!(
        Trace::parse(&trace_bytes, &mismatched)
            .unwrap_err()
            .to_string()
            .starts_with("fixture manifest SHA-256 mismatch:")
    );
    let args = [
        "oracle-decode".into(),
        trace_dir.display().to_string(),
        fixtures.join("manifest.json").display().to_string(),
    ];
    let mut out = Vec::new();
    xtask::run(&args, root(), &mut out).unwrap();
    assert!(
        String::from_utf8(out)
            .unwrap()
            .starts_with("decoded 1 shot(s)")
    );
    let decoded: DecodedShots =
        serde_json::from_slice(&fs::read(trace_dir.join("decoded.json")).unwrap()).unwrap();
    assert_eq!(decoded[shot], [page(id, Half::Right, 90, false)]);
    fs::write(trace_dir.join("shots").join(shot), b"changed").unwrap();
    assert!(
        trace
            .decode_shots(&trace_dir)
            .unwrap_err()
            .to_string()
            .contains("s0001_1_p005R.png SHA-256 mismatch")
    );
}

#[test]
fn oracle_replay_reports_the_first_mismatched_observation() {
    let trace_bytes = fs::read(sample().join("trace.json")).unwrap();
    let manifest = fs::read(sample().join("manifest.json")).unwrap();
    let trace = Trace::parse(&trace_bytes, &manifest).unwrap();
    let data: Value = serde_json::from_slice(&trace_bytes).unwrap();
    let case: Value = serde_json::from_slice(
        &fs::read(root().join("oracle/cases/divide-reverse-mid-page-rtl.json")).unwrap(),
    )
    .unwrap();
    let sample_steps = data["steps"].as_array().unwrap();
    assert_eq!(trace.id(), case["id"]);
    assert!(
        trace
            .initial()
            .setup
            .ends_with(case["setup"].as_array().unwrap())
    );
    assert_eq!(
        sample_steps
            .iter()
            .map(|step| &step["input"])
            .collect::<Vec<_>>(),
        case["steps"].as_array().unwrap().iter().collect::<Vec<_>>()
    );
    let decoded = trace.decode_shots(&sample()).unwrap();
    let checked_in: DecodedShots =
        serde_json::from_slice(&fs::read(sample().join("decoded.json")).unwrap()).unwrap();
    assert_eq!(decoded, checked_in);

    // The synthetic adapter supplies the harness sample's observations without a product reader.
    let replay = |change: fn(usize, &mut Observation)| {
        let mut invoked = 0;
        let result = trace.replay(&decoded, |input| {
            let step = &sample_steps[invoked];
            assert_eq!(*input, step["input"]);
            invoked += 1;
            let mut observation = Observation {
                command: serde_json::from_value(step.clone()).unwrap(),
                visible: Some(checked_in[step["shot"].as_str().unwrap()].clone()),
            };
            change(invoked, &mut observation);
            observation
        });
        (result, invoked)
    };
    let (result, invoked) = replay(|_, _| {});
    result.unwrap();
    assert_eq!(invoked, sample_steps.len());

    let (result, invoked) = replay(|n, actual| {
        if n == 5 {
            actual.visible.as_mut().unwrap()[0].half = Half::Left;
        } else if n == 6 {
            actual.command.executed = Some(false);
        }
    });
    assert_eq!(invoked, 5);
    assert_eq!(
        result.unwrap_err().to_string(),
        "step 5: visible[0].half differs (expected \"right\", got \"left\")"
    );

    let (result, invoked) = replay(|n, actual| {
        if n == 2 {
            actual.command.observe.as_mut().unwrap()["setting"]["IsSupportedDividePage"] =
                json!(false);
        }
    });
    assert_eq!(invoked, 2);
    assert_eq!(
        result.unwrap_err().to_string(),
        "step 2: observe.setting.IsSupportedDividePage differs (expected true, got false)"
    );

    let (result, _) = replay(|_, actual| actual.visible.as_mut().unwrap().clear());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .starts_with("step 1: visible[0] differs")
    );
    assert!(
        trace
            .replay(&DecodedShots::new(), |_| unreachable!())
            .unwrap_err()
            .to_string()
            .starts_with("step 1 has no decoded evidence")
    );
}

#[test]
fn oracle_decoder_keeps_screen_order_and_rejects_missing_or_conflicting_strips() {
    let dir = sample().join("shots");
    let first = image::open(dir.join("s0001_1_p001.png"))
        .unwrap()
        .into_rgb8();
    let second = image::open(dir.join("s0002_1_p002.png"))
        .unwrap()
        .into_rgb8();
    let mut spread = RgbImage::new(first.width() * 2, first.height());
    overlay(&mut spread, &second, 0, 0);
    overlay(&mut spread, &first, i64::from(first.width()), 0);
    assert_eq!(
        decode_png(&png(spread.clone())).unwrap(),
        [
            page(2, Half::Whole, 0, false),
            page(1, Half::Whole, 0, false)
        ]
    );
    overlay(&mut spread, &second, i64::from(first.width()), 0);
    assert!(
        decode_png(&png(spread))
            .unwrap_err()
            .to_string()
            .contains("conflicting strips for page 2")
    );
    let blank = RgbImage::from_pixel(48, 48, Rgb([255, 255, 255]));
    assert!(
        decode_png(&png(blank.clone()))
            .unwrap_err()
            .to_string()
            .contains("no red strip anchor")
    );
    let mut red = blank;
    for y in 0..5 {
        for x in 0..5 {
            red.put_pixel(x, y, Rgb([255, 0, 0]));
        }
    }
    assert!(
        decode_png(&png(red))
            .unwrap_err()
            .to_string()
            .contains("no matching green and blue anchors")
    );
}

#[test]
fn oracle_trace_rejects_unsupported_and_inconsistent_records() {
    let manifest = fs::read(sample().join("manifest.json")).unwrap();
    let data: Value =
        serde_json::from_slice(&fs::read(sample().join("trace.json")).unwrap()).unwrap();
    let check = |data: Value| Trace::parse(&serde_json::to_vec(&data).unwrap(), &manifest);
    let mut changed = data.clone();
    changed["schema"] = json!("leafturn.oracle.trace/2");
    assert!(
        check(changed)
            .unwrap_err()
            .to_string()
            .contains("unsupported schema")
    );
    let mut changed = data.clone();
    changed["steps"][1]["n"] = json!(3);
    assert!(
        check(changed)
            .unwrap_err()
            .to_string()
            .contains("expected phase 'steps' and step 2")
    );
    let mut changed = data.clone();
    changed["steps"][1]["shot"] = json!("missing.png");
    assert!(
        check(changed)
            .unwrap_err()
            .to_string()
            .contains("step 2 names unlisted shot")
    );
    let mut changed = data.clone();
    changed["shots"]["../escape.png"] = json!("hash");
    assert!(
        check(changed)
            .unwrap()
            .decode_shots(&sample())
            .unwrap_err()
            .to_string()
            .contains("invalid shot filename")
    );
    let mut changed = data.clone();
    changed["layer"] = json!("raw");
    assert!(
        check(changed)
            .unwrap()
            .replay(&DecodedShots::new(), |_| unreachable!())
            .unwrap_err()
            .to_string()
            .contains("does not support layer")
    );
    let mut changed = data;
    let wrong_schema = br#"{"schema":"leafturn.oracle.fixtures/2"}"#;
    changed["fixtures"]["manifest_sha256"] = json!(hash(wrong_schema));
    assert!(
        Trace::parse(&serde_json::to_vec(&changed).unwrap(), wrong_schema)
            .unwrap_err()
            .to_string()
            .contains("unsupported fixture schema")
    );
}
