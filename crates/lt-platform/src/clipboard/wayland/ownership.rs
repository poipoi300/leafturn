//! Who owns the clipboard, what it serves, and how a copy learns that it
//! took effect.
//!
//! A data-control source needs no input serial, so it cannot go stale. A
//! compositor can still decline a selection without an error, which is how a
//! stale serial failed in GPUI's path. So a copy counts only once the
//! compositor echoes it back: every source offers a private marker type, and
//! the copy succeeds when a `selection` event lists that marker. Anything
//! else ends in an error the caller sees.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use super::{ClipboardError, Reply};
use crate::clipboard::{ImagePng, PNG_MIME};

/// The prefix of the private MIME type that identifies one of our sources.
const MARKER_PREFIX: &str = "application/x-leafturn-copy.";

static NEXT_COPY: AtomicU64 = AtomicU64::new(1);

/// The types one copy offers and the bytes each one serves.
#[derive(Debug)]
pub(super) struct Offer {
    image: Arc<[u8]>,
    marker: String,
}

impl Offer {
    /// An offer of `image` whose marker carries a fresh random nonce and
    /// process-wide counter so separate handles, reconnects, and PID-namespace
    /// sandboxes never collide.
    pub(super) fn new(image: &ImagePng) -> Self {
        let copy = NEXT_COPY.fetch_add(1, Ordering::Relaxed);
        let mut nonce = [0u8; 16];
        let _ = getrandom::fill(&mut nonce);
        let hi = u64::from_le_bytes(nonce[..8].try_into().expect("8-byte slice"));
        let lo = u64::from_le_bytes(nonce[8..].try_into().expect("8-byte slice"));
        Self {
            image: image.shared(),
            marker: format!("{MARKER_PREFIX}{hi:016x}{lo:016x}.{copy}"),
        }
    }

    /// Every type the source announces, the image first.
    pub(super) fn mime_types(&self) -> [&str; 2] {
        [PNG_MIME, &self.marker]
    }

    /// The bytes to write for a paste that asked for `requested`, or `None`
    /// for a type this offer never announced.
    ///
    /// MIME types compare without case or parameters, as RFC 2045 has it.
    /// The marker serves no bytes: it only names the owner.
    pub(super) fn payload(&self, requested: &str) -> Option<Arc<[u8]>> {
        if requested == self.marker {
            return Some(Arc::from([]));
        }
        let essence = requested.split(';').next().unwrap_or_default().trim();
        essence
            .eq_ignore_ascii_case(PNG_MIME)
            .then(|| Arc::clone(&self.image))
    }

    fn is_echoed_by(&self, mime_types: &[String]) -> bool {
        mime_types.contains(&self.marker)
    }
}

struct Owned<K, S> {
    id: K,
    source: S,
    offer: Offer,
    /// The caller still waiting for the echo, and when it stops waiting.
    pending: Option<(Reply, Instant)>,
}

/// The source that currently holds, or is claiming, the selection.
///
/// `K` identifies a source in compositor events and `S` is the handle that
/// destroys it, so the logic runs without a compositor in tests.
pub(super) struct Ownership<K, S> {
    current: Option<Owned<K, S>>,
}

impl<K: PartialEq, S> Ownership<K, S> {
    pub(super) const fn new() -> Self {
        Self { current: None }
    }

    /// Starts claiming the selection with a source that is already set.
    ///
    /// Returns the previous source for the caller to destroy; a copy still
    /// waiting on it fails with [`ClipboardError::Superseded`].
    pub(super) fn begin(
        &mut self,
        id: K,
        source: S,
        offer: Offer,
        reply: Reply,
        deadline: Instant,
    ) -> Option<S> {
        let previous = self.withdraw(|| ClipboardError::Superseded);
        self.current = Some(Owned {
            id,
            source,
            offer,
            pending: Some((reply, deadline)),
        });
        previous
    }

