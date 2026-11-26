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
