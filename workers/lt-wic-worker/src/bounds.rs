use lt_format_api::{
    AccessClass, AlphaMode, ByteSource, FrameShape, Limit, MediaClass, PixelFormat, ProbeResult,
    ProviderError,
};

const SOURCE_BYTES: usize = 32 << 20;
const FRAME_BYTES: u64 = 64 << 20;
const READ_CHUNK: usize = 64 << 10;
const MAGIC: [u8; 4] = [b'I', b'I', 0xbc, 1];

pub(super) fn probe(head: &[u8]) -> ProbeResult {
    if head.starts_with(&MAGIC) {
        ProbeResult {
            score: 100,
            media: MediaClass::Still,
            access: AccessClass::Random,
        }
    } else {
        ProbeResult::NOT_MINE
    }
}

pub(super) fn read_encoded(source: &dyn ByteSource) -> Result<Vec<u8>, ProviderError> {
    let len = source.len();
    let read_limit = ProviderError::LimitExceeded(Limit::ReadBytes);
    if len.is_some_and(|len| len > SOURCE_BYTES as u64) {
        return Err(read_limit);
    }
    let mut head = [0; MAGIC.len()];
    let count = source.read_at(0, &mut head)?;
    if count != head.len() || head != MAGIC {
        return Err(ProviderError::Unsupported);
    }
    let mut encoded = head.to_vec();
    let mut chunk = [0; READ_CHUNK];
    loop {
        // One extra byte distinguishes EOF at the ceiling from excess input.
        let wanted = chunk.len().min(SOURCE_BYTES + 1 - encoded.len());
        let read = source.read_at(encoded.len() as u64, &mut chunk[..wanted])?;
        if encoded.len() + read > SOURCE_BYTES {
            return Err(read_limit);
        }
        encoded
            .try_reserve(read)
            .map_err(|_| ProviderError::LimitExceeded(Limit::Memory))?;
        encoded.extend_from_slice(&chunk[..read]);
        if read < wanted {
            if len.is_some_and(|len| len != encoded.len() as u64) {
                return Err(ProviderError::Truncated);
            }
            return Ok(encoded);
        }
    }
}

pub(super) fn frame_shape(width: u32, height: u32) -> Result<(FrameShape, usize), ProviderError> {
    if width == 0 || height == 0 {
        return Err(ProviderError::Corrupt("empty JPEG XR frame".into()));
    }
    let shape = FrameShape {
        width,
        height,
        format: PixelFormat::Rgba8,
        alpha: AlphaMode::Straight,
    };
    let bytes = shape
        .frame_bytes()
        .filter(|&bytes| bytes <= FRAME_BYTES)
        .ok_or(ProviderError::LimitExceeded(Limit::OutputBytes))?;
    Ok((shape, usize::try_from(bytes).expect("frame cap fits usize")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_format_api::ReadError;

    struct Source {
        header: [u8; 4],
        bytes: usize,
        len: Option<u64>,
    }

    impl ByteSource for Source {
        fn len(&self) -> Option<u64> {
            self.len
        }

        fn read_at(&self, offset: u64, dst: &mut [u8]) -> Result<usize, ReadError> {
            assert!(dst.len() <= READ_CHUNK);
            let offset = usize::try_from(offset).unwrap();
            let read = dst.len().min(self.bytes.saturating_sub(offset));
            for (i, byte) in dst[..read].iter_mut().enumerate() {
                *byte = self.header.get(offset + i).copied().unwrap_or(0);
            }
            Ok(read)
        }
    }

    #[test]
    fn only_jpeg_xr_magic_claims_a_still() {
        assert_eq!(probe(&MAGIC).media, MediaClass::Still);
        assert_eq!(probe(&MAGIC).score, 100);
        assert_eq!(probe(&MAGIC[..3]), ProbeResult::NOT_MINE);
        assert_eq!(probe(b"II*\0"), ProbeResult::NOT_MINE);
    }

    #[test]
    fn the_encoded_limit_also_applies_when_length_is_unknown() {
        let mut source = Source {
            header: MAGIC,
            bytes: SOURCE_BYTES,
            len: None,
        };
        assert_eq!(read_encoded(&source).unwrap().len(), SOURCE_BYTES);
        source.bytes += 1;
        let over = Err(ProviderError::LimitExceeded(Limit::ReadBytes));
        assert_eq!(read_encoded(&source), over);
        source.len = Some(source.bytes as u64);
        source.header = [0; 4];
        assert_eq!(read_encoded(&source), over);
    }

    #[test]
    fn encoded_reads_recheck_the_magic_and_the_advertised_length() {
        let mut source = Source {
            header: MAGIC,
            bytes: 6,
            len: Some(7),
        };
        assert_eq!(read_encoded(&source), Err(ProviderError::Truncated));
        source.len = Some(6);
        assert_eq!(read_encoded(&source).unwrap(), [b'I', b'I', 0xbc, 1, 0, 0]);
        source.header = *b"II*\0";
        assert_eq!(read_encoded(&source), Err(ProviderError::Unsupported));
    }

    #[test]
    fn frame_bounds_reject_empty_large_and_overflowing_shapes() {
        assert_eq!(frame_shape(4096, 4096).unwrap().1 as u64, FRAME_BYTES);
        assert!(matches!(frame_shape(0, 1), Err(ProviderError::Corrupt(_))));
        let over = Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        assert_eq!(frame_shape(4096, 4097), over);
        assert_eq!(frame_shape(u32::MAX, u32::MAX), over);
    }
}