    /// The compositor announced a new selection offering `mime_types`.
    ///
    /// A selection without our marker confirms nothing: it may be an event
    /// queued before our request, and a real loss arrives as `cancelled`.
    pub(super) fn selection(&mut self, mime_types: &[String]) {
        let Some(owned) = &mut self.current else {
            return;
        };
        if !owned.offer.is_echoed_by(mime_types) {
            return;
        }
        if let Some((reply, _)) = owned.pending.take() {
            reply.resolve(Ok(()));
        }
    }

    /// The compositor cancelled source `id`: another client took the
    /// selection. The caller destroys the source it was handed.
    pub(super) fn cancelled(&mut self, id: &K) {
        if self.current.as_ref().is_some_and(|owned| owned.id == *id) {
            self.withdraw(|| ClipboardError::Replaced);
        }
    }

    /// Fails a copy the compositor did not echo by its deadline, returning
    /// the source to destroy so the clipboard never holds a copy reported as
    /// failed.
    pub(super) fn expire(&mut self, now: Instant) -> Option<S> {
        let (_, deadline) = self.current.as_ref()?.pending.as_ref()?;
        if now < *deadline {
            return None;
        }
        self.withdraw(|| ClipboardError::NotConfirmed)
    }

    /// Gives up the selection, failing a waiting copy with `error`, and
    /// returns the source to destroy.
    pub(super) fn withdraw(&mut self, error: impl FnOnce() -> ClipboardError) -> Option<S> {
        let owned = self.current.take()?;
        if let Some((reply, _)) = owned.pending {
            reply.resolve(Err(error()));
        }
        Some(owned.source)
    }

    /// The bytes source `id` serves for `requested`, or `None` when the
    /// source is no longer ours or never offered that type.
    pub(super) fn payload(&self, id: &K, requested: &str) -> Option<Arc<[u8]>> {
        let owned = self.current.as_ref().filter(|owned| owned.id == *id)?;
        owned.offer.payload(requested)
    }

