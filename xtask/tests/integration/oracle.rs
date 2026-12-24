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
use xtask::oracle::cases::{self, ISSUE_19_REQUIRED_TRACES};
use xtask::oracle::fixtures;
use xtask::oracle::shot::{Half, VisiblePage, decode_png};
use xtask::oracle::trace::{DecodedShots, Observation, Trace, compare_run_directories};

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

#[test]
fn oracle_check_validates_all_25_cases_coverage_and_repeatable_fingerprint() {
    let report = cases::check_workspace(root()).unwrap();
    assert_eq!(report.required_total, 25);
    assert_eq!(report.authored_required, 25);
    assert_eq!(report.seed_cases, 6);
    assert_eq!(report.smoke_cases, 1);
    assert_eq!(report.catalog_sha256.len(), 64);

    let second = cases::check_workspace(root()).unwrap();
    assert_eq!(report, second);

    let mut out = Vec::new();
    xtask::run(&["oracle-check".into()], root(), &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains(&format!(
        "25/25 required cases authored (6 seeds, 1 smoke), {}/25 captured traces",
        report.captured_required
    )));
    assert!(text.contains(&report.catalog_sha256));
    assert!(
        xtask::run(&["oracle-unknown".into()], root(), &mut Vec::new())
            .unwrap_err()
            .to_string()
            .contains("unknown or invalid arguments")
    );
}

#[test]
fn oracle_sort_cases_walk_entry_order_in_folders() {
    for (case, book, turns) in [
        ("sort-natural-corpus", "sort-corpus-16", 14), // 15 files on case-insensitive NTFS.
        ("sort-jp-names", "jp-names-8", 7),
    ] {
        let data = fs::read(root().join(format!("oracle/cases/{case}.json"))).unwrap();
        let case_data: Value = serde_json::from_slice(&data).unwrap();
        let steps = case_data["steps"].as_array().unwrap();
        let folder = json!([format!("{{fixtures}}\\folder\\{book}")]);
        let load = steps
            .iter()
            .position(|step| step["name"] == "LoadAs" && step["args"] == folder)
            .unwrap_or_else(|| panic!("{case} must open the folder fixture"));
        let folder_steps = steps[load + 1..]
            .split(|step| step["name"] == "LoadAs")
            .next()
            .unwrap();
        let entry = folder_steps.windows(3 + turns).any(|walk| {
            walk[0]["name"] == "SetSortModeEntry"
                && walk[1]["do"] == "book_config"
                && walk[1]["key"] == "SortMode"
                && walk[1]["value"] == "Entry"
                && walk[2]["name"] == "FirstPage"
                && walk[3..].iter().all(|step| step["name"] == "NextPage")
        });
        assert!(
            entry,
            "{case} must walk the full folder order in Entry mode"
        );
    }
}

