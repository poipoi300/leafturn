use std::ffi::{CStr, c_void};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use lt_format_api::{
    ByteSource, ColorInfo, DecodeModes, DecodeRequest, DecodeTarget, Description, FormatProvider,
    FrameShape, FrameSink, Limit, MediaClass, PlayCount, ProbeResult, ProviderError, ProviderInfo,
    Session,
};
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICDefaultFormatConverter, CLSID_WICWmpDecoder, GUID_WICPixelFormat32bppRGBA,
    IWICBitmapDecoder, IWICBitmapFrameDecode, IWICFormatConverter, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoIncrementMTAUsage, IClassFactory, IStream, STREAM_SEEK_SET};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::core::{BOOL, GUID, HRESULT, Interface, PCSTR, PCWSTR};

use crate::bounds::{frame_shape, probe, read_encoded};

pub(super) struct WicProvider(ProviderInfo);

impl WicProvider {
    pub(super) fn new() -> Self {
        Self(ProviderInfo {
            id: "org.leafturn.wic".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            media: vec![MediaClass::Still],
            extensions: vec!["jxr".into(), "wdp".into()],
        })
    }
}

impl FormatProvider for WicProvider {
    fn info(&self) -> &ProviderInfo {
        &self.0
    }

    fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(probe(head))
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let encoded = read_encoded(&*source)?;
        let (shape, pixel_bytes) = with_frame(&encoded, |frame| {
            let (mut width, mut height) = (0, 0);
            // SAFETY: frame is live in this apartment and both outputs are writable.
            unsafe { frame.GetSize(&raw mut width, &raw mut height) }.map_err(corrupt)?;
            frame_shape(width, height)
        })?;
        Ok(Box::new(WicSession {
            _source: source,
            encoded,
            shape,
            pixel_bytes,
        }))
    }
}

struct WicSession {
    _source: Box<dyn ByteSource>,
    encoded: Vec<u8>,
    shape: FrameShape,
    pixel_bytes: usize,
}

impl Session for WicSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(Description {
            width: self.shape.width,
            height: self.shape.height,
            format: self.shape.format,
            alpha: self.shape.alpha,
            frames: Vec::new(),
            plays: PlayCount::ONCE,
            page_count: 0,
            orientation: 0,
            icc_profile: None,
            color: ColorInfo {
                bit_depth: 0,
                ..ColorInfo::default()
            },
            modes: DecodeModes {
                full: true,
                scaled: false,
                region: false,
            },
            vector: false,
            peak_working_set: (self.encoded.capacity() + self.encoded.len() + self.pixel_bytes)
                as u64,
        })
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        if request.index != 0 || request.target != DecodeTarget::Full {
            return Err(ProviderError::Unsupported);
        }
        sink.reserve(self.shape)?;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(self.pixel_bytes)
            .map_err(|_| ProviderError::LimitExceeded(Limit::Memory))?;
        pixels.resize(self.pixel_bytes, 0);
        let stride = self.shape.width * 4;
        with_frame(&self.encoded, |frame| {
            let converter: IWICFormatConverter = CONVERTER.create()?;
            // SAFETY: both objects are live in this apartment. The stride and buffer
            // match the checked dimensions of this same immutable encoded image.
            unsafe {
                converter
                    .Initialize(
                        frame,
                        &GUID_WICPixelFormat32bppRGBA,
                        WICBitmapDitherTypeNone,
                        None,
                        0.0,
                        WICBitmapPaletteTypeCustom,
                    )
                    .map_err(corrupt)?;
                converter.CopyPixels(null(), stride, &mut pixels)
            }
            .map_err(corrupt)
        })?;
        sink.write_rows(0, &pixels)?;
        sink.commit()
    }
}

// The session is Send. COM interfaces stay within one operation, in the
// process's multithreaded apartment.
fn with_frame<T>(
    encoded: &[u8],
    use_frame: impl FnOnce(&IWICBitmapFrameDecode) -> Result<T, ProviderError>,
) -> Result<T, ProviderError> {
    let com = Com::get()?;
    let byte_count = u32::try_from(encoded.len()).expect("bounded encoded source");
    // SAFETY: the memory stream owns its storage. Write reads only the
    // given slice and the stream stays live throughout decoder and frame use.
    let stream = unsafe {
        let mut raw = null_mut();
        (com.create_stream)(HGLOBAL::default(), true.into(), &raw mut raw)
            .ok()
            .map_err(dependency)?;
        let stream = IStream::from_raw(raw);
        let mut written = 0;
        stream
            .Write(encoded.as_ptr().cast(), byte_count, Some(&raw mut written))
            .ok()
            .map_err(dependency)?;
        if written != byte_count {
            return Err(ProviderError::LimitExceeded(Limit::Memory));
        }
        stream.Seek(0, STREAM_SEEK_SET, None).map_err(dependency)?;
        stream
    };
    let decoder: IWICBitmapDecoder = DECODER.create()?;
    // SAFETY: the stream and decoder are still live. Metadata queries are
    // outside this bridge, so the decoder uses on-demand metadata caching.
    let frame = unsafe {
        decoder
            .Initialize(&stream, WICDecodeMetadataCacheOnDemand)
            .map_err(corrupt)?;
        if decoder.GetFrameCount().map_err(corrupt)? != 1 {
            return Err(ProviderError::Unsupported);
        }
        decoder.GetFrame(0)
    }
    .map_err(corrupt)?;
    use_frame(&frame)
}

