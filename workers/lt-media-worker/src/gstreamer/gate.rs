//! Keeps pictures and sound from before a seek from reaching the host with
//! the new seek's generation.
//!
//! After a flushing seek, buffers that were already past the demuxer can
//! still arrive at an `appsink` until the flush reaches it. Labelling those
//! with the generation current when they *arrive* would be a lie: they belong
//! to the old position. So each sink has a [`Gate`] that is closed the moment
//! a seek is issued and opens again only on the `FLUSH_STOP` that carries
//! that seek's sequence number. Everything the sink receives in between is
//! refused, and everything after is labelled with the seek's generation.
//!
//! Events and buffers reach a sink on one streaming thread, in order, so the
//! gate's state at the time a sample is pulled is the state it had when the
//! buffer arrived.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gstreamer as gst;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Samples belong to this generation.
    Open(u32),
    /// A seek for `generation` is in flight; its `FLUSH_STOP` has `seqnum`.
    Awaiting {
        generation: u32,
        seqnum: gst::Seqnum,
    },
}

/// One sink's gate.
#[derive(Debug)]
pub struct Gate {
    state: Mutex<State>,
}

impl Gate {
    /// A gate that accepts samples for `generation`.
    #[must_use]
    pub fn open(generation: u32) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State::Open(generation)),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A seek for `generation` is about to be sent with `seqnum`: refuse
    /// everything until its `FLUSH_STOP` arrives. A later call replaces an
    /// earlier one that has not completed.
    pub fn issue(&self, generation: u32, seqnum: gst::Seqnum) {
        *self.lock() = State::Awaiting { generation, seqnum };
    }

    /// A `FLUSH_STOP` with `seqnum` reached the sink. Opens the gate when it
    /// is the awaited one; any other flush is some earlier seek's and changes
    /// nothing.
    pub fn on_flush_stop(&self, seqnum: gst::Seqnum) -> bool {
        let mut state = self.lock();
        match *state {
            State::Awaiting {
                generation,
                seqnum: awaited,
            } if awaited == seqnum => {
                *state = State::Open(generation);
                true
            }
            _ => false,
        }
    }

    /// The generation a sample arriving now belongs to, or `None` while a
    /// seek is in flight.
    pub fn admit(&self) -> Option<u32> {
        match *self.lock() {
            State::Open(generation) => Some(generation),
            State::Awaiting { .. } => None,
        }
    }
}

/// Every sink's gate in one pipeline.
#[derive(Clone, Debug, Default)]
pub struct Gates {
    all: Arc<Mutex<Vec<Arc<Gate>>>>,
}

impl Gates {
    fn lock(&self) -> MutexGuard<'_, Vec<Arc<Gate>>> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a sink's gate.
    pub fn add(&self, gate: &Arc<Gate>) {
        self.lock().push(Arc::clone(gate));
    }

    /// Closes every gate for a seek about to be sent.
    pub fn issue(&self, generation: u32, seqnum: gst::Seqnum) {
        for gate in self.lock().iter() {
            gate.issue(generation, seqnum);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init() {
        gst::init().unwrap();
    }

    #[test]
    fn an_open_gate_labels_samples_with_its_generation() {
        init();
        let gate = Gate::open(4);
        assert_eq!(gate.admit(), Some(4));
    }

    #[test]
    fn samples_between_a_seek_and_its_flush_are_refused_not_relabelled() {
        init();
        let gate = Gate::open(0);
        let seek = gst::Seqnum::next();
        gate.issue(1, seek);
        // Buffers still in flight from before the seek.
        assert_eq!(gate.admit(), None);
        assert_eq!(gate.admit(), None);
        assert!(gate.on_flush_stop(seek));
        assert_eq!(gate.admit(), Some(1));
    }

    #[test]
    fn the_flush_of_an_earlier_seek_does_not_open_the_gate_for_a_later_one() {
        init();
        let gate = Gate::open(0);
        let first = gst::Seqnum::next();
        let second = gst::Seqnum::next();
        gate.issue(1, first);
        gate.issue(2, second);
        // The first seek's flush completes after the second was issued.
        assert!(!gate.on_flush_stop(first));
        assert_eq!(gate.admit(), None);
        assert!(gate.on_flush_stop(second));
        assert_eq!(gate.admit(), Some(2));
    }

    #[test]
    fn a_flush_nobody_asked_for_changes_nothing() {
        init();
        let gate = Gate::open(3);
        assert!(!gate.on_flush_stop(gst::Seqnum::next()));
        assert_eq!(gate.admit(), Some(3));
    }

    #[test]
    fn a_flush_opens_the_gate_once() {
        init();
        let gate = Gate::open(0);
        let seek = gst::Seqnum::next();
        gate.issue(1, seek);
        assert!(gate.on_flush_stop(seek));
        assert!(!gate.on_flush_stop(seek));
        assert_eq!(gate.admit(), Some(1));
    }

    #[test]
    fn a_seek_closes_every_gate_of_the_pipeline() {
        init();
        let (video, audio) = (Gate::open(0), Gate::open(0));
        let gates = Gates::default();
        gates.add(&video);
        gates.add(&audio);
        let seek = gst::Seqnum::next();
        gates.issue(1, seek);
        assert_eq!((video.admit(), audio.admit()), (None, None));
        video.on_flush_stop(seek);
        // Audio's flush has not arrived yet: video moves on, audio waits.
        assert_eq!((video.admit(), audio.admit()), (Some(1), None));
    }
}
