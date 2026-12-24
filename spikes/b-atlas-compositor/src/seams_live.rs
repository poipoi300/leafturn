//! Compares the two captures of the probe's seams scenario.
//!
//! Window 0 drew a checkerboard page as tiles and window 1 drew the same
//! level texels as one unsplit image, both with the snapped view the probe
//! recorded. Inside the page's clip every difference is a tiling artefact;
//! pixels within one device pixel of a tile edge form the seam band. Level
//! pixels point-sample level-0 centres, so a 1 px checkerboard is flat at
//! level 1 and only a 2 px one puts a 1 px pattern across level-1 seams. The
//! report says which pattern ran and how much contrast the reference shows
//! across the seams, and a capture without enough of it fails.

use image::RgbaImage;
use serde_json::{Value, json};

/// The scene a probe window recorded in `seam_scene`.
#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    /// Device pixels per source pixel, horizontally.
    pub a: f64,
    /// Device pixels per source pixel, vertically.
    pub d: f64,
    /// Device position of source x = 0.
    pub e: f64,
    /// Device position of source y = 0.
    pub f: f64,
    /// Source pixels per tile at the drawn level.
    pub span: f64,
    /// Tile columns at the drawn level.
    pub cols: u32,
    /// Tile rows at the drawn level.
    pub rows: u32,
    /// The page's device clip: left, top, right, bottom.
    pub clip: [f64; 4],
    /// The pyramid level drawn.
    pub level: u8,
    /// The page's pattern; probes before #156 drew only `checker1px`.
    pub pattern: String,
}

impl Scene {
    /// Reads a recorded scene.
    ///
    /// # Errors
    ///
    /// Names the first missing or mistyped field.
    pub fn from_json(value: &Value) -> Result<Self, String> {
        let number = |key: &str| {
            value[key]
                .as_f64()
                .ok_or_else(|| format!("seam_scene.{key} is missing"))
        };
        let count = |key: &str| {
            value[key]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| format!("seam_scene.{key} is missing"))
        };
        let (a, d, e, f) = (number("a")?, number("d")?, number("e")?, number("f")?);
        let (span, cols, rows) = (number("span")?, count("cols")?, count("rows")?);
        let level = u8::try_from(count("level")?).map_err(|_| "seam_scene.level is not a level")?;
        let pattern = match &value["pattern"] {
            Value::Null => "checker1px".to_owned(),
            Value::String(pattern) => pattern.clone(),
            _ => return Err("seam_scene.pattern is not a name".into()),
        };
        let clip: Vec<f64> = value["clip"]
            .as_array()
            .ok_or("seam_scene.clip is missing")?
            .iter()
            .map(|v| v.as_f64().ok_or("seam_scene.clip holds a non-number"))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            a,
            d,
            e,
            f,
            span,
            cols,
            rows,
            clip: clip
                .try_into()
                .map_err(|_| "seam_scene.clip needs four numbers")?,
            level,
            pattern,
        })
    }
}

/// The largest difference, in 8-bit codes, that a seam or interior pixel may
/// show and still pass: the bound `crates/lt-ui/tests/integration/seams.rs` holds the
/// shipped tiling to on GPUI's headless renderer.
pub const TOLERANCE: u8 = 3;

/// The least contrast, in 8-bit codes, the reference must show across the
/// seams for a capture to prove anything: the bound
/// `crates/lt-ui/tests/integration/seams.rs` asks of its level-1 cases (measured 143 at
/// zoom 0.4).
pub const MIN_SEAM_CONTRAST: u8 = 100;

/// Device pixels next to the clip's edge left out of the seam contrast. The
/// page's last level pixel is clamped to a different level-0 pixel, so it can
/// differ from a level that is otherwise flat, and at a fractional output
/// scale the background bleeds a pixel into the clip.
const CONTRAST_INSET: f64 = 2.0;

