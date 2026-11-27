use std::fs;
use std::path::{Path, PathBuf};

use conformance::{STARTER_CORE, STARTER_DIR, STARTER_GUEST, fixtures};

use super::*;

/// A real minisign public key, from minisign-verify's documentation.
const MINISIGN_PUB: &str = "untrusted comment: minisign public key
RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3
";

/// Runs `cargo run -p xtask -- <words>` against `root` and returns what it
/// printed and how it ended.
fn xtask(root: &Path, words: &[&str]) -> (String, Result<(), String>) {
    let args: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
    let mut out = Vec::new();
    let result = crate::run(&args, root, &mut out).map_err(|error| error.to_string());
    (String::from_utf8(out).unwrap(), result)
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// The SDK starter packaged as an author would package it: its manifest,
/// its license and the component the starter builds to.
fn starter(dir: &Path, payload: &[u8]) -> PathBuf {
    let plugin = dir.join("netpbm");
    fs::create_dir(&plugin).unwrap();
    for file in ["leafturn-plugin.toml", "LICENSE"] {
        fs::copy(Path::new(STARTER_DIR).join(file), plugin.join(file)).unwrap();
    }
    fs::write(plugin.join("netpbm.wasm"), payload).unwrap();
    plugin
}

#[test]
fn componentize_wraps_a_core_module_as_the_sdk_build_does() {
    let dir = tempfile::tempdir().unwrap();
    let core = dir.path().join("starter.wasm");
    let component = dir.path().join("netpbm.wasm");
    fs::write(&core, STARTER_CORE).unwrap();
    let (printed, result) = xtask(
        dir.path(),
        &["plugin", "componentize", text(&core), text(&component)],
    );
    result.unwrap();
    assert_eq!(fs::read(&component).unwrap(), STARTER_GUEST);
    assert_eq!(
        printed,
        format!(
            "wrote {}: {} bytes, SHA-256 {}\n",
            component.display(),
            STARTER_GUEST.len(),
            PayloadHash::of(STARTER_GUEST)
        )
    );

    fs::write(&core, b"not wasm").unwrap();
    let error = xtask(
        dir.path(),
        &["plugin", "componentize", text(&core), text(&component)],
    )
    .1
    .unwrap_err();
    assert!(
        error.contains("starter.wasm does not componentize: "),
        "{error}"
    );
    let absent = dir.path().join("absent.wasm");
    let error = xtask(
        dir.path(),
        &["plugin", "componentize", text(&absent), text(&component)],
    )
    .1
    .unwrap_err();
    assert!(
        error.starts_with(&format!("{}: ", absent.display())),
        "{error}"
    );
}

#[test]
fn the_starter_package_validates_and_reports_what_review_shows() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = starter(dir.path(), STARTER_GUEST);
    let key = dir.path().join("author.pub");
    fs::write(&key, MINISIGN_PUB).unwrap();
    let (printed, result) = xtask(
        dir.path(),
        &["plugin", "validate", text(&plugin), "--key", text(&key)],
    );
    result.unwrap();
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(
        lines[0],
        "org.example.netpbm 0.1.0 (Netpbm images, wasm plugin, API 1.0)"
    );
    assert_eq!(
        lines[1],
        format!(
            "payload netpbm.wasm: {} bytes, SHA-256 {}",
            STARTER_GUEST.len(),
            PayloadHash::of(STARTER_GUEST)
        )
    );
    assert!(lines.contains(&"Opens: still"), "{printed}");
    assert!(
        lines.contains(
            &"unsigned: Leafturn lists it as Unsigned Wasm and keeps a banner up while it runs"
        ),
        "{printed}"
    );
    assert!(lines.contains(
        &"warning: plugin.sha256 is not set; a signed manifest must pin the payload's hash"
    ));
    assert_eq!(lines.last(), Some(&"passed"));
}

#[test]
fn the_validator_fails_on_what_keeps_a_plugin_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = starter(dir.path(), b"not wasm");
    let (printed, result) = xtask(dir.path(), &["plugin", "validate", text(&plugin)]);
    assert_eq!(
        result.unwrap_err(),
        "1 problem(s) keep the plugin from being enabled"
    );
    assert!(
        printed
            .lines()
            .any(|line| line.starts_with("error: payload: compile failed")),
        "{printed}"
    );

    let key = dir.path().join("broken.pub");
    fs::write(&key, "untrusted comment: no key here\nnot base64\n").unwrap();
    let error = xtask(
        dir.path(),
        &["plugin", "validate", text(&plugin), "--key", text(&key)],
    )
    .1
    .unwrap_err();
    assert_eq!(
        error,
        format!(
            "--key {}: `not base64` is not a minisign public key",
            key.display()
        )
    );
    let absent = dir.path().join("absent.pub");
    let error = xtask(
        dir.path(),
        &["plugin", "validate", text(&plugin), "--key", text(&absent)],
    )
    .1
    .unwrap_err();
    assert!(
        error.starts_with(&format!("{}: ", absent.display())),
        "{error}"
    );
}

