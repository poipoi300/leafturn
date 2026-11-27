//! The thread that owns the clipboard connection: it binds a data-control
//! device, sets sources, serves paste requests and watches for replacement.
//!
//! One `poll` covers the Wayland socket, the wake pipe the handle writes to,
//! and every paste pipe, so the thread sleeps until something is due and
//! never blocks on a single reader.

use std::{
    io::{self, PipeReader, Read},
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::{
        Mutex, PoisonError,
        mpsc::{Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

use rustix::event::{PollFd, PollFlags, Timespec};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{ObjectId, WaylandError},
    delegate_noop, event_created_child,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_seat::WlSeat},
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

use super::{
    ClipboardError, DataControl, Reply,
    ownership::{Offer, Ownership},
    transfer::{Progress, Transfer},
};
use crate::clipboard::ImagePng;

/// How long a dropped clipboard keeps finishing pastes already in flight.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

/// What the handle asks of the worker.
pub(super) enum Command {
    Copy(ImagePng, Reply),
}

/// The bound protocol objects of whichever data-control protocol was chosen.
enum Device {
    Ext(ExtDataControlManagerV1, ExtDataControlDeviceV1),
    Wlr(ZwlrDataControlManagerV1, ZwlrDataControlDeviceV1),
}

/// A source we created, to destroy once it no longer holds the selection.
enum Source {
    Ext(ExtDataControlSourceV1),
    Wlr(ZwlrDataControlSourceV1),
}

impl Source {
    fn destroy(&self) {
        match self {
            Self::Ext(source) => source.destroy(),
            Self::Wlr(source) => source.destroy(),
        }
    }
}

impl Device {
    fn bind(
        globals: &GlobalList,
        qh: &QueueHandle<State>,
        seat: &WlSeat,
        protocol: DataControl,
    ) -> Option<Self> {
        Some(match protocol {
            DataControl::Ext => {
                let manager: ExtDataControlManagerV1 = globals.bind(qh, 1..=1, ()).ok()?;
                let device = manager.get_data_device(seat, qh, ());
                Self::Ext(manager, device)
            }
            DataControl::Wlr => {
                let manager: ZwlrDataControlManagerV1 = globals.bind(qh, 1..=2, ()).ok()?;
                let device = manager.get_data_device(seat, qh, ());
                Self::Wlr(manager, device)
            }
        })
    }

    /// Creates a source announcing `offer` and makes it the selection.
    fn select(&self, offer: &Offer, qh: &QueueHandle<State>) -> (ObjectId, Source) {
        match self {
            Self::Ext(manager, device) => {
                let source = manager.create_data_source(qh, ());
                for mime in offer.mime_types() {
                    source.offer(mime.to_owned());
                }
                device.set_selection(Some(&source));
                (source.id(), Source::Ext(source))
            }
            Self::Wlr(manager, device) => {
                let source = manager.create_data_source(qh, ());
                for mime in offer.mime_types() {
                    source.offer(mime.to_owned());
                }
                device.set_selection(Some(&source));
                (source.id(), Source::Wlr(source))
            }
        }
    }

    fn destroy(&self) {
        match self {
            Self::Ext(manager, device) => {
                device.destroy();
                manager.destroy();
            }
            Self::Wlr(manager, device) => {
                device.destroy();
                manager.destroy();
            }
        }
    }
}

/// The MIME types a compositor offer announced, gathered as they arrive.
#[derive(Default)]
struct OfferedTypes(Mutex<Vec<String>>);

impl OfferedTypes {
    fn push(&self, mime: String) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(mime);
    }

    fn get(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Everything the event handlers touch.
struct State {
    ownership: Ownership<ObjectId, Source>,
    transfers: Vec<Transfer>,
    confirm_timeout: Duration,
    /// Set when the compositor withdrew the device.
    finished: bool,
}

impl State {
    fn on_selection(&mut self, mime_types: &[String]) {
        self.ownership.selection(mime_types);
    }

    fn on_send(&mut self, source: &ObjectId, mime: &str, pipe: OwnedFd) {
        // An unknown source or type gets the pipe closed with nothing in it.
        let Some(data) = self.ownership.payload(source, mime) else {
            return;
        };
        let now = Instant::now();
        let Ok(mut transfer) = Transfer::start(pipe, data, now) else {
            return;
        };
        if transfer.advance(now) == Progress::Waiting {
            self.transfers.push(transfer);
        }
    }

    fn advance_transfers(&mut self, now: Instant) {
        self.transfers
            .retain_mut(|transfer| transfer.advance(now) == Progress::Waiting);
    }
}

/// Binds the clipboard on a fresh connection; the caller learns at once
/// whether this compositor can take a copy at all.
pub(super) fn connect(
    stream: UnixStream,
    protocols: &[DataControl],
    confirm_timeout: Duration,
) -> Result<(Worker, DataControl), ClipboardError> {
    let connection = Connection::from_socket(stream)
        .map_err(|error| ClipboardError::Connect(error.to_string()))?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)
        .map_err(|error| ClipboardError::Connect(error.to_string()))?;
    let qh = queue.handle();
    let has = |protocol: DataControl| {
        let interface = match protocol {
            DataControl::Ext => ExtDataControlManagerV1::interface().name,
            DataControl::Wlr => ZwlrDataControlManagerV1::interface().name,
        };
        globals
            .contents()
            .with_list(|list| list.iter().any(|global| global.interface == interface))
    };
    let protocol = protocols
        .iter()
        .copied()
        .find(|protocol| has(*protocol))
        .ok_or(ClipboardError::Unsupported)?;
    let seat: WlSeat = globals
        .bind(&qh, 1..=1, ())
        .map_err(|_| ClipboardError::NoSeat)?;
    let device = Device::bind(&globals, &qh, &seat, protocol).ok_or(ClipboardError::Unsupported)?;
    let mut state = State {
        ownership: Ownership::new(),
        transfers: Vec::new(),
        confirm_timeout,
        finished: false,
    };
    // Settles the initial selection, so no echo predates the first copy.
    queue
        .roundtrip(&mut state)
        .map_err(|error| ClipboardError::Connect(error.to_string()))?;
    if state.finished {
        device.destroy();
        let _ = queue.flush();
        return Err(ClipboardError::Unsupported);
    }
    let worker = Worker {
        queue,
        state,
        device,
        qh,
    };
    Ok((worker, protocol))
}

/// The connection and its state, moved onto the worker thread.
pub(super) struct Worker {
    queue: EventQueue<State>,
    state: State,
    device: Device,
    qh: QueueHandle<State>,
}

impl Worker {
    /// Serves until the handle is dropped or the connection fails; then
    /// fails every copy still waiting.
    pub(super) fn run(mut self, commands: &Receiver<Command>, wake: &PipeReader) {
        let Err(reason) = self.serve(commands, wake) else {
            return;
        };
        self.state
            .ownership
            .withdraw(|| ClipboardError::Disconnected(reason.clone()));
        for Command::Copy(_, reply) in commands.try_iter() {
            reply.resolve(Err(ClipboardError::Disconnected(reason.clone())));
        }
    }

    fn serve(&mut self, commands: &Receiver<Command>, wake: &PipeReader) -> Result<(), String> {
        let mut closing = None;
        loop {
            // Dispatch any events already buffered by the previous `guard.read()`
            // before handling commands, expiration, or shutdown, so a ready
            // selection echo or paste request is not lost to a concurrent wakeup.
            self.queue
                .dispatch_pending(&mut self.state)
                .map_err(|error| error.to_string())?;
            if self.state.finished {
                return Err("the compositor withdrew the clipboard device".into());
            }
            let now = Instant::now();
            if closing.is_none() && !self.take_commands(commands, now) {
                // Destroying the source clears the selection: a copy never
                // outlives the program that can serve it.
                if let Some(source) = self
                    .state
                    .ownership
                    .withdraw(|| ClipboardError::Disconnected("the clipboard was dropped".into()))
                {
                    source.destroy();
                }
                self.device.destroy();
                closing = Some(now + SHUTDOWN_GRACE);
            }
            if let Some(source) = self.state.ownership.expire(now) {
                source.destroy();
            }
            self.state.advance_transfers(now);
            if closing.is_some_and(|limit| self.state.transfers.is_empty() || now >= limit) {
                return self.queue.flush().map_err(|error| error.to_string());
            }
            let flushed = match self.queue.flush() {
                Ok(()) => true,
                Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => false,
                Err(error) => return Err(error.to_string()),
            };
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let deadline = [closing, self.state.ownership.deadline()]
                .into_iter()
                .flatten()
                .chain(self.state.transfers.iter().map(Transfer::deadline))
                .min();
            let readable = {
                let mut socket = PollFlags::IN;
                if !flushed {
                    socket |= PollFlags::OUT;
                }
                let mut fds = vec![
                    PollFd::from_borrowed_fd(guard.connection_fd(), socket),
                    PollFd::new(wake, PollFlags::IN),
                ];
                fds.extend(
                    self.state
                        .transfers
                        .iter()
                        .map(|transfer| PollFd::new(transfer, PollFlags::OUT)),
                );
                let timeout = deadline.map(|deadline| {
                    Timespec::try_from(deadline.saturating_duration_since(Instant::now()))
                        .unwrap_or(Timespec {
                            tv_sec: i64::MAX,
                            tv_nsec: 0,
                        })
                });
                match rustix::event::poll(&mut fds, timeout.as_ref()) {
                    Ok(_) | Err(rustix::io::Errno::INTR) => {}
                    Err(error) => return Err(error.to_string()),
                }
                if !fds[1].revents().is_empty() {
                    drain(wake);
                }
                fds[0]
                    .revents()
                    .intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP)
            };
            if readable {
                match guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error.to_string()),
                }
            }
        }
    }

    /// Starts every queued copy; `false` once the handle is gone.
    fn take_commands(&mut self, commands: &Receiver<Command>, now: Instant) -> bool {
        loop {
            match commands.try_recv() {
                Ok(Command::Copy(image, reply)) => {
                    let offer = Offer::new(&image);
                    let (id, source) = self.device.select(&offer, &self.qh);
                    let deadline = now + self.state.confirm_timeout;
                    if let Some(previous) = self
                        .state
                        .ownership
                        .begin(id, source, offer, reply, deadline)
                    {
                        previous.destroy();
                    }
                }
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
    }
}

/// Empties the non-blocking wake pipe.
fn drain(mut wake: &PipeReader) {
    let mut buffer = [0; 64];
    while matches!(wake.read(&mut buffer), Ok(count) if count > 0) {}
}

/// Generates the event handlers of one data-control protocol; both protocols
/// carry the same events under different names.
macro_rules! data_control_events {
    ($device:ident, $device_mod:ident, $source:ident, $source_mod:ident, $offer:ident, $offer_mod:ident) => {
        impl Dispatch<$device, ()> for State {
            fn event(state: &mut Self, _: &$device, event: $device_mod::Event, (): &(), _: &Connection, _: &QueueHandle<Self>) {
                match event {
                    $device_mod::Event::Selection { id } => {
                        let types = id.as_ref().and_then(|offer| offer.data::<OfferedTypes>()).map(OfferedTypes::get);
                        state.on_selection(&types.unwrap_or_default());
                        if let Some(offer) = id {
                            offer.destroy();
                        }
                    }
                    $device_mod::Event::PrimarySelection { id: Some(offer) } => offer.destroy(),
                    $device_mod::Event::Finished => state.finished = true,
                    _ => {}
                }
            }

            event_created_child!(State, $device, [
                $device_mod::EVT_DATA_OFFER_OPCODE => ($offer, OfferedTypes::default()),
            ]);
        }

        impl Dispatch<$source, ()> for State {
            fn event(state: &mut Self, source: &$source, event: $source_mod::Event, (): &(), _: &Connection, _: &QueueHandle<Self>) {
                match event {
                    $source_mod::Event::Send { mime_type, fd } => state.on_send(&source.id(), &mime_type, fd),
                    $source_mod::Event::Cancelled => {
                        state.ownership.cancelled(&source.id());
                        source.destroy();
                    }
                    _ => {}
                }
            }
        }

        impl Dispatch<$offer, OfferedTypes> for State {
            fn event(_: &mut Self, _: &$offer, event: $offer_mod::Event, types: &OfferedTypes, _: &Connection, _: &QueueHandle<Self>) {
                if let $offer_mod::Event::Offer { mime_type } = event {
                    types.push(mime_type);
                }
            }
        }
    };
}

data_control_events!(
    ExtDataControlDeviceV1,
    ext_data_control_device_v1,
    ExtDataControlSourceV1,
    ext_data_control_source_v1,
    ExtDataControlOfferV1,
    ext_data_control_offer_v1
);
data_control_events!(
    ZwlrDataControlDeviceV1,
    zwlr_data_control_device_v1,
    ZwlrDataControlSourceV1,
    zwlr_data_control_source_v1,
    ZwlrDataControlOfferV1,
    zwlr_data_control_offer_v1
);

delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ExtDataControlManagerV1);
delegate_noop!(State: ZwlrDataControlManagerV1);

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