/// Seam-band and interior differences between the tiled and unsplit
/// captures, plus pixels where the tiles show `background` but the reference
/// does not.
///
/// `seam_contrast` is the reference's largest per-channel contrast over the
/// seam band, at least [`CONTRAST_INSET`] inside the clip: zero when the
/// drawn level is flat across the seams and no seam can show. `pass` holds
/// when the clip holds seam pixels, the seam contrast reaches
/// [`MIN_SEAM_CONTRAST`], nothing cracks and no difference is above
/// [`TOLERANCE`].
///
/// # Panics
///
/// Panics when the captures differ in size.
#[must_use]
pub fn compare(
    tiles: &RgbaImage,
    reference: &RgbaImage,
    scene: &Scene,
    background: [u8; 3],
) -> Value {
    assert_eq!(
        tiles.dimensions(),
        reference.dimensions(),
        "captures differ in size"
    );
    let edges = |origin: f64, scale: f64, count: u32| -> Vec<f64> {
        (1..count)
            .map(|i| origin + scale * scene.span * f64::from(i))
            .collect()
    };
    let x_edges = edges(scene.e, scene.a, scene.cols);
    let y_edges = edges(scene.f, scene.d, scene.rows);
    let near = |v: f64, edges: &[f64]| edges.iter().any(|&e| (v - e).abs() < 1.0);
    let is_background = |p: &image::Rgba<u8>| {
        p.0[..3]
            .iter()
            .zip(background)
            .all(|(a, b)| a.abs_diff(b) <= 1)
    };
    let [left, top, right, bottom] = scene.clip;
    let inset = |cx: f64, cy: f64| {
        cx - left >= CONTRAST_INSET
            && right - cx >= CONTRAST_INSET
            && cy - top >= CONTRAST_INSET
            && bottom - cy >= CONTRAST_INSET
    };
    let (mut seam, mut interior) = ((0u64, 0u8, 0u64), (0u64, 0u8, 0u64));
    let mut cracks = 0u64;
    let (mut darkest, mut lightest) = ([u8::MAX; 3], [u8::MIN; 3]);
    for (x, y, pixel) in tiles.enumerate_pixels() {
        let (cx, cy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
        if cx < left || cy < top || cx >= right || cy >= bottom {
            continue;
        }
        let expected = reference.get_pixel(x, y);
        if is_background(pixel) && !is_background(expected) {
            cracks += 1;
        }
        let diff = pixel.0[..3]
            .iter()
            .zip(&expected.0[..3])
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .expect("three channels");
        let in_seam = near(cx, &x_edges) || near(cy, &y_edges);
        if in_seam && inset(cx, cy) {
            for (channel, &value) in expected.0[..3].iter().enumerate() {
                darkest[channel] = darkest[channel].min(value);
                lightest[channel] = lightest[channel].max(value);
            }
        }
        let band = if in_seam { &mut seam } else { &mut interior };
        band.0 += 1;
        band.1 = band.1.max(diff);
        band.2 += u64::from(diff);
    }
    let contrast = (0..3)
        .map(|channel| lightest[channel].saturating_sub(darkest[channel]))
        .max()
        .expect("three channels");
    #[allow(clippy::cast_precision_loss)] // Means are reported, not compared exactly.
    let mean = |(n, _, sum): (u64, u8, u64)| if n == 0 { 0.0 } else { sum as f64 / n as f64 };
    json!({
        "level": scene.level, "pattern": scene.pattern,
        "seam_pixels": seam.0, "seam_max": seam.1, "seam_mean": mean(seam),
        "interior_pixels": interior.0, "interior_max": interior.1, "interior_mean": mean(interior),
        "cracks": cracks,
        "seam_contrast": contrast,
        "pass": seam.0 > 0 && contrast >= MIN_SEAM_CONTRAST && cracks == 0
            && seam.1 <= TOLERANCE && interior.1 <= TOLERANCE,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> Scene {
        Scene::from_json(&json!({
            "a": 1.0, "d": 1.0, "e": 0.0, "f": 0.0, "level": 1, "pattern": "checker2px",
            "span": 10.0, "cols": 3, "rows": 2, "clip": [0.0, 0.0, 25.0, 15.0],
        }))
        .expect("complete scene")
    }

    fn checker() -> RgbaImage {
        RgbaImage::from_fn(30, 20, |x, y| {
            if (x + y) % 2 == 0 {
                image::Rgba([0, 0, 0, 255])
            } else {
                image::Rgba([255; 4])
            }
        })
    }

    #[test]
    fn identical_captures_show_no_difference() {
        let report = compare(&checker(), &checker(), &scene(), [31, 31, 33]);
        assert_eq!(
            (report["seam_max"].as_u64(), report["interior_max"].as_u64()),
            (Some(0), Some(0))
        );
        // Seam band: columns 9, 10, 19, 20 and rows 9, 10 inside the 25 × 15 clip.
        assert_eq!(
            report["seam_pixels"].as_u64().unwrap() + report["interior_pixels"].as_u64().unwrap(),
            25 * 15
        );
        assert_eq!(report["cracks"], 0);
        assert_eq!(
            (&report["level"], &report["pattern"]),
            (&json!(1), &json!("checker2px"))
        );
        assert_eq!(report["seam_contrast"], 255, "the seams cross a pattern");
        assert_eq!(report["pass"], true);
    }

    #[test]
    fn a_flat_reference_proves_nothing_and_small_differences_still_pass() {
        let flat = RgbaImage::from_pixel(30, 20, image::Rgba([200, 10, 10, 255]));
        let report = compare(&flat, &flat, &scene(), [31, 31, 33]);
        assert_eq!(report["seam_contrast"], 0, "a flat colour has no contrast");
        assert_eq!(report["pass"], false, "a flat level cannot show a seam");
        // Contrast only at the clip's edge, like a level's clamped last
        // column or background bleeding in at 150%, does not count.
        let mut edged = flat.clone();
        for y in 0..20 {
            edged.put_pixel(24, y, image::Rgba([0, 255, 255, 255]));
        }
        for x in 0..30 {
            edged.put_pixel(x, 0, image::Rgba([255, 0, 255, 255]));
        }
        let report = compare(&edged, &edged, &scene(), [31, 31, 33]);
        assert_eq!(report["seam_contrast"], 0);
        assert_eq!(report["pass"], false);
        // Some contrast is not enough: the seams must cross a pattern.
        let faint = RgbaImage::from_fn(30, 20, |x, y| {
            image::Rgba([0, 0, if (x + y) % 2 == 0 { 0 } else { 99 }, 255])
        });
        let report = compare(&faint, &faint, &scene(), [31, 31, 33]);
        assert_eq!(report["seam_contrast"], 99);
        assert_eq!(report["pass"], false);
        let mut tiles = checker();
        tiles.put_pixel(10, 4, image::Rgba([3, 0, 0, 255]));
        let report = compare(&tiles, &checker(), &scene(), [31, 31, 33]);
        assert_eq!(
            (&report["seam_max"], &report["pass"]),
            (&json!(3), &json!(true))
        );
        tiles.put_pixel(10, 4, image::Rgba([4, 0, 0, 255]));
        let report = compare(&tiles, &checker(), &scene(), [31, 31, 33]);
        assert_eq!(report["pass"], false, "four codes is a seam");
    }

    #[test]
    fn a_clip_without_a_tile_edge_proves_nothing() {
        let mut one_tile = scene();
        (one_tile.cols, one_tile.rows) = (1, 1);
        let report = compare(&checker(), &checker(), &one_tile, [31, 31, 33]);
        assert_eq!(
            (&report["seam_pixels"], &report["seam_contrast"]),
            (&json!(0), &json!(0))
        );
        assert_eq!(report["pass"], false);
    }

    /// The seams scenario's page at `level`, one device pixel per level
    /// pixel, padded to whole tiles as `lt_ui::probe::seam_reference` pads
    /// it, with the scene the probe would record for it.
    fn seam_page_level(pattern: lt_raster::source::Pattern, level: u8) -> (RgbaImage, Scene) {
        use lt_core::pyramid::{Pyramid, TileGrid};
        let interior = TileGrid::DEFAULT.interior();
        let page = Pyramid::new(interior * 4 + 223, interior * 3 + 97, TileGrid::DEFAULT);
        let card =
            lt_raster::source::TestCard::new(page.clone(), pattern, std::time::Duration::ZERO);
        let dims = page.level(level);
        let image = RgbaImage::from_fn(dims.cols * interior, dims.rows * interior, |x, y| {
            let (sx, sy) = card.source_pixel(level, x.min(dims.width - 1), y.min(dims.height - 1));
            let [b, g, r, a] = pattern.sample(sx, sy, page.width(), page.height());
            image::Rgba([r, g, b, a])
        });
        let scale = 1.0 / page.level_scale(level);
        let device = |v: u32| (f64::from(v) * scale).round();
        let scene = Scene {
            a: scale,
            d: scale,
            e: 0.0,
            f: 0.0,
            span: f64::from(interior) * page.level_scale(level),
            cols: dims.cols,
            rows: dims.rows,
            clip: [0.0, 0.0, device(page.width()), device(page.height())],
            level,
            pattern: format!("{pattern:?}"),
        };
        (image, scene)
    }

    #[test]
    fn level_one_of_the_1px_checkerboard_fails_and_of_the_2px_one_passes() {
        use lt_raster::source::Pattern;
        // Level 1 point-samples the 1 px checkerboard into one colour, except
        // its last column and row, which clamp to the page's last level-0
        // pixel and sit on the clip's edge.
        let (flat, scene) = seam_page_level(Pattern::Checker1px, 1);
        let last = |image: &RgbaImage| image.get_pixel(1131, 400).0;
        assert_ne!(
            last(&flat),
            flat.get_pixel(1130, 400).0,
            "the clamped column differs"
        );
        let report = compare(&flat, &flat, &scene, SEAM_BACKGROUND);
        assert_eq!(report["seam_contrast"], 0, "{report}");
        assert_eq!(report["pass"], false);
        let (checker, scene) = seam_page_level(Pattern::Checker2px, 1);
        let report = compare(&checker, &checker, &scene, SEAM_BACKGROUND);
        assert_eq!(report["seam_contrast"], 255, "{report}");
        assert_eq!(report["pass"], true);
    }

    #[test]
    fn spike_bs_flat_level_one_captures_fail() {
        // Spike B's live level-1 captures drew the 1 px checkerboard: the
        // clip shows contrast only at its edge (159 and 100 codes), so the
        // captures agree perfectly and still prove nothing about seams.
        let captures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/spikes/b-atlas-compositor/captures");
        let scene = Scene::from_json(&json!({
            "a": 0.4, "d": 0.4, "e": 827, "f": 394, "level": 1, "span": 1020,
            "cols": 3, "rows": 2, "clip": [827, 394, 1732, 1045],
        }))
        .expect("the scene spike B recorded");
        for run in ["seams-1.25-0.4-amd", "seams-1.5-0.4-amd"] {
            let load = |output: &str| {
                image::open(captures.join(format!("{run}-{output}.png")))
                    .expect("spike B's capture")
                    .into_rgba8()
            };
            let report = compare(
                &load("HEADLESS-1"),
                &load("HEADLESS-2"),
                &scene,
                SEAM_BACKGROUND,
            );
            assert_eq!(
                (
                    &report["seam_max"],
                    &report["cracks"],
                    &report["seam_contrast"]
                ),
                (&json!(0), &json!(0), &json!(0)),
                "{run}: {report}"
            );
            assert_eq!(report["pass"], false, "{run}");
        }
    }

    #[test]
    fn differences_at_tile_edges_count_as_seams_and_background_as_cracks() {
        let mut tiles = checker();
        tiles.put_pixel(10, 3, image::Rgba([31, 31, 33, 255]));
        tiles.put_pixel(4, 4, image::Rgba([128, 128, 128, 255]));
        tiles.put_pixel(27, 4, image::Rgba([0, 255, 0, 255]));
        let report = compare(&tiles, &checker(), &scene(), [31, 31, 33]);
        assert_eq!(report["seam_max"], 224);
        assert_eq!(report["interior_max"], 128);
        assert_eq!(report["cracks"], 1, "column 27 is outside the clip");
        assert_eq!(report["pass"], false);
    }

    #[test]
    fn incomplete_scenes_are_refused_by_name() {
        assert_eq!(
            Scene::from_json(&json!({"a": 1.0})),
            Err("seam_scene.d is missing".to_owned())
        );
        let short = json!({"a": 1, "d": 1, "e": 0, "f": 0, "level": 0, "span": 1, "cols": 1, "rows": 1, "clip": [0, 0]});
        assert_eq!(
            Scene::from_json(&short),
            Err("seam_scene.clip needs four numbers".to_owned())
        );
        let mut scene = short;
        scene["clip"] = json!([0, 0, 1, 1]);
        assert_eq!(
            Scene::from_json(&scene).map(|scene| scene.pattern),
            Ok("checker1px".to_owned()),
            "records from before #156 drew the 1 px checkerboard"
        );
        scene["level"] = json!(300);
        assert_eq!(
            Scene::from_json(&scene),
            Err("seam_scene.level is not a level".to_owned())
        );
        scene["level"] = json!(1);
        scene["pattern"] = json!(2);
        assert_eq!(
            Scene::from_json(&scene),
            Err("seam_scene.pattern is not a name".to_owned())
        );
    }
}

/// The seams scenario's magenta background, which a crack exposes.
pub const SEAM_BACKGROUND: [u8; 3] = [255, 0, 255];

/// Compares every capture pair of a seams run directory: each
/// `shot-*-HEADLESS-1.png` (tiles) with its `HEADLESS-2` partner (unsplit),
/// using the scene window 0 recorded in `probe.jsonl`.
///
/// # Errors
///
/// Fails when the run lacks a recorded scene, a capture or its partner.
pub fn analyze_run(dir: &std::path::Path) -> Result<Vec<Value>, String> {
    let probe = std::fs::read_to_string(dir.join("probe.jsonl"))
        .map_err(|e| format!("probe.jsonl: {e}"))?;
    let records = crate::analyze::parse_lines(&probe).map_err(|e| format!("probe.jsonl: {e}"))?;
    let scene = records
        .iter()
        .find(|r| r["window"] == 0 && r["seam_scene"].is_object())
        .ok_or("no window-0 record carries a seam_scene")?;
    let scene = Scene::from_json(&scene["seam_scene"])?;
    let mut tiles: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().ends_with("-HEADLESS-1.png"))
        .collect();
    tiles.sort();
    if tiles.is_empty() {
        return Err("no HEADLESS-1 capture".into());
    }
    tiles
        .iter()
        .map(|path| {
            let partner = std::path::PathBuf::from(
                path.to_string_lossy()
                    .replace("-HEADLESS-1.png", "-HEADLESS-2.png"),
            );
            let load = |p: &std::path::Path| {
                image::open(p)
                    .map(|i| i.into_rgba8())
                    .map_err(|e| format!("{}: {e}", p.display()))
            };
            let mut report = compare(&load(path)?, &load(&partner)?, &scene, SEAM_BACKGROUND);
            report["capture"] = json!(path.file_name().map(|n| n.to_string_lossy().into_owned()));
            Ok(report)
        })
        .collect()
}

/// Every capture report of the run directories, each naming its run.
///
/// # Errors
///
/// Fails when no directory is given, or names the first run that cannot be
/// analysed.
pub fn analyze_runs(dirs: &[String]) -> Result<Vec<Value>, String> {
    if dirs.is_empty() {
        return Err("no run directory given (usage: seams-live RUN_DIR…)".into());
    }
    let mut reports = Vec::new();
    for dir in dirs {
        for mut report in
            analyze_run(std::path::Path::new(dir)).map_err(|e| format!("{dir}: {e}"))?
        {
            report["run"] = json!(dir);
            reports.push(report);
        }
    }
    Ok(reports)
}

/// Whether there was at least one report and every report passed.
#[must_use]
pub fn all_pass(reports: &[Value]) -> bool {
    !reports.is_empty() && reports.iter().all(|report| report["pass"] == true)
}

#[cfg(test)]
mod run_tests {
    use super::*;

    #[test]
    fn a_run_directory_pairs_its_captures() {
        let dir = std::env::temp_dir().join(format!("seams-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let image = RgbaImage::from_fn(8, 8, |x, y| {
            image::Rgba([200, 10, if (x + y) % 2 == 0 { 10 } else { 250 }, 255])
        });
        image
            .save(dir.join("shot-4s-HEADLESS-1.png"))
            .expect("png writes");
        image
            .save(dir.join("shot-4s-HEADLESS-2.png"))
            .expect("png writes");
        let scene = json!({"a": 1, "d": 1, "e": 0, "f": 0, "level": 1, "pattern": "checker2px", "span": 4, "cols": 2, "rows": 2, "clip": [0, 0, 8, 8]});
        std::fs::write(
            dir.join("probe.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"window": 1, "seam_scene": scene}),
                json!({"window": 0, "seam_scene": scene})
            ),
        )
        .expect("probe writes");
        let reports = analyze_run(&dir).expect("a complete run");
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["capture"], "shot-4s-HEADLESS-1.png");
        assert_eq!(reports[0]["seam_max"], 0);
        assert_eq!(reports[0]["level"], 1);
        assert!(all_pass(&reports), "{}", reports[0]);
        let name = dir.to_string_lossy().into_owned();
        let tagged = analyze_runs(std::slice::from_ref(&name)).expect("one run");
        assert_eq!(tagged[0]["run"], json!(name));
        assert!(
            analyze_runs(&[]).is_err_and(|e| e.contains("no run directory")),
            "no directory proves nothing"
        );
        assert!(!all_pass(&[json!({"pass": false})]));
        assert!(!all_pass(&[]), "no capture proves nothing");
        std::fs::remove_file(dir.join("shot-4s-HEADLESS-2.png")).expect("remove");
        assert!(analyze_run(&dir).is_err_and(|e| e.contains("HEADLESS-2")));
        assert!(analyze_runs(&[name]).is_err_and(|e| e.contains("HEADLESS-2")));
        std::fs::write(dir.join("probe.jsonl"), "{\"window\":0}\n").expect("probe writes");
        assert_eq!(
            analyze_run(&dir),
            Err("no window-0 record carries a seam_scene".into())
        );
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert!(analyze_run(&dir).is_err_and(|e| e.contains("probe.jsonl")));
    }
}
