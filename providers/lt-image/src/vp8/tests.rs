use super::*;

#[path = "../../tests/support/vp8.rs"]
pub(crate) mod writer;

use writer::{BoolWriter, declaring, keyframe, partition, plain_header};

/// The `VP8 ` payload of a flat 3 by 2 gray keyframe, generated with libwebp.
const LOSSY: &[u8] =
    b"\x30\x01\0\x9d\x01\x2a\x03\0\x02\0\0\xc0\x12\x25\xa4\0\x03\x70\0\xfe\xf1\xd3\x80\0";

fn len(payload: &[u8]) -> u32 {
    u32::try_from(payload.len()).unwrap()
}

#[test]
fn decisions_read_back_as_written() {
    let mut state = 163_u32;
    let mut decisions = Vec::new();
    let mut writer = BoolWriter::default();
    for _ in 0..4000 {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let set = state >> 16 & 3 == 0;
        decisions.push(set);
        writer.flag(set);
    }
    let written = writer.finish();
    let mut bits = Bool::new(&written);
    let read: Vec<bool> = decisions.iter().map(|_| bits.flag()).collect();
    assert_eq!(read, decisions);
    // Past its end the decoder reads zeros, which decide nothing set.
    let mut bits = Bool::new(&[]);
    assert_eq!(bits.literal(8), 0);
}

#[test]
fn a_libwebp_keyframe_has_one_partition() {
    let found = layout(LOSSY).unwrap();
    // The tag's top 19 bits: a 9-byte first partition after the size.
    assert_eq!(found.first, (10, 9));
    assert_eq!(found.count, Some(1));
    assert!(found.sizes().is_empty());
    assert_eq!(unbacked(LOSSY), 0);
}

#[test]
fn every_header_field_before_the_count_is_read() {
    // Segmentation updating its feature data, all eight values present
    // and signed, and its map, all three probabilities present; then loop
    // filter adjustments, all eight deltas present and signed.
    let mut fields = vec![(0, 1), (0, 1), (1, 1), (1, 1), (1, 1), (1, 1)];
    fields.extend([(1, 1), (127, 7), (1, 1)].repeat(4));
    fields.extend([(1, 1), (63, 6), (1, 1)].repeat(4));
    fields.extend([(1, 1), (255, 8)].repeat(3));
    fields.extend([(1, 1), (63, 6), (7, 3), (1, 1), (1, 1)]);
    fields.extend([(1, 1), (63, 6), (1, 1)].repeat(8));
    fields.push((3, 2));
    let first = partition(&fields);
    assert_eq!(count(&first, true), Some(8));
    // Absent values, and a non-keyframe without colour space or clamping.
    let mut sparse = vec![(1, 1), (0, 1), (1, 1), (0, 1)];
    sparse.extend([(0, 1)].repeat(8));
    sparse.extend([(0, 1), (0, 6), (0, 3), (1, 1), (0, 1), (2, 2)]);
    assert_eq!(count(&partition(&sparse), false), Some(4));
    // A keyframe in another colour space is refused before its partitions.
    let mut other = plain_header(3);
    other[0] = (1, 1);
    assert_eq!(count(&partition(&other), true), None);
}

#[test]
fn a_frame_is_laid_out_from_its_tag() {
    assert_eq!(layout(&[0x30, 0x01]), None);
    // A keyframe needs its start code and size.
    assert_eq!(layout(&LOSSY[..9]), None);
    let mut wrong = LOSSY.to_vec();
    wrong[3] = 0;
    assert_eq!(layout(&wrong), None);
    // A frame that is not a keyframe starts its partition after its tag.
    let first = partition(&[(0, 1), (0, 1), (0, 6), (0, 3), (0, 1), (1, 2)]);
    let declared = len(&first) << 5 | 1;
    let mut inter = declared.to_le_bytes()[..3].to_vec();
    inter.extend(&first);
    let found = layout(&inter).unwrap();
    assert_eq!(found.first, (3, len(&first)));
    assert_eq!(found.count, Some(2));
}

#[test]
fn partitions_declared_past_the_payload_are_counted_whole() {
    // All backed: the sizes, then each partition's data.
    assert_eq!(unbacked(&declaring(16, 16, &[4, 5, 6], 15)), 0);
    // The first size past what follows: image-webp allocates it, rounded to
    // whole words, and finds the payload too short.
    assert_eq!(unbacked(&declaring(16, 16, &[0xff_ffff], 10)), 16 << 20);
    assert_eq!(unbacked(&declaring(16, 16, &[0xff_ffff; 7], 0)), 16 << 20);
    assert_eq!(unbacked(&declaring(16, 16, &[3, 9, 1], 3)), 12);
    // Sizes cut short are never read.
    let cut = declaring(16, 16, &[0xff_ffff; 7], 0);
    assert_eq!(unbacked(&cut[..cut.len() - 1]), 0);
    // A first partition declared past the payload.
    let first = partition(&plain_header(0));
    assert_eq!(unbacked(&keyframe(16, 16, &first, 0x7_ffff, &[])), 0x8_0000);
    // A refused colour space allocates no partition after the first.
    let mut other = plain_header(3);
    other[0] = (1, 1);
    let first = partition(&other);
    let refused = keyframe(16, 16, &first, len(&first), &[0xff; 21]);
    assert_eq!(unbacked(&refused), 0);
}
