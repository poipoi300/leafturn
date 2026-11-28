//! Builds small 7z archives byte by byte, for layouts 7-Zip does not write:
//! duplicate names, anti-items, symlinks, several blocks, and streams that
//! outrun the sizes the header declares. Packed data uses stored Deflate
//! blocks and uncompressed LZMA2 chunks, so no compressor is needed.

use std::ops::Range;

pub(super) enum Kind<'a> {
    /// A member with data. Empty data makes an empty file.
    File(&'a [u8]),
    /// A symbolic link with its target as data.
    Symlink(&'a str),
    /// A member whose stream is present and empty.
    Zero,
    Dir,
    Anti,
}

pub(super) struct Spec<'a> {
    pub name: &'a str,
    pub kind: Kind<'a>,
}

pub(super) fn file<'a>(name: &'a str, data: &'a [u8]) -> Spec<'a> {
    Spec {
        name,
        kind: Kind::File(data),
    }
}

#[derive(Clone, Copy)]
pub(super) enum Chain {
    Deflate,
    Lzma2Bcj,
    Lzma2Delta,
}

/// One compression block, holding the next `files` members that have data.
pub(super) struct Folder {
    pub chain: Chain,
    pub files: usize,
    /// Zero bytes the stream carries beyond the declared data.
    pub surplus: usize,
    /// An invalid block that follows the stream's data and surplus.
    pub garbage: bool,
    /// The LZMA2 dictionary property byte.
    pub dictionary: u8,
    /// Bytes the header claims for the packed stream beyond what it holds.
    pub claimed_extra: u64,
    /// Extra bytes of LZMA2 properties after the dictionary byte.
    pub padded_properties: usize,
    /// The size the header declares for the first coder, when it is not the
    /// block's.
    pub first_coder_size: Option<usize>,
    /// Extra unpacked bytes claimed in the header for the block and its first
    /// member, beyond the packed payload.
    pub claimed_first_member_extra: u64,
}

impl Folder {
    pub(super) fn new(chain: Chain, files: usize) -> Self {
        Self {
            chain,
            files,
            surplus: 0,
            garbage: false,
            dictionary: 12,
            claimed_extra: 0,
            padded_properties: 0,
            first_coder_size: None,
            claimed_first_member_extra: 0,
        }
    }
}

fn number(out: &mut Vec<u8>, value: usize) {
    super::envelope::number(out, value as u64);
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

fn data<'a>(spec: &'a Spec) -> Option<&'a [u8]> {
    match spec.kind {
        Kind::File(data) if !data.is_empty() => Some(data),
        Kind::Symlink(target) => Some(target.as_bytes()),
        Kind::Zero => Some(&[]),
        _ => None,
    }
}

fn packed(chain: Chain, unpacked: &[u8], garbage: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let pieces: Vec<_> = unpacked.chunks(0xffff).collect();
    match chain {
        Chain::Deflate => {
            for (position, piece) in pieces.iter().enumerate() {
                let last = position + 1 == pieces.len() && !garbage;
                out.push(u8::from(last));
                let length = u16::try_from(piece.len()).unwrap();
                out.extend(length.to_le_bytes());
                out.extend((!length).to_le_bytes());
                out.extend(*piece);
            }
            if garbage {
                // A reserved block type.
                out.push(0b110);
            }
        }
        Chain::Lzma2Bcj | Chain::Lzma2Delta => {
            for (position, piece) in pieces.iter().enumerate() {
                out.push(if position == 0 { 1 } else { 2 });
                out.extend((u16::try_from(piece.len()).unwrap() - 1).to_be_bytes());
                out.extend(*piece);
            }
            // An invalid control byte, or the end marker.
            out.push(if garbage { 3 } else { 0 });
        }
    }
    out
}

