//! Guest-side SDK: exports any [`FormatProvider`] as an `lt:format`
//! component.
//!
//! ```ignore
//! lt_format_guest::export_provider!(my_crate::MyProvider);
//! ```
//!
//! The provider type must implement `Default`. Imports become
//! [`ByteSource`] and [`FrameSink`] trait objects, so provider code is the
//! same whether it is compiled in or runs as a component.

mod convert;

use std::cell::RefCell;
use std::sync::Mutex;

use lt_format_api::{
    ByteSource, FormatProvider, FrameShape, FrameSink, MAX_READ_BYTES, ProviderError, ReadError,
    Session,
};

#[doc(hidden)]
pub mod bindings {
    wit_bindgen::generate!({
        path: "../../wit/lt-format@1",
        world: "format-provider",
        pub_export_macro: true,
        export_macro_name: "export_bindings",
        default_bindings_module: "lt_format_guest::bindings",
    });
}

use bindings::exports::lt::format::provider as exports;
use bindings::lt::format::{log as wit_log, output, source, types as wit};

/// Writes one line through the host's rate-limited `log` import.
pub fn log(level: lt_format_api::Level, message: &str) {
    wit_log::log(convert::level_into(level), message);
}

static PROVIDER: Mutex<Option<Box<dyn FormatProvider>>> = Mutex::new(None);

/// Exports `P` through the generated bindings; see [`export_provider!`].
#[doc(hidden)]
pub struct Bridge<P>(std::marker::PhantomData<P>);

fn with_provider<P: FormatProvider + Default + 'static, R>(
    call: impl FnOnce(&mut dyn FormatProvider) -> R,
) -> R {
    let mut provider = PROVIDER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    call(
        provider
            .get_or_insert_with(|| Box::new(P::default()))
            .as_mut(),
    )
}

impl<P: FormatProvider + Default + 'static> exports::Guest for Bridge<P> {
    type Session = GuestSession;
    type MemberByteSource = GuestMember;

    fn info() -> wit::ProviderInfo {
        with_provider::<P, _>(|provider| convert::info_into(provider.info().clone()))
    }

    fn probe(head: Vec<u8>, name_hint: Option<String>) -> wit::ProbeResult {
        // WIT probes cannot fail, so a provider error becomes "not mine" and
        // a log line the host can show in "Open with".
        match with_provider::<P, _>(|provider| provider.probe(&head, name_hint.as_deref())) {
            Ok(verdict) => convert::probe_into(verdict),
            Err(error) => {
                log(
                    lt_format_api::Level::Warn,
                    &format!("probe failed: {error}"),
                );
                convert::probe_into(lt_format_api::ProbeResult::NOT_MINE)
            }
        }
    }

    fn open(source: source::ByteSource) -> Result<exports::Session, wit::ProviderError> {
        let session =
            with_provider::<P, _>(|provider| provider.open(Box::new(ImportedSource(source))))
                .map_err(convert::error_into)?;
        Ok(exports::Session::new(GuestSession(RefCell::new(session))))
    }
}

/// A session owned by the component's resource table.
#[doc(hidden)]
pub struct GuestSession(RefCell<Box<dyn Session>>);

impl exports::GuestSession for GuestSession {
    fn describe(&self) -> Result<wit::Description, wit::ProviderError> {
        self.0
            .borrow_mut()
            .describe()
            .map(convert::description_into)
            .map_err(convert::error_into)
    }

    fn decode(
        &self,
        request: wit::DecodeRequest,
        sink: &output::FrameSink,
    ) -> Result<(), wit::ProviderError> {
        self.0
            .borrow_mut()
            .decode(&convert::request_from(request), &mut ImportedSink(sink))
            .map_err(convert::error_into)
    }

    fn list(&self, cursor: u64, limit: u32) -> Result<wit::ListPage, wit::ProviderError> {
        self.0
            .borrow_mut()
            .list(cursor, limit)
            .map(convert::page_into)
            .map_err(convert::error_into)
    }

    fn open_member(
        &self,
        token: u64,
        max_bytes: u32,
    ) -> Result<exports::MemberByteSource, wit::ProviderError> {
        let bytes = self.0.borrow_mut().read_member(token, max_bytes);
        Ok(exports::MemberByteSource::new(member(bytes, max_bytes)?))
    }
}

