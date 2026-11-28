//! Builds small 7z archives byte by byte, for layouts 7-Zip does not write:
//! duplicate names, anti-items and a Deflate block holding every member.

pub(super) enum Spec<'a> {
    File(&'a str, &'a [u8]),
    Empty(&'a str),
    Dir(&'a str),
    Anti(&'a str),
}

fn number(value: usize) -> Vec<u8> {
    assert!(
        value < 0x4000,
        "the builder writes one- and two-byte numbers"
    );
    if value < 0x80 {
        vec![u8::try_from(value).unwrap()]
    } else {
        vec![
            0x80 | u8::try_from(value >> 8).unwrap(),
            (value & 0xff).try_into().unwrap(),
        ]
    }
}

fn bits(flags: impl Iterator<Item = bool>) -> Vec<u8> {
    let mut out = Vec::new();
    for (position, flag) in flags.enumerate() {
        if position % 8 == 0 {
            out.push(0);
        }
        if flag {
            *out.last_mut().unwrap() |= 0x80 >> (position % 8);
        }
    }
    out
}

fn has_stream(spec: &Spec) -> bool {
    matches!(spec, Spec::File(_, data) if !data.is_empty())
}

/// One solid block holding every member's data, coded as a single stored
/// Deflate block, which the native decoders reject and libarchive reads.
pub(super) fn deflate_archive(specs: &[Spec]) -> Vec<u8> {
    let streams: Vec<&[u8]> = specs
        .iter()
        .filter_map(|spec| match spec {
            Spec::File(_, data) if !data.is_empty() => Some(*data),
            _ => None,
        })
        .collect();
    let unpacked = streams.concat();
    let length = u16::try_from(unpacked.len()).unwrap();
    let mut packed = vec![1];
    packed.extend(length.to_le_bytes());
    packed.extend((!length).to_le_bytes());
    packed.extend(&unpacked);

    let mut header = vec![1, 4, 6, 0, 1, 9];
    header.extend(number(packed.len()));
    header.extend([0, 7, 11, 1, 0, 1, 3, 4, 1, 8, 12]);
    header.extend(number(unpacked.len()));
    header.extend([0, 8, 13]);
    header.extend(number(streams.len()));
    if streams.len() > 1 {
        header.push(9);
        for stream in &streams[..streams.len() - 1] {
            header.extend(number(stream.len()));
        }
    }
    header.extend([10, 1]);
    for stream in &streams {
        header.extend(crc32fast::hash(stream).to_le_bytes());
    }
    header.extend([0, 0, 5]);
    header.extend(number(specs.len()));

    let empty: Vec<&Spec> = specs.iter().filter(|spec| !has_stream(spec)).collect();
    let stream_bits = bits(specs.iter().map(|spec| !has_stream(spec)));
    header.push(14);
    header.extend(number(stream_bits.len()));
    header.extend(stream_bits);
    let file_bits = bits(empty.iter().map(|spec| !matches!(spec, Spec::Dir(_))));
    header.push(15);
    header.extend(number(file_bits.len()));
    header.extend(file_bits);
    let anti_bits = bits(empty.iter().map(|spec| matches!(spec, Spec::Anti(_))));
    header.push(16);
    header.extend(number(anti_bits.len()));
    header.extend(anti_bits);

    let mut names = vec![0];
    for spec in specs {
        let (Spec::File(name, _) | Spec::Empty(name) | Spec::Dir(name) | Spec::Anti(name)) = spec;
        for unit in name.encode_utf16().chain([0]) {
            names.extend(unit.to_le_bytes());
        }
    }
    header.push(17);
    header.extend(number(names.len()));
    header.extend(names);
    header.extend([0, 0]);

    let mut start = Vec::new();
    start.extend((packed.len() as u64).to_le_bytes());
    start.extend((header.len() as u64).to_le_bytes());
    start.extend(crc32fast::hash(&header).to_le_bytes());
    let mut bytes = b"7z\xbc\xaf\x27\x1c\0\x04".to_vec();
    bytes.extend(crc32fast::hash(&start).to_le_bytes());
    bytes.extend(start);
    bytes.extend(packed);
    bytes.extend(header);
    bytes
}