type CreateStream = unsafe extern "system" fn(HGLOBAL, BOOL, *mut *mut c_void) -> HRESULT;

/// COM for the life of the process.
struct Com {
    /// combase.dll's `CreateStreamOnHGlobal`, bound when first used. The
    /// `windows` crate imports it from ole32.dll, which needs user32.dll. The
    /// host denies workers win32k, so that import ends the process before
    /// `main`.
    create_stream: CreateStream,
}

impl Com {
    /// Joins the process to COM's multithreaded apartment for good.
    ///
    /// Leaving it after an image made the next one crash: WMPhoto.dll then read
    /// through a pointer into memory that was no longer mapped.
    fn get() -> Result<&'static Self, ProviderError> {
        static COM: OnceLock<Result<Com, ProviderError>> = OnceLock::new();
        COM.get_or_init(|| {
            // SAFETY: the usage is never released.
            unsafe { CoIncrementMTAUsage() }.map_err(dependency)?;
            let entry = system_export("combase.dll", c"CreateStreamOnHGlobal")?;
            // SAFETY: GetProcAddress erases the function signature. This is the
            // one combaseapi.h declares for the export.
            let create_stream = unsafe { std::mem::transmute::<Export, CreateStream>(entry) };
            Ok(Self { create_stream })
        })
        .as_ref()
        .map_err(Clone::clone)
    }
}

type ClassFactory =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

// Binding each class to its system module bypasses codec and converter
// registration. The JPEG XR decoder and default converter live in separate DLLs.
static DECODER: SystemClass = SystemClass {
    module: "WMPhoto.dll",
    clsid: CLSID_WICWmpDecoder,
    factory: OnceLock::new(),
};

static CONVERTER: SystemClass = SystemClass {
    module: "WindowsCodecs.dll",
    clsid: CLSID_WICDefaultFormatConverter,
    factory: OnceLock::new(),
};

struct SystemClass {
    module: &'static str,
    clsid: GUID,
    factory: OnceLock<Result<ClassFactory, ProviderError>>,
}

impl SystemClass {
    fn create<T: Interface>(&self) -> Result<T, ProviderError> {
        let factory = self
            .factory
            .get_or_init(|| load_factory(self.module))
            .as_ref()
            .map_err(Clone::clone)?;
        let mut raw = null_mut();
        // SAFETY: the function is from the process-lifetime system module.
        // On success it transfers a reference of the requested IID into raw.
        unsafe { factory(&self.clsid, &IClassFactory::IID, &raw mut raw) }
            .ok()
            .map_err(dependency)?;
        if raw.is_null() {
            return Err(ProviderError::DependencyMissing(format!(
                "{} returned an empty WIC class factory",
                self.module
            )));
        }
        // SAFETY: raw is a live, owned IClassFactory in the current apartment.
        let class = unsafe { IClassFactory::from_raw(raw) };
        // SAFETY: T supplies the requested IID. The object has no outer aggregator.
        unsafe { class.CreateInstance(None) }.map_err(dependency)
    }
}

type Export = unsafe extern "system" fn() -> isize;

fn load_factory(filename: &str) -> Result<ClassFactory, ProviderError> {
    let entry = system_export(filename, c"DllGetClassObject")?;
    // SAFETY: GetProcAddress erases the function signature. The system
    // DllGetClassObject export has the signature of ClassFactory.
    Ok(unsafe { std::mem::transmute::<Export, ClassFactory>(entry) })
}

fn system_export(filename: &str, name: &CStr) -> Result<Export, ProviderError> {
    let mut directory = [0; 260];
    // SAFETY: directory is a writable UTF-16 buffer for the result.
    let len = unsafe { GetSystemDirectoryW(Some(&mut directory)) } as usize;
    if len == 0 || len >= directory.len() {
        return Err(ProviderError::DependencyMissing(
            "Windows system directory".into(),
        ));
    }
    let mut path = directory[..len].to_vec();
    path.push(u16::from(b'\\'));
    path.extend(filename.encode_utf16());
    path.push(0);
    // SAFETY: path is an absolute, NUL-terminated system path. The module
    // stays loaded for this helper's lifetime.
    let module =
        unsafe { LoadLibraryExW(PCWSTR(path.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
            .map_err(dependency)?;
    // SAFETY: the module stays loaded and the name is NUL-terminated.
    unsafe { GetProcAddress(module, PCSTR(name.as_ptr().cast())) }
        .ok_or_else(|| ProviderError::DependencyMissing(format!("{filename} export")))
}

fn dependency(error: windows::core::Error) -> ProviderError {
    ProviderError::DependencyMissing(format!("WIC: {}", error.code()))
}

fn corrupt(error: windows::core::Error) -> ProviderError {
    ProviderError::Corrupt(format!("JPEG XR: {}", error.code()))
}