#[test]
fn oracle_fixtures_verify_catches_case_insensitive_collision_and_tampering() {
    let dir = tempfile::tempdir().unwrap();
    let fixtures_dir = dir.path().join("fixtures");
    fixtures::generate(&fixtures_dir, "verify-test").unwrap();

    let mut out = Vec::new();
    xtask::run(
        &[
            "oracle-verify-fixtures".into(),
            fixtures_dir.display().to_string(),
        ],
        root(),
        &mut out,
    )
    .unwrap();
    assert!(
        String::from_utf8(out)
            .unwrap()
            .contains("verified 11 book(s)")
    );

    // Portable Linux-to-NTFS transfer-collision simulation (works on Linux, macOS APFS, and Windows NTFS):
    // pair a Linux-style 16-entry sort-corpus-16 manifest (omitted: []) against a 15-file folder
    // where A1.png overwrote a1.png.
    let manifest_path = fixtures_dir.join("manifest.json");
    let orig_manifest = fs::read(&manifest_path).unwrap();
    let sort_dir = fixtures_dir.join("folder/sort-corpus-16");
    let a1_lower = sort_dir.join("a1.png");
    let orig_lower = fs::read(&a1_lower).unwrap();
    let mut linux_manifest: Value = serde_json::from_slice(&orig_manifest).unwrap();
    let sort_book = linux_manifest["books"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|book| book["name"] == "sort-corpus-16")
        .unwrap();
    let mut linux_lines: Vec<String> = sort_book["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            format!(
                "{}\0{}\n",
                p["entry"].as_str().unwrap(),
                p["sha256"].as_str().unwrap()
            )
        })
        .collect();
    linux_lines.sort_unstable();
    sort_book["forms"]["folder"]["tree_sha256"] = json!(hash(linux_lines.concat().as_bytes()));
    sort_book["forms"]["folder"]["omitted"] = json!([]);
    fs::write(&manifest_path, serde_json::to_vec(&linux_manifest).unwrap()).unwrap();
    let has_upper_on_disk = fs::read_dir(&sort_dir)
        .unwrap()
        .filter_map(Result::ok)
        .any(|entry| entry.file_name() == "A1.png");
    let orig_upper = has_upper_on_disk.then(|| fs::read(sort_dir.join("A1.png")).unwrap());
    fs::write(&a1_lower, b"overwritten-by-A1").unwrap();
    if has_upper_on_disk {
        fs::remove_file(sort_dir.join("A1.png")).unwrap();
    }
    let err = fixtures::verify(&fixtures_dir).unwrap_err().to_string();
    assert!(err.contains("tree_sha256 mismatch"));
    assert!(err.contains("missing \"A1.png\""));
    assert!(err.contains("content mismatch on \"a1.png\""));
    fs::write(&a1_lower, &orig_lower).unwrap();
    if let Some(upper_bytes) = orig_upper {
        fs::write(sort_dir.join("A1.png"), upper_bytes).unwrap();
    }
    fs::write(&manifest_path, &orig_manifest).unwrap();

    // Extra unexpected file in a folder must fail.
    let extra = sort_dir.join(".DS_Store");
    fs::write(&extra, b"junk").unwrap();
    let err = fixtures::verify(&fixtures_dir).unwrap_err().to_string();
    assert!(err.contains("unexpected \".DS_Store\""));
    fs::remove_file(&extra).unwrap();

    // Empty books list or wrong book name/folder presence must fail.
    let mut empty_books: Value = serde_json::from_slice(&orig_manifest).unwrap();
    empty_books["books"] = json!([]);
    fs::write(&manifest_path, serde_json::to_vec(&empty_books).unwrap()).unwrap();
    assert!(
        fixtures::verify(&fixtures_dir)
            .unwrap_err()
            .to_string()
            .contains("fixture manifest lists 0 book(s), expected 11")
    );
    let mut renamed_book: Value = serde_json::from_slice(&orig_manifest).unwrap();
    renamed_book["books"][0]["name"] = json!("wrong-name");
    fs::write(&manifest_path, serde_json::to_vec(&renamed_book).unwrap()).unwrap();
    assert!(
        fixtures::verify(&fixtures_dir)
            .unwrap_err()
            .to_string()
            .contains("does not match expected corpus entry")
    );
    let mut missing_folder: Value = serde_json::from_slice(&orig_manifest).unwrap();
    missing_folder["books"][0]["forms"]
        .as_object_mut()
        .unwrap()
        .remove("folder");
    fs::write(&manifest_path, serde_json::to_vec(&missing_folder).unwrap()).unwrap();
    assert!(
        fixtures::verify(&fixtures_dir)
            .unwrap_err()
            .to_string()
            .contains("folder presence in manifest does not match corpus metadata")
    );

    // Omitted entry still present on disk must fail.
    let mut edited: Value = serde_json::from_slice(&orig_manifest).unwrap();
    edited["books"][0]["forms"]["folder"]["omitted"] = json!(["001.png"]);
    fs::write(&manifest_path, serde_json::to_vec(&edited).unwrap()).unwrap();
    assert!(
        fixtures::verify(&fixtures_dir)
            .unwrap_err()
            .to_string()
            .contains("contains omitted entry \"001.png\"")
    );

    // Unsafe traversal path must fail.
    let mut bad_path: Value = serde_json::from_slice(&orig_manifest).unwrap();
    bad_path["books"][0]["forms"]["zip"]["path"] = json!("../escape.zip");
    fs::write(&manifest_path, serde_json::to_vec(&bad_path).unwrap()).unwrap();
    assert!(
        fixtures::verify(&fixtures_dir)
            .unwrap_err()
            .to_string()
            .contains("unsafe relative path")
    );

    // Wrong manifest schema must fail.
    let mut bad_schema: Value = serde_json::from_slice(&orig_manifest).unwrap();
    bad_schema["schema"] = json!("leafturn.oracle.fixtures/2");
    fs::write(&manifest_path, serde_json::to_vec(&bad_schema).unwrap()).unwrap();
    assert!(
        fixtures::verify(&fixtures_dir)
            .unwrap_err()
            .to_string()
            .contains("unsupported fixture schema")
    );
    fs::write(&manifest_path, &orig_manifest).unwrap();

    // Tampered nested-2x3 folder must fail cleanly.
    let nested_extra = fixtures_dir.join("folder/nested-2x3/extra.txt");
    fs::write(&nested_extra, b"x").unwrap();
    assert!(
        fixtures::verify(&fixtures_dir)
            .unwrap_err()
            .to_string()
            .contains("nested-2x3")
    );
    fs::remove_file(&nested_extra).unwrap();

    // Symlink in fixture folder must be rejected on Unix.
    #[cfg(unix)]
    {
        let link = sort_dir.join("link.png");
        std::os::unix::fs::symlink(&a1_lower, &link).unwrap();
        assert!(
            fixtures::verify(&fixtures_dir)
                .unwrap_err()
                .to_string()
                .contains("symlink")
        );
        fs::remove_file(&link).unwrap();
    }

    // Tampered ZIP must fail.
    let zip_path = fixtures_dir.join("zip/even-10.zip");
    fs::write(&zip_path, b"corrupted").unwrap();
    assert!(
        fixtures::verify(&fixtures_dir)
            .unwrap_err()
            .to_string()
            .contains("SHA-256 mismatch")
    );
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let target = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn oracle_compare_accepts_volatile_differences_and_rejects_behavioral_drift() {
    let tmp = tempfile::tempdir().unwrap();
    let run_a = tmp.path().join("run-a");
    let run_b = tmp.path().join("run-b");
    copy_dir_recursive(&sample(), &run_a);
    copy_dir_recursive(&sample(), &run_b);
    let manifest = sample().join("manifest.json");

    // Synthetic/mock captures fail is_real_capture(), while pinned Windows 46.3 fingerprints pass.
    let sample_trace = Trace::parse(
        &fs::read(run_a.join("trace.json")).unwrap(),
        &fs::read(&manifest).unwrap(),
    )
    .unwrap();
    assert!(!sample_trace.is_real_capture());

    let mut real_json: Value =
        serde_json::from_slice(&fs::read(run_a.join("trace.json")).unwrap()).unwrap();
    real_json["host"]["os"] = json!("Microsoft Windows 11 Pro 10.0.26100");
    real_json["reference"]["package"]["file"] = json!("NeeView46.3.zip");
    real_json["reference"]["package"]["revision"] = json!("46.3.1234");
    real_json["reference"]["package"]["sha256"] = json!("a".repeat(64));
    real_json["reference"]["exe_sha256"] = json!("b".repeat(64));
    let real_trace = Trace::parse(
        &serde_json::to_vec(&real_json).unwrap(),
        &fs::read(&manifest).unwrap(),
    )
    .unwrap();
    assert!(real_trace.is_real_capture());

    let mut mock_os_json = real_json.clone();
    mock_os_json["host"]["os"] = json!("Synthetic fixture");
    assert!(
        !Trace::parse(
            &serde_json::to_vec(&mock_os_json).unwrap(),
            &fs::read(&manifest).unwrap(),
        )
        .unwrap()
        .is_real_capture()
    );
    let mut mock_rev_json = real_json.clone();
    mock_rev_json["reference"]["package"]["revision"] = json!("mock");
    assert!(
        !Trace::parse(
            &serde_json::to_vec(&mock_rev_json).unwrap(),
            &fs::read(&manifest).unwrap(),
        )
        .unwrap()
        .is_real_capture()
    );

    // Mutate volatile fields only in run_a/run_b and keep final.files digests consistent.
    let mut trace_b: Value =
        serde_json::from_slice(&fs::read(run_b.join("trace.json")).unwrap()).unwrap();
    let mut trace_a: Value =
        serde_json::from_slice(&fs::read(run_a.join("trace.json")).unwrap()).unwrap();
    trace_b["titles"] = json!([{ "ms": 9999, "title": "transient" }]);
    trace_b["initial"]["from_trace"] = json!("seed-case");
    trace_b["initial"]["from_trace_sha256"] = json!("1".repeat(64));
    trace_a["initial"]["from_trace"] = json!("seed-case");
    trace_a["initial"]["from_trace_sha256"] = json!("2".repeat(64));

    let mut history_b: Value =
        serde_json::from_slice(&fs::read(run_b.join("final/History.json")).unwrap()).unwrap();
    history_b["Items"][0]["LastAccessTime"] = json!("2027-01-01T00:00:00+00:00");
    let history_b_bytes = serde_json::to_vec(&history_b).unwrap();
    fs::write(run_b.join("final/History.json"), &history_b_bytes).unwrap();
    trace_b["final"]["files"]["History.json"] = json!(hash(&history_b_bytes));

    let mut setting_b: Value =
        serde_json::from_slice(&fs::read(run_b.join("final/UserSetting.json")).unwrap()).unwrap();
    setting_b["Config"]["Window"] = json!({ "WindowPlacement": "different-pos" });
    let setting_b_bytes = serde_json::to_vec(&setting_b).unwrap();
    fs::write(run_b.join("final/UserSetting.json"), &setting_b_bytes).unwrap();
    trace_b["final"]["files"]["UserSetting.json"] = json!(hash(&setting_b_bytes));

    let mut setting_a: Value =
        serde_json::from_slice(&fs::read(run_a.join("final/UserSetting.json")).unwrap()).unwrap();
    setting_a["Config"]["Window"] = json!({ "WindowPlacement": "orig-pos" });
    let setting_a_bytes = serde_json::to_vec(&setting_a).unwrap();
    fs::write(run_a.join("final/UserSetting.json"), &setting_a_bytes).unwrap();
    trace_a["final"]["files"]["UserSetting.json"] = json!(hash(&setting_a_bytes));

    fs::write(
        run_a.join("trace.json"),
        serde_json::to_vec(&trace_a).unwrap(),
    )
    .unwrap();
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&trace_b).unwrap(),
    )
    .unwrap();

    let mut out = Vec::new();
    xtask::run(
        &[
            "oracle-compare".into(),
            run_a.display().to_string(),
            run_b.display().to_string(),
            manifest.display().to_string(),
        ],
        root(),
        &mut out,
    )
    .unwrap();
    assert!(
        String::from_utf8(out)
            .unwrap()
            .contains("two-run repeatability ok (10 step(s) matched)")
    );

    // Tampering final/History.json without updating final.files must fail SHA-256 check.
    history_b["Items"][0]["Props"] = json!("WidePage");
    let bad_history_bytes = serde_json::to_vec(&history_b).unwrap();
    fs::write(run_b.join("final/History.json"), &bad_history_bytes).unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("run 2 final/History.json SHA-256 mismatch")
    );

    // Differing final/History.json Props (with matching digest) must fail field comparison.
    let mut trace_b_diff_props = trace_b.clone();
    trace_b_diff_props["final"]["files"]["History.json"] = json!(hash(&bad_history_bytes));
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&trace_b_diff_props).unwrap(),
    )
    .unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("final/History.json.Items[0].Props differs")
    );
    fs::write(run_b.join("final/History.json"), &history_b_bytes).unwrap();
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&trace_b).unwrap(),
    )
    .unwrap();

    // Decoded pixel mismatch (same shot filename, rotated pixels in run_b) must fail.
    let shot_name = trace_b["steps"][0]["shot"].as_str().unwrap().to_owned();
    let shot_b_path = run_b.join("shots").join(&shot_name);
    let orig_shot_b = fs::read(&shot_b_path).unwrap();
    let rot_shot = png(rotate90(
        &image::load_from_memory(&orig_shot_b).unwrap().into_rgb8(),
    ));
    fs::write(&shot_b_path, &rot_shot).unwrap();
    let mut trace_b_rot = trace_b.clone();
    trace_b_rot["shots"][&shot_name] = json!(hash(&rot_shot));
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&trace_b_rot).unwrap(),
    )
    .unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("step 1: visible[0].rotation differs")
    );
    fs::write(&shot_b_path, &orig_shot_b).unwrap();
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&trace_b).unwrap(),
    )
    .unwrap();

    // Unsafe traversal in initial.dir must fail.
    let mut bad_dir = trace_b.clone();
    bad_dir["initial"]["dir"] = json!("../escape");
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&bad_dir).unwrap(),
    )
    .unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("unsafe relative path")
    );
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&trace_b).unwrap(),
    )
    .unwrap();

    // Missing required UserSetting.json in both traces must fail.
    let orig_setting_a = fs::read(run_a.join("final/UserSetting.json")).unwrap();
    fs::remove_file(run_a.join("final/UserSetting.json")).unwrap();
    fs::remove_file(run_b.join("final/UserSetting.json")).unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("missing required profile file final/UserSetting.json")
    );
    fs::write(run_a.join("final/UserSetting.json"), &orig_setting_a).unwrap();
    fs::write(run_b.join("final/UserSetting.json"), &setting_b_bytes).unwrap();

    // Missing setup_log must fail.
    let mut no_setup_log = trace_b.clone();
    no_setup_log.as_object_mut().unwrap().remove("setup_log");
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&no_setup_log).unwrap(),
    )
    .unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("missing required field `setup_log`")
    );
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&trace_b).unwrap(),
    )
    .unwrap();

    // Missing History.json on one side must fail.
    fs::remove_file(run_b.join("final/History.json")).unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("present=true vs present=false")
    );
    fs::copy(
        run_a.join("final/History.json"),
        run_b.join("final/History.json"),
    )
    .unwrap();

    // Differing shot filename must fail.
    let mut bad_shot = trace_b.clone();
    bad_shot["steps"][0]["shot"] = json!(null);
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&bad_shot).unwrap(),
    )
    .unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("step 1: shot differs")
    );

    // Differing step count must fail.
    let mut fewer_steps = trace_b.clone();
    fewer_steps["steps"].as_array_mut().unwrap().pop();
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&fewer_steps).unwrap(),
    )
    .unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("step count differs")
    );

    // Raw layer must be rejected.
    let mut raw_trace = trace_b.clone();
    raw_trace["layer"] = json!("raw");
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&raw_trace).unwrap(),
    )
    .unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("requires command-layer traces")
    );

    // Missing required field (`reference`) must fail.
    let mut no_ref = trace_b.clone();
    no_ref.as_object_mut().unwrap().remove("reference");
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&no_ref).unwrap(),
    )
    .unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("missing required field `reference`")
    );

    // Missing `final` must fail.
    let mut no_final = trace_b.clone();
    no_final.as_object_mut().unwrap().remove("final");
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&no_final).unwrap(),
    )
    .unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("missing `final`")
    );

    // Differing `id` must fail.
    let mut diff_id = trace_b;
    diff_id["id"] = json!("other-case");
    fs::write(
        run_b.join("trace.json"),
        serde_json::to_vec(&diff_id).unwrap(),
    )
    .unwrap();
    assert!(
        compare_run_directories(&run_a, &run_b, &manifest)
            .unwrap_err()
            .to_string()
            .contains("repeatability mismatch at id")
    );
}

