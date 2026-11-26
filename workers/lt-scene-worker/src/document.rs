//! Probe verdicts and the still-preview description shared by both sockets.

use lt_format_api::{
    AccessClass, AlphaMode, DecodeModes, DecodeTarget, Description, MediaClass, PixelFormat,
    ProbeResult, ProviderError, ProviderInfo,
};

use crate::parse::PREVIEW_EDGE;

/// Identity reported at hello.
#[must_use]
pub fn info() -> ProviderInfo {
    ProviderInfo {
        id: "org.leafturn.scene".into(),
        version: env!("CARGO_PKG_VERSION").into(),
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
        DecodeTarget::Full => Ok((PREVIEW_EDGE, PREVIEW_EDGE)),
        DecodeTarget::Scaled(0) => Err(ProviderError::OutputRejected("empty scale".into())),
        DecodeTarget::Scaled(edge) => {
            let edge = edge.min(512);
            Ok((edge, edge))
        }
        DecodeTarget::Region(_) => Err(ProviderError::Unsupported),
    }
}

/// One opaque RGBA preview page.
#[must_use]
pub fn description() -> Description {
    Description {
        width: PREVIEW_EDGE,
        height: PREVIEW_EDGE,
        format: PixelFormat::Rgba8,
        alpha: AlphaMode::Opaque,
        frames: Vec::new(),
        page_count: 1,
        orientation: 1,
        icc_profile: None,
        modes: DecodeModes {
            full: true,
            scaled: true,
            region: false,
        },
        peak_working_set: 32 << 20,
    }
}