/// Holds a provider's member read to the cap it was given.
fn member(
    bytes: Result<Vec<u8>, ProviderError>,
    max_bytes: u32,
) -> Result<GuestMember, wit::ProviderError> {
    let bytes = bytes.map_err(convert::error_into)?;
    if bytes.len() > max_bytes as usize {
        return Err(wit::ProviderError::LimitExceeded(wit::Limit::OutputBytes));
    }
    Ok(GuestMember(bytes))
}

/// The member returned by the Rust provider, held by the guest resource.
#[doc(hidden)]
pub struct GuestMember(Vec<u8>);

impl exports::GuestMemberByteSource for GuestMember {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, offset: u64, len: u32) -> Result<Vec<u8>, wit::ReadError> {
        if len > MAX_READ_BYTES {
            return Err(wit::ReadError::TooLarge);
        }
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.0.len());
        let available = &self.0[start..];
        Ok(available[..available.len().min(len as usize)].to_vec())
    }
}

struct ImportedSource(source::ByteSource);

impl ByteSource for ImportedSource {
    fn len(&self) -> Option<u64> {
        self.0.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        let len = u32::try_from(buf.len()).map_err(|_| ReadError::TooLarge)?;
        let bytes = self
            .0
            .read_at(offset, len)
            .map_err(convert::read_error_from)?;
        let target = buf
            .get_mut(..bytes.len())
            .ok_or_else(|| ReadError::Io("host returned more than asked".into()))?;
        target.copy_from_slice(&bytes);
        Ok(bytes.len())
    }
}

struct ImportedSink<'a>(&'a output::FrameSink);

impl FrameSink for ImportedSink<'_> {
    fn reserve(&mut self, shape: FrameShape) -> Result<(), ProviderError> {
        self.0
            .reserve(convert::shape_into(shape))
            .map_err(convert::error_from)
    }

    fn write_rows(&mut self, first_row: u32, pixels: &[u8]) -> Result<(), ProviderError> {
        self.0
            .write_rows(first_row, pixels)
            .map_err(convert::error_from)
    }

    fn commit(&mut self) -> Result<(), ProviderError> {
        self.0.commit().map_err(convert::error_from)
    }
}

/// Exports a `Default` [`FormatProvider`] as this component's provider.
#[macro_export]
macro_rules! export_provider {
    ($provider:ty) => {
        type LtFormatExported = $crate::Bridge<$provider>;
        $crate::bindings::export_bindings!(LtFormatExported with_types_in $crate::bindings);
    };
}

#[cfg(test)]
mod tests {
    use exports::Guest;
    use lt_fault::{FaultProvider, Mode};

    use super::*;

    type Exported = Bridge<FaultProvider>;

    #[test]
    fn a_member_is_held_to_the_cap_and_read_errors_cross_the_boundary() {
        assert_eq!(member(Ok(b"member".to_vec()), 6).unwrap().0, b"member");
        assert!(matches!(
            member(Ok(b"member".to_vec()), 5),
            Err(wit::ProviderError::LimitExceeded(wit::Limit::OutputBytes))
        ));
        assert!(matches!(
            member(Err(ProviderError::Corrupt("no member 1".into())), 6),
            Err(wit::ProviderError::Corrupt(message)) if message == "no member 1"
        ));
    }

    #[test]
    fn member_reads_are_clamped_to_the_member_and_the_read_cap() {
        use exports::GuestMemberByteSource as _;

        let member = GuestMember(b"leafturn".to_vec());
        assert_eq!(member.len(), 8);
        assert_eq!(member.read_at(0, 4).unwrap(), b"leaf");
        assert_eq!(member.read_at(4, 100).unwrap(), b"turn");
        assert_eq!(member.read_at(8, 1).unwrap(), b"");
        assert_eq!(member.read_at(u64::MAX, 1).unwrap(), b"");
        assert_eq!(
            member.read_at(0, MAX_READ_BYTES).unwrap(),
            b"leafturn".to_vec()
        );
        assert!(matches!(
            member.read_at(0, MAX_READ_BYTES + 1),
            Err(wit::ReadError::TooLarge)
        ));
    }

    #[test]
    fn info_and_probe_answer_from_one_lazily_built_provider() {
        assert_eq!(Exported::info().id, "org.leafturn.test.fault");
        let tile = Exported::probe(Mode::Tile.source(), Some("x".into()));
        assert_eq!(tile.score, 100);
        assert!(matches!(tile.media, wit::MediaClass::Still));
        assert_eq!(Exported::probe(b"nope".to_vec(), None).score, 0);
    }
}