fn clone_oracle_workspace(tmp: &Path) {
    copy_dir_recursive(&root().join("oracle/capture"), &tmp.join("oracle/capture"));
    copy_dir_recursive(&root().join("oracle/cases"), &tmp.join("oracle/cases"));
    fs::create_dir_all(tmp.join("crates/lt-settings/data")).unwrap();
    fs::copy(
        root().join("crates/lt-settings/data/neeview-46.3-schema.json"),
        tmp.join("crates/lt-settings/data/neeview-46.3-schema.json"),
    )
    .unwrap();
    fs::create_dir_all(tmp.join("ledger")).unwrap();
    fs::write(
        tmp.join("ledger/neeview-46.3.toml"),
        r#"[[rows]]
id = "cfg.BookSetting.IsSupportedDividePage"
source = "NeeView/Config/BookSettingConfig.cs"
tier = "P1"
owner = "lt-core"
platforms = ["windows"]
expected = "Wide pages are shown in halves"
tests = []
defaults = {}

[rows.status]
input_accepted = false
behaviour_matches = false
verified_on_platform = []
"#,
    )
    .unwrap();
}

#[test]
fn oracle_case_validator_rejects_bad_cases_synthetic_traces_and_uncaptured_replay_claims() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    clone_oracle_workspace(ws);

    // CRLF line endings must produce the exact same catalog fingerprint as LF.
    let lf_report = cases::check_workspace(ws).unwrap();
    let smoke_path = ws.join("oracle/cases/smoke-open-even.json");
    let smoke_orig = fs::read_to_string(&smoke_path).unwrap();
    fs::write(&smoke_path, smoke_orig.replace('\n', "\r\n")).unwrap();
    assert_eq!(
        cases::check_workspace(ws).unwrap().catalog_sha256,
        lf_report.catalog_sha256
    );
    fs::write(&smoke_path, &smoke_orig).unwrap();

    // Valid book_config / window / sleep steps pass.
    let valid_extra = json!({
        "id": "smoke-open-even",
        "title": "smoke with book_config and sleep",
        "layer": "command",
        "books": ["even-10.zip"],
        "setup": [
            { "do": "window", "width": 1280, "height": 800 },
            { "do": "sleep", "ms": 10 }
        ],
        "steps": [
            { "do": "command", "name": "LoadAs", "args": ["{fixtures}\\zip\\even-10.zip"] },
            { "do": "book_config", "key": "ViewPageSize", "value": 1 },
            { "do": "book_config", "key": "BookReadOrder", "value": "RightToLeft" },
            { "do": "book_config", "key": "IsSupportedWidePage", "value": true },
            { "do": "book_config", "key": "AutoRotate", "value": "None" },
            { "do": "book_config", "key": "BaseScale", "value": 1.0 }
        ]
    });
    fs::write(&smoke_path, serde_json::to_vec(&valid_extra).unwrap()).unwrap();
    cases::check_workspace(ws).unwrap();

    // Exercise individual negative checks on smoke-open-even.json.
    let bad_cases: &[(&str, Value)] = &[
        (
            "does not match filename stem",
            json!({"id":"wrong-id","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "title must not be empty",
            json!({"id":"smoke-open-even","title":"  ","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "unsupported layer",
            json!({"id":"smoke-open-even","title":"t","layer":"other","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "books must not be empty",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":[],"setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "duplicate book",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip","even-10.zip"],"setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "ZIP-only",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["folder/dup-names-4"],"setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "unknown fixture book",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["no-such.zip"],"setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "invalid book reference",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10"],"setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "cannot specify both initial_profile and initial_profile_from",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"initial_profile":"p","initial_profile_from":"divide-resume-right-half-seed","setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "unknown case",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"initial_profile_from":"missing-seed","setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "cycle detected",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"initial_profile_from":"smoke-open-even","setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "command case must have steps",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[]}),
        ),
        (
            "unknown NeeView 46.3 command",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"NoSuchCommand"}]}),
        ),
        (
            "takes no patch parameters",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"SaveSetting","patch":{"Angle":90}}]}),
        ),
        (
            "unknown patch key",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"ViewRotateLeft","patch":{"NoSuch":1}}]}),
        ),
        (
            "unknown NeeView 46.3 config path",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[{"do":"config","path":"No.Such","value":true}],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "invalid PageMode member",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[{"do":"config","path":"BookSettingDefault.PageMode","value":"Bogus"}],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "expected bool",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[{"do":"config","path":"BookSettingDefault.IsSupportedDividePage","value":"yes"}],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "unknown BookConfigAccessor property",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"book_config","key":"NoSuch","value":1}]}),
        ),
        (
            "window dimensions must be positive",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[{"do":"window","width":0,"height":800}],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "sleep ms must be positive",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[{"do":"sleep","ms":0}],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "settle_ms must be positive",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"NextPage","settle_ms":0}]}),
        ),
        (
            "LoadAs target",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"LoadAs","args":["{fixtures}\\zip\\odd-9.zip"]}]}),
        ),
        (
            "JumpPage expects one 1-based positive integer",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"JumpPage","args":[0]}]}),
        ),
        (
            "toggle command",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"ToggleIsAutoRotateLeft","args":["yes"]}]}),
        ),
        (
            "does not expect positional args",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"NextPage","args":[1]}]}),
        ),
        (
            "unknown fixture book",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["folder/no-such"],"setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "initial_profile directory missing",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"initial_profile":"missing-dir","setup":[],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "obsolete patch key",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"ExportImage","patch":{"FileNameMode":"Default"}}]}),
        ),
        (
            "obsolete NeeView 46.3 config path",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[{"do":"config","path":"View.IsLimitMove","value":true}],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "enum value must be a string",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[{"do":"config","path":"BookSettingDefault.PageMode","value":1}],"steps":[{"do":"command","name":"NextPage"}]}),
        ),
        (
            "LoadAs expects 1 path argument",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"LoadAs","args":[]}]}),
        ),
        (
            "LoadAs argument must be a string",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"LoadAs","args":[123]}]}),
        ),
        (
            "must start with `{fixtures}",
            json!({"id":"smoke-open-even","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"LoadAs","args":["C:\\book.zip"]}]}),
        ),
    ];
    for (needle, bad_case) in bad_cases {
        fs::write(&smoke_path, serde_json::to_vec(bad_case).unwrap()).unwrap();
        let err = cases::check_workspace(ws).unwrap_err().to_string();
        assert!(
            err.contains(needle),
            "expected error containing {needle:?}, got {err:?}"
        );
    }
    fs::write(&smoke_path, &smoke_orig).unwrap();

    // Invalid trace id matching its own filename stem must fail.
    let bad_name = ws.join("oracle/cases/BadId.json");
    fs::write(
        &bad_name,
        serde_json::to_vec(&json!({"id":"BadId","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"NextPage"}]})).unwrap(),
    )
    .unwrap();
    assert!(
        cases::check_workspace(ws)
            .unwrap_err()
            .to_string()
            .contains("invalid trace id")
    );
    fs::remove_file(&bad_name).unwrap();

    // Raw-layer seed target must fail, and valid multi-hop chain passes.
    let seed_a_path = ws.join("oracle/cases/divide-resume-right-half-seed.json");
    let seed_a_orig = fs::read(&seed_a_path).unwrap();
    let mut raw_seed: Value = serde_json::from_slice(&seed_a_orig).unwrap();
    raw_seed["layer"] = json!("raw");
    raw_seed["steps"] = json!([]);
    fs::write(&seed_a_path, serde_json::to_vec(&raw_seed).unwrap()).unwrap();
    assert!(
        cases::check_workspace(ws)
            .unwrap_err()
            .to_string()
            .contains("must be command layer")
    );
    let mut chained_smoke: Value = serde_json::from_slice(smoke_orig.as_bytes()).unwrap();
    chained_smoke["initial_profile_from"] = json!("divide-resume-right-half");
    fs::write(&seed_a_path, &seed_a_orig).unwrap();
    fs::write(&smoke_path, serde_json::to_vec(&chained_smoke).unwrap()).unwrap();
    cases::check_workspace(ws).unwrap();
    fs::write(&smoke_path, &smoke_orig).unwrap();

    // Unclassified stray case must fail.
    let stray = ws.join("oracle/cases/stray-case.json");
    fs::write(
        &stray,
        serde_json::to_vec(&json!({"id":"stray-case","title":"t","layer":"command","books":["even-10.zip"],"setup":[],"steps":[{"do":"command","name":"NextPage"}]})).unwrap(),
    )
    .unwrap();
    assert!(
        cases::check_workspace(ws)
            .unwrap_err()
            .to_string()
            .contains("unclassified oracle case")
    );
    fs::remove_file(&stray).unwrap();

    // Missing required case must fail.
    let req_path = ws.join(format!("oracle/cases/{}.json", ISSUE_19_REQUIRED_TRACES[0]));
    let req_orig = fs::read(&req_path).unwrap();
    fs::remove_file(&req_path).unwrap();
    assert!(
        cases::check_workspace(ws)
            .unwrap_err()
            .to_string()
            .contains("missing required Issue #19 oracle case")
    );
    fs::write(&req_path, &req_orig).unwrap();

    // Spread case without reverse navigation must fail.
    let mut no_rev: Value = serde_json::from_slice(&req_orig).unwrap();
    no_rev["steps"] = json!([
        { "do": "command", "name": "LoadAs", "args": ["{fixtures}\\zip\\even-10.zip"] },
        { "do": "command", "name": "NextPage" }
    ]);
    fs::write(&req_path, serde_json::to_vec(&no_rev).unwrap()).unwrap();
    assert!(
        cases::check_workspace(ws)
            .unwrap_err()
            .to_string()
            .contains("both forward and reverse navigation")
    );
    fs::write(&req_path, &req_orig).unwrap();

    // Copying synthetic sample into oracle/traces/ must be rejected, while a real decoded trace counts as captured.
    let fake_trace = ws.join("oracle/traces/divide-reverse-mid-page-rtl");
    copy_dir_recursive(&sample(), &fake_trace);
    assert!(
        cases::check_workspace(ws)
            .unwrap_err()
            .to_string()
            .contains("synthetic or zeroed fingerprints")
    );

    // Upgrade the temp trace to realistic Windows 46.3 fingerprints to test captured path, id mismatch, and missing decoded shot.
    let mut real_trace: Value =
        serde_json::from_slice(&fs::read(fake_trace.join("trace.json")).unwrap()).unwrap();
    real_trace["host"]["os"] = json!("Microsoft Windows 11 Pro 10.0.26100");
    real_trace["reference"]["package"]["file"] = json!("NeeView46.3.zip");
    real_trace["reference"]["package"]["revision"] = json!("46.3.1234");
    real_trace["reference"]["package"]["sha256"] = json!("a".repeat(64));
    real_trace["reference"]["exe_sha256"] = json!("b".repeat(64));
    fs::write(
        fake_trace.join("trace.json"),
        serde_json::to_vec(&real_trace).unwrap(),
    )
    .unwrap();
    let captured_report = cases::check_workspace(ws).unwrap();
    assert_eq!(captured_report.captured_required, 1);

    // Missing shot in decoded.json must fail.
    let orig_decoded = fs::read(fake_trace.join("decoded.json")).unwrap();
    fs::write(fake_trace.join("decoded.json"), b"{}").unwrap();
    assert!(
        cases::check_workspace(ws)
            .unwrap_err()
            .to_string()
            .contains("decoded.json is missing shot")
    );
    fs::write(fake_trace.join("decoded.json"), &orig_decoded).unwrap();

    // Trace id mismatching directory name must fail.
    let mut wrong_id_trace = real_trace.clone();
    wrong_id_trace["id"] = json!("other-trace");
    fs::write(
        fake_trace.join("trace.json"),
        serde_json::to_vec(&wrong_id_trace).unwrap(),
    )
    .unwrap();
    assert!(
        cases::check_workspace(ws)
            .unwrap_err()
            .to_string()
            .contains("does not match directory name")
    );
    fs::write(
        fake_trace.join("trace.json"),
        serde_json::to_vec(&real_trace).unwrap(),
    )
    .unwrap();

    fs::remove_file(fake_trace.join("decoded.json")).unwrap();
    assert!(
        cases::check_workspace(ws)
            .unwrap_err()
            .to_string()
            .contains("is incomplete")
    );
    fs::remove_dir_all(&fake_trace).unwrap();

    // Ledger citing an uncaptured replay:<id> must be rejected.
    let ledger_path = ws.join("ledger/neeview-46.3.toml");
    let ledger_text = fs::read_to_string(&ledger_path).unwrap();
    let patched = ledger_text.replacen(
        "tests = []",
        "tests = [\"replay:divide-reverse-mid-page-rtl\"]",
        1,
    );
    assert_ne!(patched, ledger_text);
    fs::write(&ledger_path, patched).unwrap();
    assert!(
        cases::check_workspace(ws)
            .unwrap_err()
            .to_string()
            .contains("no real captured trace under oracle/traces/")
    );
}

#[test]
fn oracle_decoder_reads_45_and_315_degree_rotations_for_manual_rotate() {
    let base = image::open(sample().join("shots/s0001_1_p001.png"))
        .unwrap()
        .into_rgb8();
    let rotate_deg = |deg: f64| -> Vec<u8> {
        let rad = deg.to_radians();
        let (sin, cos) = rad.sin_cos();
        let (w, h) = (base.width(), base.height());
        let side = w + h;
        let mut out = RgbImage::from_pixel(side, side, Rgb([128, 128, 128]));
        let (cx, cy) = (f64::from(side) / 2.0, f64::from(side) / 2.0);
        let (scx, scy) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
        for y in 0..side {
            for x in 0..side {
                let dx = f64::from(x) - cx;
                let dy = f64::from(y) - cy;
                let sx = dx * cos + dy * sin + scx;
                let sy = -dx * sin + dy * cos + scy;
                if sx >= 0.0 && sy >= 0.0 {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let (ux, uy) = (sx.round() as u32, sy.round() as u32);
                    if ux < w && uy < h {
                        out.put_pixel(x, y, *base.get_pixel(ux, uy));
                    }
                }
            }
        }
        png(out)
    };
    assert_eq!(
        decode_png(&rotate_deg(45.0)).unwrap(),
        [page(1, Half::Whole, 45, false)]
    );
    assert_eq!(
        decode_png(&rotate_deg(315.0)).unwrap(),
        [page(1, Half::Whole, 315, false)]
    );
}
