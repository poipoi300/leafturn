//! Shared helpers: a memory source, backends under test and pixel probes.
#![allow(dead_code, reason = "each test binary uses a different subset")]

use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, Description, FormatProvider, Frame, FrameBuf,
    MAX_READ_BYTES, OutputContract, PageGeometry, PageView, ProviderError, ReadError, Region,
    Session,
};
use lt_pdf::{BackendChoice, PdfConfig, PdfProvider};

pub struct Bytes(pub Vec<u8>);

impl ByteSource for Bytes {
    fn len(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        if buf.len() > MAX_READ_BYTES as usize {
            return Err(ReadError::TooLarge);
        }
        let start = usize::try_from(offset).unwrap().min(self.0.len());
        let count = buf.len().min(self.0.len() - start);
        buf[..count].copy_from_slice(&self.0[start..start + count]);
        Ok(count)
    }
}

/// The library `LT_PDFIUM_LIBRARY` names, or the one `scripts/fetch-pdfium.sh`
/// leaves in `packaging/pdfium/`.
pub fn pdfium_library() -> Option<std::path::PathBuf> {
    let from_env = std::env::var_os("LT_PDFIUM_LIBRARY").map(std::path::PathBuf::from);
    let fetched = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packaging/pdfium/out/lib/libpdfium.so");
    from_env
        .or_else(|| fetched.is_file().then_some(fetched))
        .filter(|path| path.is_file())
}

/// Every backend this machine can run: hayro, and PDFium when it is installed.
pub fn providers(config: PdfConfig) -> Vec<PdfProvider> {
    let mut found = Vec::new();
    found.push(
        PdfProvider::new(PdfConfig {
            backend: BackendChoice::Hayro,
            ..config.clone()
        })
        .unwrap(),
    );
    #[cfg(feature = "pdfium")]
    if let Some(library) = pdfium_library() {
        found.push(
            PdfProvider::new(PdfConfig {
                backend: BackendChoice::Pdfium {
                    library: Some(library),
                },
                ..config
            })
            .expect("the PDFium library named by LT_PDFIUM_LIBRARY loads"),
        );
    }
    found
}

pub fn open(provider: &mut PdfProvider, bytes: &[u8]) -> Result<Box<dyn Session>, ProviderError> {
    provider.open(Box::new(Bytes(bytes.to_vec())))
}

pub struct Opened {
    pub session: Box<dyn Session>,
    pub description: Description,
}

impl Opened {
    pub fn new(provider: &mut PdfProvider, bytes: &[u8]) -> Self {
        let mut session = open(provider, bytes).unwrap();
        let description = session.describe().unwrap();
        Self {
            session,
            description,
        }
    }

    pub fn geometry(&mut self, index: u32) -> PageGeometry {
        self.session.page_geometry(index).unwrap()
    }

    pub fn page(&mut self, index: u32, target: DecodeTarget) -> Result<Frame, ProviderError> {
        let geometry = self.session.page_geometry(index)?;
        let contract =
            OutputContract::for_page(&self.description, &geometry, index, target, 1 << 30)?;
        let mut sink = FrameBuf::new(contract);
        self.session
            .decode(&DecodeRequest { index, target }, &mut sink)?;
        sink.finish()
    }

    pub fn view(&mut self, view: PageView) -> Result<Frame, ProviderError> {
        let geometry = self.session.page_geometry(view.index)?;
        let contract = OutputContract::for_view(&self.description, &geometry, &view, 1 << 30)?;
        let mut sink = FrameBuf::new(contract);
        self.session.decode_view(&view, &mut sink)?;
        sink.finish()
    }
}

pub fn region(x: u32, y: u32, width: u32, height: u32) -> Region {
    Region {
        x,
        y,
        width,
        height,
    }
}

pub fn pixel(frame: &Frame, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * frame.shape.width + x) * 4) as usize;
    frame.pixels[at..at + 4].try_into().unwrap()
}

/// The pixel at thousandths of the frame's size from its top-left corner.
pub fn at(frame: &Frame, thousandths_x: u32, thousandths_y: u32) -> [u8; 4] {
    let x = frame.shape.width * thousandths_x / 1000;
    let y = frame.shape.height * thousandths_y / 1000;
    pixel(
        frame,
        x.min(frame.shape.width - 1),
        y.min(frame.shape.height - 1),
    )
}

pub fn near(actual: [u8; 4], expected: [u8; 3], tolerance: u8) -> bool {
    actual[3] == 255 && (0..3).all(|c| actual[c].abs_diff(expected[c]) <= tolerance)
}

pub const RED: [u8; 3] = [255, 0, 0];

pub fn assert_page_colours(frame: &Frame, index: usize, label: &str) {
    let background = pdf_fixtures::page_colour(index);
    assert!(
        near(at(frame, 900, 500), background, 3),
        "{label}: background {:?} vs {background:?}",
        at(frame, 900, 500)
    );
    assert!(
        near(at(frame, 250, 800), RED, 3),
        "{label}: red box {:?}",
        at(frame, 250, 800)
    );
}
