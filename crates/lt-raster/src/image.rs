//! Owned BGRA8 pixel buffers.

/// A tightly packed BGRA8 image, rows top to bottom.
///
/// GPUI's `RenderImage` frames use this byte order, so sprites move to the
/// UI without swizzling.
#[derive(Clone, PartialEq, Eq)]
pub struct Bgra8Image {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl std::fmt::Debug for Bgra8Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bgra8Image")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

impl Bgra8Image {
    /// Creates an image filled with one BGRA value.
    #[must_use]
    pub fn filled(width: u32, height: u32, bgra: [u8; 4]) -> Self {
        let data = bgra
            .iter()
            .copied()
            .cycle()
            .take(byte_len(width, height))
            .collect();
        Self {
            width,
            height,
            data,
        }
    }

    /// Creates an image from packed BGRA bytes.
    ///
    /// # Panics
    ///
    /// Panics when the byte count does not match the dimensions.
    #[must_use]
    pub fn from_raw(width: u32, height: u32, data: Vec<u8>) -> Self {
        assert_eq!(
            data.len(),
            byte_len(width, height),
            "BGRA byte count mismatch"
        );
        Self {
            width,
            height,
            data,
        }
    }

    /// Creates an image by evaluating `pixel(x, y)` for every pixel.
    #[must_use]
    pub fn from_fn(width: u32, height: u32, mut pixel: impl FnMut(u32, u32) -> [u8; 4]) -> Self {
        let mut data = Vec::with_capacity(byte_len(width, height));
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&pixel(x, y));
            }
        }
        Self {
            width,
            height,
            data,
        }
    }

    /// Width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// The packed bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    /// The packed bytes, mutably.
    #[must_use]
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Releases the packed bytes.
    #[must_use]
    pub fn into_raw(self) -> Vec<u8> {
        self.data
    }

    /// The pixel at `(x, y)`.
    ///
    /// # Panics
    ///
    /// Panics when the coordinate is outside the image.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        assert!(
            x < self.width && y < self.height,
            "pixel ({x}, {y}) outside image"
        );
        let at = pixel_offset(self.width, x, y);
        [
            self.data[at],
            self.data[at + 1],
            self.data[at + 2],
            self.data[at + 3],
        ]
    }

    /// Overwrites the pixel at `(x, y)`.
    ///
    /// # Panics
    ///
    /// Panics when the coordinate is outside the image.
    pub fn set_pixel(&mut self, x: u32, y: u32, bgra: [u8; 4]) {
        assert!(
            x < self.width && y < self.height,
            "pixel ({x}, {y}) outside image"
        );
        let at = pixel_offset(self.width, x, y);
        self.data[at..at + 4].copy_from_slice(&bgra);
    }
}

/// Bytes in a packed BGRA8 image.
#[must_use]
pub fn byte_len(width: u32, height: u32) -> usize {
    usize::try_from(u64::from(width) * u64::from(height) * 4).expect("image fits in memory")
}

pub(crate) fn pixel_offset(width: u32, x: u32, y: u32) -> usize {
    byte_len(width, y) + byte_len(x, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn construction_paths_agree_on_layout() {
        let made = Bgra8Image::from_fn(3, 2, |x, y| {
            [u8::try_from(x).unwrap(), u8::try_from(y).unwrap(), 7, 255]
        });
        let raw = Bgra8Image::from_raw(3, 2, made.as_bytes().to_vec());
        assert_eq!(made, raw);
        assert_eq!(made.pixel(2, 1), [2, 1, 7, 255]);
        let mut filled = Bgra8Image::filled(3, 2, [9, 8, 7, 6]);
        filled.set_pixel(1, 1, [1, 2, 3, 4]);
        assert_eq!(filled.pixel(1, 1), [1, 2, 3, 4]);
        assert_eq!(filled.pixel(0, 1), [9, 8, 7, 6]);
        filled.as_bytes_mut()[0] = 0;
        assert_eq!(filled.clone().into_raw()[0], 0);
        assert_eq!((filled.width(), filled.height()), (3, 2));
        assert!(format!("{filled:?}").contains("width: 3"));
    }

    #[test]
    #[should_panic(expected = "BGRA byte count mismatch")]
    fn mismatched_buffers_fail_loudly() {
        let _ = Bgra8Image::from_raw(2, 2, vec![0; 15]);
    }

    #[test]
    #[should_panic(expected = "outside image")]
    fn out_of_range_reads_fail_loudly() {
        let _ = Bgra8Image::filled(1, 1, [0; 4]).pixel(1, 0);
    }
}