/// Returns the archive and where each folder's packed stream sits in it.
pub(super) fn archive(specs: &[Spec], folders: &[Folder]) -> (Vec<u8>, Vec<Range<u64>>) {
    let mut streams = specs.iter().filter_map(data);
    let mut body = Vec::new();
    let mut ranges = Vec::new();
    let mut pack_info = vec![6, 0];
    number(&mut pack_info, folders.len());
    pack_info.push(9);
    let mut unpack_info = vec![7, 11];
    number(&mut unpack_info, folders.len());
    unpack_info.push(0);
    let mut coder_sizes = vec![12];
    let mut counts = vec![8, 13];
    let mut sizes = vec![9];
    let mut crcs = vec![10, 1];
    for folder in folders {
        let members: Vec<_> = streams.by_ref().take(folder.files).collect();
        let declared: usize = members.iter().map(|data| data.len()).sum();
        let mut unpacked = members.concat();
        unpacked.resize(declared + folder.surplus, 0);
        let stream = packed(folder.chain, &unpacked, folder.garbage);
        let start = 32 + body.len() as u64;
        ranges.push(start..start + stream.len() as u64);
        super::envelope::number(&mut pack_info, stream.len() as u64 + folder.claimed_extra);
        body.extend(stream);

        // Coders in decode order, then the bind pair joining them.
        let lzma2 = |out: &mut Vec<u8>| {
            out.extend([2, 0x21, 0x21]);
            number(out, 1 + folder.padded_properties);
            out.push(folder.dictionary);
            out.extend(vec![0; folder.padded_properties]);
        };
        match folder.chain {
            Chain::Deflate => unpack_info.extend([1, 3, 4, 1, 8]),
            Chain::Lzma2Bcj => {
                lzma2(&mut unpack_info);
                unpack_info.extend([4, 3, 3, 1, 3, 1, 0]);
            }
            Chain::Lzma2Delta => {
                lzma2(&mut unpack_info);
                unpack_info.extend([0x21, 3, 1, 3, 1, 0]);
            }
        }
        // Every coder's output has the declared size; the surplus is not declared.
        let declared_total = (declared as u64) + folder.claimed_first_member_extra;
        for coder in 0..if matches!(folder.chain, Chain::Deflate) {
            1
        } else {
            2
        } {
            let size = folder
                .first_coder_size
                .filter(|_| coder == 0)
                .map_or(declared_total, |size| size as u64);
            super::envelope::number(&mut coder_sizes, size);
        }
        number(&mut counts, members.len());
        for (pos, member) in members[..members.len() - 1].iter().enumerate() {
            let extra = if pos == 0 {
                folder.claimed_first_member_extra
            } else {
                0
            };
            super::envelope::number(&mut sizes, member.len() as u64 + extra);
        }
        for member in &members {
            crcs.extend(crc32fast::hash(member).to_le_bytes());
        }
    }
    pack_info.push(0);
    coder_sizes.push(0);
    unpack_info.extend(coder_sizes);
    let mut header = vec![1, 4];
    header.extend(pack_info);
    header.extend(unpack_info);
    header.extend(counts);
    if sizes.len() > 1 {
        header.extend(sizes);
    }
    header.extend(crcs);
    header.extend([0, 0, 5]);
    number(&mut header, specs.len());

    let empty: Vec<&Spec> = specs.iter().filter(|spec| data(spec).is_none()).collect();
    if !empty.is_empty() {
        let stream_bits = bits(specs.iter().map(|spec| data(spec).is_none()));
        header.push(14);
        number(&mut header, stream_bits.len());
        header.extend(stream_bits);
        let file_bits = bits(empty.iter().map(|spec| !matches!(spec.kind, Kind::Dir)));
        header.push(15);
        number(&mut header, file_bits.len());
        header.extend(file_bits);
        let anti_bits = bits(empty.iter().map(|spec| matches!(spec.kind, Kind::Anti)));
        header.push(16);
        number(&mut header, anti_bits.len());
        header.extend(anti_bits);
    }
    let mut names = vec![0];
    for spec in specs {
        for unit in spec.name.encode_utf16().chain([0]) {
            names.extend(unit.to_le_bytes());
        }
    }
    header.push(17);
    number(&mut header, names.len());
    header.extend(names);
    if specs
        .iter()
        .any(|spec| matches!(spec.kind, Kind::Symlink(_)))
    {
        let mut attributes = vec![1, 0];
        for spec in specs {
            let mode: u32 = match spec.kind {
                Kind::Symlink(_) => 0o120_777,
                Kind::Dir => 0o040_755,
                _ => 0o100_644,
            };
            let windows = if matches!(spec.kind, Kind::Dir) {
                0x10
            } else {
                0x20
            };
            attributes.extend((mode << 16 | 0x8000 | windows).to_le_bytes());
        }
        header.push(21);
        number(&mut header, attributes.len());
        header.extend(attributes);
    }
    header.extend([0, 0]);

    let mut start = Vec::new();
    start.extend((body.len() as u64).to_le_bytes());
    start.extend((header.len() as u64).to_le_bytes());
    start.extend(crc32fast::hash(&header).to_le_bytes());
    let mut bytes = b"7z\xbc\xaf\x27\x1c\0\x04".to_vec();
    bytes.extend(crc32fast::hash(&start).to_le_bytes());
    bytes.extend(start);
    bytes.extend(body);
    bytes.extend(header);
    (bytes, ranges)
}
