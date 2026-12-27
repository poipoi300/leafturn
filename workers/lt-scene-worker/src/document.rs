//! Probe verdicts and the still-preview description shared by both sockets.

use lt_format_api::{
    AccessClass, AlphaMode, DecodeModes, DecodeTarget, Description, MediaClass, PixelFormat,
    ProbeResult, ProviderError, ProviderInfo,
};

use lt_format_api::scene::MAX_SCENE_EDGE;

/// The version reported at hello. Kept thumbnails and cached decodes are
/// keyed by it, so bump the `+rN` renderer revision in any change that can
/// alter the still previews drawn for the same scene, including moving a
/// rendering or glTF dependency's pin.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+r1");

/// Identity reported at hello.
#[must_use]
pub fn info() -> ProviderInfo {
    ProviderInfo {
        id: "org.leafturn.scene".into(),
        version: VERSION.into(),
        media: vec![MediaClass::Model3d],
        extensions: vec!["glb".into(), "gltf".into()],
    }
}

/// Classifies a head. Magic `glTF` wins; a JSON object with `asset` is weaker.
#[must_use]
pub fn probe(head: &[u8], name_hint: Option<&str>) -> ProbeResult {
    let named = name_hint.is_some_and(|name| {
        let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
        let extension = name.rsplit('.').next().unwrap_or(name);
        extension.eq_ignore_ascii_case("glb") || extension.eq_ignore_ascii_case("gltf")
    });
    if head.starts_with(b"glTF") {
        return hit(90);
    }
    let text = std::str::from_utf8(head).unwrap_or("");
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') && trimmed.contains("\"asset\"") {
        return hit(if named { 80 } else { 40 });
    }
    ProbeResult::NOT_MINE
}

fn hit(score: u8) -> ProbeResult {
    ProbeResult {
        score,
        media: MediaClass::Model3d,
        access: AccessClass::Random,
    }
}

/// The still preview is a square. `Scaled` clamps the edge to 512.
///
/// # Errors
///
/// [`ProviderError::OutputRejected`] for a zero scale and
/// [`ProviderError::Unsupported`] for a region.
pub fn output_size(target: DecodeTarget) -> Result<(u32, u32), ProviderError> {
    match target {
        DecodeTarget::Full => Ok((MAX_SCENE_EDGE, MAX_SCENE_EDGE)),
        DecodeTarget::Scaled(0) => Err(ProviderError::OutputRejected("empty scale".into())),
        DecodeTarget::Scaled(edge) => {
            let edge = edge.min(MAX_SCENE_EDGE);
            Ok((edge, edge))
        }
        DecodeTarget::Region(_) => Err(ProviderError::Unsupported),
    }
}

/// What a preview costs the host's still budget: the colour and depth planes
/// of one 512² draw. The source, buffers and triangles live in the worker
/// under their own caps and its address-space limit, not in the host's scratch.
pub const PREVIEW_WORKING_SET: u64 = 2 * (MAX_SCENE_EDGE as u64) * (MAX_SCENE_EDGE as u64) * 4;

/// One opaque RGBA preview page.
#[must_use]
pub fn description() -> Description {
    Description {
        width: MAX_SCENE_EDGE,
        height: MAX_SCENE_EDGE,
        format: PixelFormat::Rgba8,
        alpha: AlphaMode::Opaque,
        frames: Vec::new(),
        plays: lt_format_api::PlayCount::ONCE,
        page_count: 0,
        orientation: 0,
        icc_profile: None,
        color: Default::default(),
        modes: DecodeModes {
            full: true,
            scaled: true,
            region: false,
        },
        vector: false,
        peak_working_set: PREVIEW_WORKING_SET,
    }
}