    /// When a waiting copy times out.
    pub(super) fn deadline(&self) -> Option<Instant> {
        Some(self.current.as_ref()?.pending.as_ref()?.1)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::clipboard::tests::noisy_png;
    use crate::clipboard::wayland::{PendingCopy, completion};

    fn image() -> ImagePng {
        ImagePng::new(noisy_png(2, 2)).unwrap()
    }

    fn outcome(pending: PendingCopy) -> Result<(), ClipboardError> {
        pollster::block_on(pending)
    }

    fn claimed(
        ownership: &mut Ownership<u32, &'static str>,
        id: u32,
        deadline: Instant,
    ) -> (PendingCopy, Vec<String>) {
        let offer = Offer::new(&image());
        let types = offer.mime_types().map(str::to_owned).to_vec();
        let (reply, pending) = completion();
        ownership.begin(id, "source", offer, reply, deadline);
        (pending, types)
    }

    #[test]
    fn the_offer_announces_png_then_a_marker_unique_to_the_copy() {
        let first = Offer::new(&image());
        let second = Offer::new(&image());
        let [png, marker] = first.mime_types();
        assert_eq!(png, "image/png");
        let suffix = marker
            .strip_prefix(MARKER_PREFIX)
            .expect("marker keeps prefix");
        let (nonce, seq) = suffix.split_once('.').expect("marker has nonce.seq");
        assert_eq!(nonce.len(), 32);
        assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(seq.parse::<u64>().is_ok());
        assert_ne!(first.mime_types(), second.mime_types());
    }

    #[test]
    fn png_requests_negotiate_without_case_or_parameters() {
        let image = image();
        let offer = Offer::new(&image);
        for requested in [
            "image/png",
            "IMAGE/PNG",
            "image/png; charset=binary",
            " image/png ",
        ] {
            assert_eq!(
                offer.payload(requested).as_deref(),
                Some(image.bytes()),
                "{requested}"
            );
        }
        assert_eq!(
            offer.payload(offer.mime_types()[1]).as_deref(),
            Some(&[][..])
        );
        for requested in [
            "text/plain",
            "image/jpeg",
            "image/pngx",
            "",
            "application/x-leafturn-copy.1.7",
        ] {
            assert_eq!(offer.payload(requested), None, "{requested}");
        }
    }

    #[test]
    fn the_echo_of_our_marker_confirms_the_copy() {
        let mut ownership = Ownership::new();
        let deadline = Instant::now() + Duration::from_secs(1);
        let (pending, types) = claimed(&mut ownership, 1, deadline);
        assert_eq!(ownership.deadline(), Some(deadline));
        ownership.selection(&types);
        assert!(outcome(pending).is_ok());
        assert_eq!(ownership.deadline(), None);
        // A confirmed copy no longer expires and keeps serving.
        assert_eq!(ownership.expire(deadline + Duration::from_secs(9)), None);
        assert!(ownership.payload(&1, PNG_MIME).is_some());
    }

    #[test]
    fn a_selection_kept_by_an_older_owner_is_not_a_confirmation() {
        // The stale-serial symptom: the compositor keeps the previous owner
        // and says nothing. The copy must fail rather than look done.
        let mut ownership = Ownership::new();
        let start = Instant::now();
        let deadline = start + Duration::from_secs(1);
        let (pending, _) = claimed(&mut ownership, 1, deadline);
        ownership.selection(&["text/plain".to_owned()]);
        ownership.selection(&[]);
        assert_eq!(ownership.expire(start), None);
        assert_eq!(ownership.expire(deadline), Some("source"));
        assert!(matches!(
            outcome(pending),
            Err(ClipboardError::NotConfirmed)
        ));
        assert_eq!(ownership.payload(&1, PNG_MIME), None);
        assert_eq!(ownership.expire(deadline), None);
    }

    #[test]
    fn a_newer_copy_supersedes_one_still_waiting() {
        let mut ownership = Ownership::new();
        let deadline = Instant::now() + Duration::from_secs(1);
        let (first, first_types) = claimed(&mut ownership, 1, deadline);
        let offer = Offer::new(&image());
        let (reply, second) = completion();
        assert_eq!(
            ownership.begin(2, "newer", offer, reply, deadline),
            Some("source")
        );
        assert!(matches!(outcome(first), Err(ClipboardError::Superseded)));
        // A late echo of the first copy confirms nothing.
        ownership.selection(&first_types);
        assert_eq!(ownership.deadline(), Some(deadline));
        assert_eq!(ownership.payload(&1, PNG_MIME), None);
        assert!(ownership.payload(&2, PNG_MIME).is_some());
        assert_eq!(
            ownership.withdraw(|| ClipboardError::Disconnected("closed".into())),
            Some("newer")
        );
        assert!(
            matches!(outcome(second), Err(ClipboardError::Disconnected(reason)) if reason == "closed")
        );
    }

    #[test]
    fn cancellation_before_the_echo_reports_the_replacement() {
        let mut ownership = Ownership::new();
        let (pending, _) = claimed(&mut ownership, 1, Instant::now() + Duration::from_secs(1));
        ownership.cancelled(&9);
        assert!(
            ownership.payload(&1, PNG_MIME).is_some(),
            "another source's cancel is ignored"
        );
        ownership.cancelled(&1);
        assert!(matches!(outcome(pending), Err(ClipboardError::Replaced)));
        assert_eq!(ownership.payload(&1, PNG_MIME), None);
        assert_eq!(ownership.withdraw(|| ClipboardError::Replaced), None);
    }

    #[test]
    fn cancellation_after_the_echo_stops_serving_quietly() {
        let mut ownership = Ownership::new();
        let (pending, types) = claimed(&mut ownership, 1, Instant::now() + Duration::from_secs(1));
        ownership.selection(&types);
        ownership.cancelled(&1);
        assert!(outcome(pending).is_ok());
        assert_eq!(ownership.payload(&1, PNG_MIME), None);
        ownership.selection(&types);
        assert_eq!(ownership.deadline(), None);
    }
}
