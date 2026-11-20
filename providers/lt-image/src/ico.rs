//! Select an icon entry before constructing its bounded inner decoder.

use super::*;
use std::io::Cursor;

pub(super) const MAX_ENTRY_BYTES: u32 = 32 << 20;

pub(super) fn decoder(
    source: &dyn ByteSource,
    mut limits: Limits,
) -> Result<Box<dyn ImageDecoder>, ProviderError> {
    let mut input = SourceReader::new(source, CHUNK);
    let mut header = [0; 6];
    input.read_exact(&mut header).map_err(io_error)?;
    let count = u16::from_le_bytes([header[4], header[5]]);
    let mut best = None;
    let extent = |n: u8| if n == 0 { 256 } else { u32::from(n) };
    for _ in 0..count {
        let mut entry = [0; 16];
        input.read_exact(&mut entry).map_err(io_error)?;
        let score = (
            u16::from_le_bytes([entry[6], entry[7]]),
            extent(entry[0]) * extent(entry[1]),
        );
        if best.as_ref().is_none_or(|(old, _)| score > *old) {
            best = Some((score, entry));
        }
    }
    let (_, mut entry) =
        best.ok_or_else(|| ProviderError::Corrupt("empty icon directory".into()))?;
    let size = u32::from_le_bytes(entry[8..12].try_into().unwrap());
    let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap());
    if size > MAX_ENTRY_BYTES {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    if source
        .len()
        .is_some_and(|len| u64::from(offset) + u64::from(size) > len)
    {
        return Err(ProviderError::Truncated);
    }
    input
        .seek(SeekFrom::Start(u64::from(offset)))
        .map_err(io_error)?;
    // The bitmap codec consumes a directory for the AND mask. Stage just the
    // selected entry with a one-entry header; the bounded PNG path skips it.
    header[4..].copy_from_slice(&1u16.to_le_bytes());
    entry[12..].copy_from_slice(&22u32.to_le_bytes());
    let mut icon = Vec::with_capacity(22 + size as usize);
    icon.extend(header);
    icon.extend(entry);
    input
        .take(u64::from(size))
        .read_to_end(&mut icon)
        .map_err(io_error)?;
    if icon.len() != 22 + size as usize {
        return Err(ProviderError::Truncated);
    }
    let dimensions = (extent(entry[0]), extent(entry[1]));
    let decoder: Box<dyn ImageDecoder> = if icon[22..].starts_with(b"\x89PNG\r\n\x1a\n") {
        limits.max_image_width = Some(dimensions.0);
        limits.max_image_height = Some(dimensions.1);
        limits.max_alloc = Some(
            limits
                .max_alloc
                .unwrap_or(u64::MAX)
                .min(MAX_METADATA_BYTES as u64),
        );
        let mut payload = Cursor::new(icon);
        payload.set_position(22);
        Box::new(image::codecs::png::PngDecoder::with_limits(payload, limits).map_err(image_error)?)
    } else {
        Box::new(image::codecs::ico::IcoDecoder::new(Cursor::new(icon)).map_err(image_error)?)
    };
    check_dimensions(decoder.dimensions(), dimensions)?;
    Ok(decoder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_png_obeys_the_readers_allocation_limit() {
        let mut icon = Cursor::new(Vec::new());
        image::RgbaImage::new(16, 16)
            .write_to(&mut icon, ImageFormat::Ico)
            .unwrap();
        let mut limits = Limits::default();
        limits.max_alloc = Some(1);
        assert!(matches!(
            decoder(&crate::tests::Bytes(icon.into_inner()), limits),
            Err(ProviderError::LimitExceeded(_))
        ));
    }

    #[test]
    fn bitmap_icons_keep_their_mask_and_directory_bounds() {
        // A 1x1, 32-bit BI_RGB DIB. ICO counts the bitmap and AND mask
        // together in the stored height. The mask marks the red pixel transparent.
        let mut dib = vec![0; 40];
        dib[..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&1i32.to_le_bytes());
        dib[8..12].copy_from_slice(&2i32.to_le_bytes());
        dib[12..16].copy_from_slice(&[1, 0, 32, 0]);
        dib.extend([0, 0, 255, 255, 128, 0, 0, 0]);
        let mut icon = vec![0, 0, 1, 0, 1, 0, 1, 1, 0, 0, 1, 0, 32, 0];
        icon.extend(u32::try_from(dib.len()).unwrap().to_le_bytes());
        icon.extend(22u32.to_le_bytes());
        icon.extend(dib);
        let dec = decoder(&crate::tests::Bytes(icon.clone()), Limits::default()).unwrap();
        assert_eq!(dec.dimensions(), (1, 1));
        assert_eq!(
            DynamicImage::from_decoder(dec)
                .unwrap()
                .into_rgba8()
                .as_raw(),
            &[255, 0, 0, 0]
        );
        icon.pop();
        assert!(matches!(
            decoder(&crate::tests::Bytes(icon), Limits::default()),
            Err(ProviderError::Truncated)
        ));
    }
}
