//! Forward-only sessions over a libarchive stream: header ordinals are
//! tokens, and the decode cursor is kept between calls.

use lt_format_api::{
    AccessClass, DecodeRequest, Description, Entry, EntryKind, FrameSink, Limit, ListPage,
    MemberCheckpoint, MemberProgress, ProviderError, Session,
};

use super::libarchive::{Header, Reader};

/// Headers a session reads before it refuses the archive.
pub(crate) const MAX_HEADERS: u64 = 100_000;
const MAX_LIST_NAME_BYTES: usize = 2 << 20;

pub(crate) struct StreamSession {
    reader: Reader,
    next: Option<u64>,
    /// Whether a damaged header or member ends the archive instead of failing it.
    recovering: bool,
    /// The first ordinal a recovering session could not read past.
    end: Option<u64>,
}

impl StreamSession {
    /// Opens `reader` at its first header. A recovering session lists the
    /// entries before the first damaged header or member and stops there;
    /// cancellation and source errors still fail it.
    pub(crate) fn open(
        reader: Reader,
        recovering: bool,
    ) -> Result<Box<dyn Session>, ProviderError> {
        let mut session = Self {
            reader,
            next: None,
            recovering,
            end: None,
        };
        session.position(0, &mut || Ok(()))?;
        Ok(Box::new(session))
    }

    fn position(
        &mut self,
        target: u64,
        poll: &mut dyn FnMut() -> Result<(), ProviderError>,
    ) -> Result<(), ProviderError> {
        if target > MAX_HEADERS {
            return Err(ProviderError::LimitExceeded(Limit::Entries));
        }
        if self.next.is_none_or(|next| next > target) {
            self.next = None;
            self.reader.restart()?;
            self.next = Some(0);
        }
        while self.next.is_some_and(|next| next < target) {
            poll()?;
            self.next_header()?.ok_or_else(unknown_member)?;
            // Keep the vendor's solid skip semantics, including its checksum
            // policy. One skip can run inside libarchive until the next poll.
            self.skip()?;
        }
        Ok(())
    }

    fn next_header(&mut self) -> Result<Option<(u64, Header)>, ProviderError> {
        let ordinal = self.next.take().expect("cursor positioned");
        if self.end.is_some_and(|end| ordinal >= end) {
            return Ok(None);
        }
        let header = match self.reader.next() {
            Ok(Some(header)) => header,
            Ok(None) => return Ok(None),
            Err(error) => return self.recover(ordinal, error).map(|()| None),
        };
        if ordinal == MAX_HEADERS {
            return Err(ProviderError::LimitExceeded(Limit::Entries));
        }
        self.next = Some(ordinal + 1);
        Ok(Some((ordinal, header)))
    }

    /// Ends a recovering session at `ordinal` for a damaged stream; any
    /// other error, and every error of a session that is not recovering, stands.
    fn recover(&mut self, ordinal: u64, error: ProviderError) -> Result<(), ProviderError> {
        if self.recovering && matches!(error, ProviderError::Corrupt(_)) {
            self.end = Some(ordinal);
            Ok(())
        } else {
            Err(error)
        }
    }

    fn skip(&mut self) -> Result<(), ProviderError> {
        self.reader.skip().inspect_err(|_| self.next = None)
    }
}

impl Session for StreamSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn decode(&mut self, _: &DecodeRequest, _: &mut dyn FrameSink) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn list(&mut self, cursor: u64, limit: u32) -> Result<ListPage, ProviderError> {
        if limit == 0 || self.end.is_some_and(|end| cursor >= end) {
            return Ok(ListPage::default());
        }
        self.position(cursor, &mut || Ok(()))?;
        let mut entries = Vec::new();
        let mut names = 0;
        while let Some((token, header)) = self.next_header()? {
            if let Err(error) = self.skip() {
                // A member whose data cannot be passed is not listed.
                self.recover(token, error)?;
                break;
            }
            if let Some(kind) = header.kind {
                names += header.name.len();
                entries.push(Entry {
                    token,
                    raw_name: header.name,
                    kind,
                    size: header.size,
                    // A name kept as stored carries no hint: the host
                    // decodes it the way it decodes any unhinted name.
                    encoding_hint: header.utf8.then(|| "utf-8".into()),
                    packed_size: None,
                    access: AccessClass::Forward,
                });
                if entries.len() == limit as usize || names >= MAX_LIST_NAME_BYTES {
                    return Ok(ListPage {
                        entries,
                        next: self.next,
                    });
                }
            }
        }
        Ok(ListPage {
            entries,
            next: None,
        })
    }

    fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
        self.member(token, max_bytes, &mut || Ok(()))
    }

    fn read_member_with(
        &mut self,
        token: u64,
        max_bytes: u32,
        checkpoint: &mut MemberCheckpoint<'_>,
    ) -> Result<Vec<u8>, ProviderError> {
        let mut rejected = false;
        let mut poll = || checkpoint(MemberProgress::default()).inspect_err(|_| rejected = true);
        poll()?;
        let result = self.member(token, max_bytes, &mut poll);
        if rejected {
            self.next = None;
        }
        result
    }
}

impl StreamSession {
    fn member(
        &mut self,
        token: u64,
        max_bytes: u32,
        poll: &mut dyn FnMut() -> Result<(), ProviderError>,
    ) -> Result<Vec<u8>, ProviderError> {
        if self.end.is_some_and(|end| token >= end) {
            return Err(unknown_member());
        }
        self.position(token, poll)?;
        poll()?;
        let (_, header) = self.next_header()?.ok_or_else(unknown_member)?;
        if header.kind != Some(EntryKind::File) {
            self.next = None;
            return Err(unknown_member());
        }
        if header.encrypted {
            self.next = None;
            return Err(ProviderError::PasswordRequired);
        }
        if header.size.is_some_and(|size| size > u64::from(max_bytes)) {
            self.next = None;
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        self.reader
            .member(max_bytes, poll)
            .inspect_err(|_| self.next = None)
    }
}

fn unknown_member() -> ProviderError {
    ProviderError::OutputRejected("unknown archive member".into())
}
