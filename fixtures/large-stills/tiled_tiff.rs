// SPDX-License-Identifier: MIT OR Apache-2.0

//! A generated classic little-endian tiled TIFF with 8-bit RGB samples.
//! Only the directory is resident. Tests can read the pixel payload by offset.

pub struct GeneratedTiff {
    head: Vec<u8>,
    tile: u32,
    cols: u32,
    tiles: u32,
    packbits: bool,
}

impl GeneratedTiff {
    pub fn new(width: u32, height: u32, tile: u32, orientation: u16) -> Self {
        Self::with_compression(width, height, tile, orientation, false)
    }

    pub fn with_compression(
        width: u32,
        height: u32,
        tile: u32,
        orientation: u16,
        packbits: bool,
    ) -> Self {
        let cols = width.div_ceil(tile);
        let tiles = cols * height.div_ceil(tile);
        let mut head = b"II\x2a\0\x08\0\0\0".to_vec();
        const ENTRIES: u16 = 12;
        let bits = 8 + 2 + u32::from(ENTRIES) * 12 + 4;
        let offsets = bits + 6;
        let counts = offsets + tiles * 4;
        let data = counts + tiles * 4;
        let tile_bytes = encoded_tile_bytes(tile, packbits);
        head.extend(ENTRIES.to_le_bytes());
        for (tag, kind, count, value) in [
            (256_u16, 4_u16, 1, width),
            (257, 4, 1, height),
            (258, 3, 3, bits),
            (259, 3, 1, if packbits { 32_773 } else { 1 }),
            (262, 3, 1, 2),
            (274, 3, 1, u32::from(orientation)),
            (277, 3, 1, 3),
            (284, 3, 1, 1),
            (322, 4, 1, tile),
            (323, 4, 1, tile),
            (324, 4, tiles, if tiles == 1 { data } else { offsets }),
            (325, 4, tiles, if tiles == 1 { tile_bytes } else { counts }),
        ] {
            head.extend(tag.to_le_bytes());
            head.extend(kind.to_le_bytes());
            head.extend(count.to_le_bytes());
            head.extend(value.to_le_bytes());
        }
        head.extend([0; 4]);
        head.extend([8, 0, 8, 0, 8, 0]);
        for i in 0..tiles {
            head.extend((data + i * tile_bytes).to_le_bytes());
        }
        for _ in 0..tiles {
            head.extend(tile_bytes.to_le_bytes());
        }
        Self {
            head,
            tile,
            cols,
            tiles,
            packbits,
        }
    }

    pub fn len(&self) -> u64 {
        self.head.len() as u64
            + u64::from(self.tiles * encoded_tile_bytes(self.tile, self.packbits))
    }

    pub fn read(&self, offset: u64, data: &mut [u8]) -> usize {
        let offset = offset.min(self.len());
        let count = usize::try_from((self.len() - offset).min(data.len() as u64)).unwrap();
        let offset = usize::try_from(offset).unwrap();
        let header = self.head.len().saturating_sub(offset).min(count);
        if header != 0 {
            data[..header].copy_from_slice(&self.head[offset..offset + header]);
        }
        let tile = self.tile as usize;
        let tile_bytes = encoded_tile_bytes(self.tile, self.packbits) as usize;
        for (i, byte) in data[header..count].iter_mut().enumerate() {
            let pos = offset + header + i - self.head.len();
            let chunk = pos / tile_bytes;
            let at = pos % tile_bytes;
            let uncompressed = if self.packbits {
                let run = (at / 129) * 128;
                let i = at % 129;
                if i == 0 {
                    *byte = u8::try_from((tile * tile * 3 - run).min(128) - 1).unwrap();
                    continue;
                }
                run + i - 1
            } else {
                at
            };
            let pixel = uncompressed / 3;
            let col = chunk % self.cols as usize;
            let row = chunk / self.cols as usize;
            let x = u32::try_from(col * tile + pixel % tile).unwrap();
            let y = u32::try_from(row * tile + pixel / tile).unwrap();
            *byte = pixel_at(x, y)[uncompressed % 3];
        }
        count
    }
}

fn encoded_tile_bytes(tile: u32, packbits: bool) -> u32 {
    let raw = tile * tile * 3;
    raw + if packbits { raw.div_ceil(128) } else { 0 }
}

pub fn pixel_at(x: u32, y: u32) -> [u8; 3] {
    [
        u8::try_from(x % 251).unwrap(),
        u8::try_from(y % 239).unwrap(),
        u8::try_from((x ^ y) % 227).unwrap(),
    ]
}
