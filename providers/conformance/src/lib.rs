//! First-party provider conformance: built guest components and fixtures
//! for the PLAN §6.7 harness in `lt_format_host::conformance`.

/// The PNG provider as a component.
pub const PNG_GUEST: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/lt_png_guest.component.wasm"));

/// The fault-injection provider as a component.
pub const FAULT_GUEST: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/lt_fault_guest.component.wasm"));

/// The image-only EPUB provider as a component.
pub const EPUB_GUEST: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/lt_epub_guest.component.wasm"));

/// The SDK's starter plugin, built from `sdk/starter-wasm-plugin` as a
/// third party would build it.
pub const STARTER_GUEST: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/starter_wasm_plugin.component.wasm"
));

/// The starter plugin's core module before `wit-component` wraps it: what
/// a third party's `cargo build --target wasm32-unknown-unknown` produces.
pub const STARTER_CORE: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/guests/wasm32-unknown-unknown/release/starter_wasm_plugin.wasm"
));

/// The starter plugin's project: its manifest and license.
pub const STARTER_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdk/starter-wasm-plugin");

/// A third-party native plugin as the plugin manager sees one: the PNG
/// decoder under a provider ID outside Leafturn's own namespace. The
/// `example-worker` binary serves it.
#[cfg(target_os = "linux")]
pub struct ExamplePng {
    png: lt_png::PngProvider,
    info: lt_format_api::ProviderInfo,
}

#[cfg(target_os = "linux")]
impl ExamplePng {
    /// Its provider ID.
    pub const ID: &str = "org.example.png-worker";
}

#[cfg(target_os = "linux")]
impl Default for ExamplePng {
    fn default() -> Self {
        let png = lt_png::PngProvider::default();
        let info = lt_format_api::ProviderInfo {
            id: Self::ID.into(),
            ..lt_format_api::FormatProvider::info(&png).clone()
        };
        Self { png, info }
    }
}

#[cfg(target_os = "linux")]
impl lt_format_api::FormatProvider for ExamplePng {
    fn info(&self) -> &lt_format_api::ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        name_hint: Option<&str>,
    ) -> Result<lt_format_api::ProbeResult, lt_format_api::ProviderError> {
        self.png.probe(head, name_hint)
    }

    fn open(
        &mut self,
        source: Box<dyn lt_format_api::ByteSource>,
    ) -> Result<Box<dyn lt_format_api::Session>, lt_format_api::ProviderError> {
        self.png.open(source)
    }
}

pub mod fixtures {
    //! Deterministic inputs shared by the conformance suite and spike D.

    /// A smooth gradient with per-pixel noise, so PNG filters and deflate
    /// both work for a living. Returns RGBA8 rows.
    #[must_use]
    pub fn pixels(width: u32, height: u32) -> Vec<u8> {
        let mut state = 0x9e37_79b9_u32;
        let mut out = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let noise = state.to_le_bytes()[0] & 0x0f;
                let red = (x * 255 / width.max(1)).to_le_bytes()[0];
                let green = (y * 255 / height.max(1)).to_le_bytes()[0];
                let blue = ((x + y) * 127 / (width + height).max(1)).to_le_bytes()[0];
                out.extend_from_slice(&[red ^ noise, green ^ noise, blue, 0xff - noise]);
            }
        }
        out
    }

    /// [`pixels`] as a binary PPM (`P6`): their red, green and blue.
    #[must_use]
    pub fn ppm(width: u32, height: u32) -> Vec<u8> {
        let mut out = format!("P6\n# Leafturn conformance\n{width} {height}\n255\n").into_bytes();
        for [red, green, blue, _] in pixels(width, height).as_chunks::<4>().0 {
            out.extend_from_slice(&[*red, *green, *blue]);
        }
        out
    }

    /// What a PPM from [`ppm`] decodes to: [`pixels`], opaque.
    #[must_use]
    pub fn ppm_rgba(width: u32, height: u32) -> Vec<u8> {
        let mut out = pixels(width, height);
        for rgba in out.as_chunks_mut::<4>().0 {
            rgba[3] = 0xff;
        }
        out
    }

    /// A binary PGM (`P5`) of [`pixels`]' green channel scaled to
    /// `maxval`, which must be 1 to 255.
    #[must_use]
    pub fn pgm(width: u32, height: u32, maxval: u8) -> Vec<u8> {
        let mut out = format!("P5 {width} {height} {maxval}\n").into_bytes();
        out.extend(
            pixels(width, height)
                .as_chunks::<4>()
                .0
                .iter()
                .map(|[_, green, _, _]| {
                    u8::try_from(u32::from(*green) * u32::from(maxval) / 255)
                        .expect("at most maxval")
                }),
        );
        out
    }

    /// What a PGM from [`pgm`] decodes to: its samples scaled back to
    /// 0-255.
    #[must_use]
    pub fn pgm_gray(width: u32, height: u32, maxval: u8) -> Vec<u8> {
        let header = format!("P5 {width} {height} {maxval}\n").len();
        pgm(width, height, maxval)[header..]
            .iter()
            .map(|sample| {
                u8::try_from(u32::from(*sample) * 255 / u32::from(maxval)).expect("at most 255")
            })
            .collect()
    }

    /// [`pixels`] encoded as an RGBA8 PNG.
    #[must_use]
    pub fn png(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("in-memory writes succeed");
        writer
            .write_image_data(&pixels(width, height))
            .expect("sizes match");
        writer.finish().expect("in-memory writes succeed");
        out
    }
}
