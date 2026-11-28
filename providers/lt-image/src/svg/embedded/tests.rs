use super::*;

/// A PNG chunk of `kind` holding `payload`; its CRC is not checked here.
fn chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out.extend_from_slice(&[0; 4]);
    out
}

/// A PNG of `chunks` after its signature.
fn png_of(chunks: &[Vec<u8>]) -> Arc<Vec<u8>> {
    let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
    data.extend(chunks.concat());
    Arc::new(data)
}

#[test]
fn a_png_keeps_only_the_chunks_png_draws_from() {
    let header = chunk(b"IHDR", &[0; 13]);
    let palette = chunk(b"PLTE", &[0; 9]);
    let alpha = chunk(b"tRNS", &[0; 3]);
    let data = chunk(b"IDAT", &[1, 2, 3]);
    let end = chunk(b"IEND", &[]);
    let plain = png_of(&[header.clone(), data.clone(), end.clone()]);
    assert!(Arc::ptr_eq(&png(Arc::clone(&plain)).unwrap(), &plain));
    // Text, a profile, EXIF, an animation and unknown chunks go, wherever
    // they stand; what follows the end goes too.
    let full = png_of(&[
        header.clone(),
        chunk(b"iCCP", b"profile\0\0data"),
        chunk(b"tEXt", b"key\0value"),
        palette.clone(),
        alpha.clone(),
        chunk(b"acTL", &[0; 8]),
        chunk(b"fcTL", &[0; 26]),
        data.clone(),
        chunk(b"zTXt", b"key\0\0data"),
        chunk(b"eXIf", b"MM\0*"),
        chunk(b"abCd", &[7; 40]),
        data.clone(),
        chunk(b"fdAT", &[0; 8]),
        end.clone(),
        b"trailing".to_vec(),
    ]);
    let kept = png(full).unwrap();
    assert_eq!(
        *kept,
        *png_of(&[
            header.clone(),
            palette,
            alpha,
            data.clone(),
            data.clone(),
            end
        ])
    );
    // A chunk the data cuts short stays cut short, for png to refuse.
    let mut cut = (*png_of(&[header.clone(), data.clone()])).clone();
    cut.truncate(cut.len() - 2);
    let kept = png(Arc::new(cut.clone())).unwrap();
    assert_eq!(*kept, cut);
    let mut cut = (*png_of(&[header.clone(), data.clone(), chunk(b"tEXt", &[0; 64])])).clone();
    cut.truncate(cut.len() - 10);
    assert_eq!(
        *png(Arc::new(cut)).unwrap(),
        *png_of(&[header.clone(), data.clone()])
    );
}

#[test]
fn a_png_png_would_refuse_after_buffering_it_is_dropped() {
    let header = chunk(b"IHDR", &[0; 13]);
    let data = chunk(b"IDAT", &[1]);
    for long in [
        chunk(b"IHDR", &[0; 14]),
        chunk(b"PLTE", &[0; 769]),
        chunk(b"tRNS", &[0; 257]),
    ] {
        assert_eq!(png(png_of(&[header.clone(), long, data.clone()])), None);
    }
    // A critical chunk png does not know.
    assert_eq!(png(png_of(&[header, chunk(b"ABCD", &[]), data])), None);
    // A length past the end of memory.
    let mut huge = (*png_of(&[])).clone();
    huge.extend_from_slice(&[0xff, 0xff, 0xff, 0xff]);
    huge.extend_from_slice(b"tEXt");
    assert_eq!(*png(Arc::new(huge)).unwrap(), *png_of(&[]));
}

/// A JPEG segment of `marker` holding `payload`.
fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xff, marker];
    out.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
    out.extend_from_slice(payload);
    out
}