#[test]
fn conformance_runs_each_sample_and_holds_it_to_a_pinned_frame() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = starter(dir.path(), STARTER_GUEST);
    let ppm = dir.path().join("page.ppm");
    // An `=` that does not start a frame hash stays part of the path.
    let pgm = dir.path().join("gray=1.pgm");
    fs::write(&ppm, fixtures::ppm(5, 3)).unwrap();
    fs::write(&pgm, fixtures::pgm(4, 2, 255)).unwrap();
    let (printed, result) = xtask(
        dir.path(),
        &[
            "plugin",
            "conformance",
            text(&plugin),
            text(&ppm),
            text(&pgm),
        ],
    );
    result.unwrap();
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(lines[0], "ok    identity: reports org.example.netpbm");
    assert_eq!(lines[1], "ok    extensions: pgm, ppm, pnm");
    assert_eq!(lines[2], "ok    probe page.ppm: score 100");
    assert!(lines.contains(&"ok    probe gray=1.pgm: score 100"));
    assert_eq!(lines.len(), 9, "{printed}");
    assert!(lines.iter().all(|line| line.starts_with("ok    ")));
    let frame = lines
        .iter()
        .find_map(|line| line.strip_prefix("ok    decode page.ppm: 5x3 Rgba8, frame hash "))
        .unwrap();

    let pinned = format!("{}={frame}", ppm.display());
    let (_, result) = xtask(
        dir.path(),
        &["plugin", "conformance", text(&plugin), &pinned],
    );
    result.unwrap();
    let wrong = format!("{}={}", ppm.display(), "0".repeat(64));
    let (printed, result) = xtask(
        dir.path(),
        &["plugin", "conformance", text(&plugin), &wrong],
    );
    assert_eq!(result.unwrap_err(), "1 conformance check(s) failed");
    assert!(
        printed.contains(&format!(
            "FAIL  decode page.ppm: frame hash {frame} differs from the expected {}",
            "0".repeat(64)
        )),
        "{printed}"
    );
}

#[test]
fn conformance_reports_a_plugin_that_does_not_start_or_a_missing_sample() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = starter(dir.path(), b"not wasm");
    let sample = dir.path().join("page.ppm");
    fs::write(&sample, fixtures::ppm(2, 2)).unwrap();
    let error = xtask(
        dir.path(),
        &["plugin", "conformance", text(&plugin), text(&sample)],
    )
    .1
    .unwrap_err();
    assert!(
        error.starts_with("the plugin did not start: the component did not load"),
        "{error}"
    );
    let absent = dir.path().join("absent.ppm");
    let error = xtask(
        dir.path(),
        &["plugin", "conformance", text(&plugin), text(&absent)],
    )
    .1
    .unwrap_err();
    assert!(
        error.starts_with(&format!("{}: ", absent.display())),
        "{error}"
    );
}

#[test]
fn a_plugin_that_breaks_a_check_fails_conformance() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = starter(dir.path(), STARTER_GUEST);
    let manifest = plugin.join("leafturn-plugin.toml");
    let text_manifest = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        text_manifest.replace(
            "extensions = [\"pgm\", \"ppm\", \"pnm\"]",
            "extensions = [\"pgm\"]",
        ),
    )
    .unwrap();
    let sample = dir.path().join("page.ppm");
    fs::write(&sample, fixtures::ppm(2, 2)).unwrap();
    let (printed, result) = xtask(
        dir.path(),
        &["plugin", "conformance", text(&plugin), text(&sample)],
    );
    assert_eq!(result.unwrap_err(), "1 conformance check(s) failed");
    assert!(
        printed.contains("FAIL  extensions: the payload lists [pgm, ppm, pnm], the manifest [pgm]"),
        "{printed}"
    );
}

#[test]
fn sync_wit_makes_the_sdk_copy_exact() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let hosted = root.join(WIT);
    fs::create_dir_all(&hosted).unwrap();
    fs::write(hosted.join("format.wit"), "package lt:format@1.0.0;\n").unwrap();
    fs::write(hosted.join("extra.wit"), "interface extra {}\n").unwrap();
    fs::write(hosted.join("notes.md"), "not WIT\n").unwrap();
    let sdk = root.join(SDK_WIT);
    fs::create_dir_all(&sdk).unwrap();
    fs::write(sdk.join("format.wit"), "stale\n").unwrap();
    fs::write(sdk.join("removed.wit"), "interface removed {}\n").unwrap();

    let (printed, result) = xtask(root, &["plugin", "sync-wit"]);
    result.unwrap();
    assert_eq!(
        printed,
        "copied 2 file(s) from wit/lt-format@1 to sdk/wit/lt-format@1\n"
    );
    let mut copied: Vec<String> = fs::read_dir(&sdk)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    copied.sort();
    assert_eq!(copied, ["extra.wit", "format.wit"]);
    for name in copied {
        assert_eq!(
            fs::read(sdk.join(&name)).unwrap(),
            fs::read(hosted.join(&name)).unwrap()
        );
    }

    let elsewhere = root.join("elsewhere");
    let error = xtask(&elsewhere, &["plugin", "sync-wit"]).1.unwrap_err();
    assert!(
        error.starts_with(&format!("{}: ", elsewhere.join(WIT).display())),
        "{error}"
    );
}

#[test]
fn malformed_plugin_commands_print_usage() {
    let dir = tempfile::tempdir().unwrap();
    for words in [
        &["plugin"][..],
        &["plugin", "validate"],
        &["plugin", "validate", "dir", "--key"],
        &["plugin", "validate", "dir", "--trust", "key.pub"],
        &["plugin", "conformance", "dir"],
        &["plugin", "componentize", "core.wasm"],
        &["plugin", "sync-wit", "--check"],
        &["plugin", "publish"],
    ] {
        let error = xtask(dir.path(), words).1.unwrap_err();
        assert!(
            error.starts_with("usage: plugin validate <dir>"),
            "{words:?}: {error}"
        );
    }
}
