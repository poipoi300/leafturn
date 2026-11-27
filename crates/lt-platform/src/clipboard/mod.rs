//! What Leafturn puts on the system clipboard, and the owned writers that put
//! it there where the UI toolkit cannot.
//!
//! GPUI's Wayland data source offers text types only, so an image copy needs
//! its own writer: [`wayland::WaylandClipboard`].

use std::{io::Cursor, sync::Arc};

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub mod wayland;

/// The MIME type an image copy is offered under.
pub const PNG_MIME: &str = "image/png";

/// The chunk every complete PNG ends with: zero length, `IEND`, its CRC.
const IEND: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];

/// An encoded PNG whose header decodes and whose stream is complete.
///
/// The bytes are shared, so serving many paste requests copies nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImagePng(Arc<[u8]>);

impl ImagePng {
    /// Checks that `bytes` is a PNG a paste target can decode.
    ///
    /// # Errors
    ///
    /// [`PngError::Invalid`] when the signature or header chunk does not
    /// decode, and [`PngError::Truncated`] when the stream lacks its final
    /// `IEND` chunk.
    pub fn new(bytes: impl Into<Arc<[u8]>>) -> Result<Self, PngError> {
        let bytes = bytes.into();
        png::Decoder::new(Cursor::new(&*bytes))
            .read_info()
            .map_err(|error| PngError::Invalid(error.to_string()))?;
        if !bytes.ends_with(&IEND) {
            return Err(PngError::Truncated);
        }
        Ok(Self(bytes))
    }

    /// The encoded bytes, exactly as given.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    pub(crate) fn shared(&self) -> Arc<[u8]> {
        Arc::clone(&self.0)
    }
}

/// Why bytes are not a usable PNG.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PngError {
    /// The signature or the header chunk does not decode.
    #[error("not a PNG: {0}")]
    Invalid(String),
    /// The stream stops before its `IEND` chunk.
    #[error("the PNG stream is truncated before its IEND chunk")]
    Truncated,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A valid `width`×`height` RGBA PNG whose pixels barely compress.
    pub(crate) fn noisy_png(width: u32, height: u32) -> Vec<u8> {
        let mut encoded = Vec::new();
        let mut encoder = png::Encoder::new(&mut encoded, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let mut state = 0x2545_F491_u32;
        let pixels: Vec<u8> = (0..width * height * 4)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state.to_le_bytes()[0]
            })
            .collect();
        writer.write_image_data(&pixels).unwrap();
        writer.finish().unwrap();
        encoded
    }

    #[test]
    fn a_complete_png_is_kept_byte_for_byte() {
        let encoded = noisy_png(3, 2);
        let image = ImagePng::new(encoded.clone()).unwrap();
        assert_eq!(image.bytes(), encoded.as_slice());
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        assert_eq!(&*image.shared(), encoded.as_slice());
    }

    #[test]
    fn bytes_without_the_signature_are_refused() {
        let error = ImagePng::new(b"GIF89a not a png".to_vec()).unwrap_err();
        assert!(matches!(error, PngError::Invalid(_)), "{error:?}");
        assert!(matches!(
            ImagePng::new(Vec::new()),
            Err(PngError::Invalid(_))
        ));
    }

    #[test]
    fn a_corrupt_header_chunk_is_refused() {
        let mut encoded = noisy_png(3, 2);
        // The IHDR width field; its CRC no longer matches.
        encoded[16] ^= 0xFF;
        assert!(matches!(ImagePng::new(encoded), Err(PngError::Invalid(_))));
    }

    #[test]
    fn a_stream_cut_before_iend_is_truncated() {
        let encoded = noisy_png(3, 2);
        let cut = encoded[..encoded.len() - 1].to_vec();
        assert_eq!(ImagePng::new(cut), Err(PngError::Truncated));
        assert_eq!(
            PngError::Truncated.to_string(),
            "the PNG stream is truncated before its IEND chunk"
        );
    }
}