#[test]
fn a_jpeg_loses_what_zune_jpeg_copies_wherever_it_stands() {
    let start = vec![0xff, 0xd8];
    let jfif = segment(0xe0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0");
    let adobe = segment(0xee, b"Adobe\0\x64\0\0\0\0\x01");
    let tables = segment(0xdb, &[0; 65]);
    let frame = segment(0xc2, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
    let scan = segment(0xda, &[1, 1, 0, 0, 63, 0]);
    // Entropy-coded data holding a stuffed 0xff, a restart marker and fill
    // bytes before the next marker; a 0xe1 byte inside it is data.
    let entropy = vec![0x12, 0xff, 0x00, 0xe1, 0xff, 0xd0, 0x34, 0xff, 0xff];
    let end = vec![0xff, 0xd9];
    let plain = Arc::new([start.clone(), jfif.clone(), tables.clone(), end.clone()].concat());
    assert!(Arc::ptr_eq(&jpeg(Arc::clone(&plain)).unwrap(), &plain));
    let full = [
        start.clone(),
        jfif.clone(),
        segment(0xe1, b"Exif\0\0data"),
        segment(0xe2, b"ICC_PROFILE\0\x01\x01data"),
        adobe.clone(),
        tables.clone(),
        frame.clone(),
        scan.clone(),
        entropy.clone(),
        segment(0xed, b"Photoshop 3.0\0data"),
        segment(0xe1, b"http://ns.adobe.com/xap/1.0/\0data"),
        scan.clone(),
        entropy.clone(),
        end.clone(),
        b"after".to_vec(),
    ]
    .concat();
    let kept = jpeg(Arc::new(full)).unwrap();
    let expected = [
        start.clone(),
        jfif,
        adobe,
        tables,
        frame,
        scan.clone(),
        entropy.clone(),
        scan,
        entropy,
        end,
        b"after".to_vec(),
    ]
    .concat();
    assert_eq!(*kept, expected);
    // A segment the data cuts short goes; a marker cut short is copied.
    let cut = [start.clone(), segment(0xe2, &[0; 40])].concat();
    assert_eq!(*jpeg(Arc::new(cut[..20].to_vec())).unwrap(), start);
    let dangling = Arc::new([start.clone(), vec![0xff, 0xc4, 0x00]].concat());
    assert!(Arc::ptr_eq(
        &jpeg(Arc::clone(&dangling)).unwrap(),
        &dangling
    ));
    // A segment shorter than its own length field.
    assert_eq!(
        jpeg(Arc::new([start, vec![0xff, 0xe2, 0, 1]].concat())),
        None
    );
}

/// A GIF extension of `label` with the sub-blocks `blocks`.
fn extension(label: u8, blocks: &[&[u8]]) -> Vec<u8> {
    let mut out = vec![0x21, label];
    for block in blocks {
        out.push(u8::try_from(block.len()).unwrap());
        out.extend_from_slice(block);
    }
    out.push(0);
    out
}

#[test]
fn a_gif_loses_the_application_extensions_before_its_first_image() {
    // A 1 × 1 screen with a two-colour table.
    let mut head = b"GIF89a\x01\0\x01\0\x80\0\0".to_vec();
    head.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
    let control = extension(0xf9, &[&[1, 0, 0, 0]]);
    let comment = extension(0xfe, &[b"made by hand"]);
    let image = b",\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0;".to_vec();
    let xmp = extension(0xff, &[b"XMP DataXMP", &[b'x'; 255], &[b'y'; 10]]);
    let icc = extension(0xff, &[b"ICCRGBG1012", &[0; 200]]);
    let looping = extension(0xff, &[b"NETSCAPE2.0", &[1, 0, 0]]);
    let plain = Arc::new([head.clone(), control.clone(), image.clone()].concat());
    assert!(Arc::ptr_eq(&gif(Arc::clone(&plain)).unwrap(), &plain));
    let full = [
        head.clone(),
        looping,
        xmp.clone(),
        comment.clone(),
        icc,
        control.clone(),
        image.clone(),
        // After the first image, gif reads nothing resvg draws.
        xmp,
    ]
    .concat();
    let kept = gif(Arc::new(full)).unwrap();
    let after = extension(0xff, &[b"XMP DataXMP", &[b'x'; 255], &[b'y'; 10]]);
    assert_eq!(
        *kept,
        [head.clone(), comment, control, image, after].concat()
    );
    // Without a global colour table the blocks start at once.
    let mut bare = b"GIF89a\x01\0\x01\0\0\0\0".to_vec();
    bare.extend(extension(0xff, &[b"ICCRGBG1012", &[0; 4]]));
    bare.extend_from_slice(b",\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0;");
    assert_eq!(
        *gif(Arc::new(bare)).unwrap(),
        *b"GIF89a\x01\0\x01\0\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0;"
    );
    // One that ends before its first image, or inside an extension.
    assert_eq!(gif(Arc::new(head.clone())), None);
    let mut cut = [head, extension(0xff, &[b"XMP DataXMP", &[0; 30]])].concat();
    cut.truncate(cut.len() - 5);
    assert_eq!(gif(Arc::new(cut)), None);
    assert_eq!(gif(Arc::new(b"GIF89a".to_vec())), None);
}
