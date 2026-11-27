//! TAR and LHA providers using the same confined stream reader as RAR.

use lt_format_api::{
    AccessClass, ByteSource, FormatProvider, MediaClass, ProbeResult, ProviderError, ProviderInfo,
    Session, archive_head,
};

use super::{
    libarchive::{Format, Reader},
    stream::StreamSession,
};

pub(crate) fn run_lha() -> std::process::ExitCode {
    // glibc loads its CP932 converter from disk. Keep it loaded while the
    // confined reader handles LHA headers that explicitly declare code page 932.
    // SAFETY: both arguments are static NUL-terminated charset names.
    let converter = unsafe { libc::iconv_open(c"UTF-8".as_ptr(), c"CP932".as_ptr()) };
    let code = lt_codec_worker::run(Provider::lha());
    if converter != std::ptr::without_provenance_mut(usize::MAX) {
        // SAFETY: iconv_open returned this live descriptor and we own it.
        unsafe { libc::iconv_close(converter) };
    }
    code
}

#[derive(Clone, Copy)]
enum Kind {
    Tar,
    Lha,
}

pub(crate) struct Provider {
    kind: Kind,
    info: ProviderInfo,
}

impl Provider {
    pub fn tar() -> Self {
        Self::new(Kind::Tar, "org.leafturn.tar", ["tar", "cbt"])
    }

    fn lha() -> Self {
        Self::new(Kind::Lha, "org.leafturn.lha", ["lha", "lzh"])
    }

    fn new(kind: Kind, id: &str, extensions: [&str; 2]) -> Self {
        Self {
            kind,
            info: ProviderInfo {
                id: id.into(),
                version: env!("CARGO_PKG_VERSION").into(),
                media: vec![MediaClass::Archive],
                extensions: extensions.into_iter().map(str::to_owned).collect(),
            },
        }
    }
}

impl FormatProvider for Provider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        let matches = match self.kind {
            Kind::Tar => archive_head::tar(head),
            Kind::Lha => archive_head::lha(head),
        };
        Ok(if matches {
            ProbeResult {
                score: 100,
                media: MediaClass::Archive,
                access: AccessClass::Forward,
            }
        } else {
            ProbeResult::NOT_MINE
        })
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let format = match self.kind {
            Kind::Tar => Format::Tar,
            Kind::Lha => Format::Lha,
        };
        StreamSession::open(Reader::new(source, format), false)
    }
}
