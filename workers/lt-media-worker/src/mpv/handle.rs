//! Safe owners of libmpv's two objects: the player handle and the software
//! render context.

use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use libmpv2_sys as sys;

use super::value::{Value, owned};

/// A libmpv error code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MpvError(pub c_int);

impl std::fmt::Display for MpvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // SAFETY: `mpv_error_string` returns a static string for any code.
        let text = unsafe { owned(sys::mpv_error_string(self.0)) };
        write!(f, "libmpv error {}: {text}", self.0)
    }
}

impl std::error::Error for MpvError {}

fn check(status: c_int) -> Result<(), MpvError> {
    if status < 0 {
        Err(MpvError(status))
    } else {
        Ok(())
    }
}

fn c_string(text: &str) -> Result<CString, MpvError> {
    CString::new(text).map_err(|_| MpvError(sys::mpv_error_MPV_ERROR_INVALID_PARAMETER))
}

/// Why a file stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// Played to the end.
    Eof,
    /// Stopped or replaced by the client.
    Stop,
    /// The player is quitting.
    Quit,
    /// Loading or playing failed with this error.
    Error(MpvError),
    /// Anything else.
    Other,
}

/// One event, with its payload copied out.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A timeout or a wakeup.
    None,
    /// The player is shutting down.
    Shutdown,
    /// A log line at the level requested with [`Handle::request_log`].
    Log(String),
    /// The file's headers are read and its tracks known.
    FileLoaded,
    /// A file stopped.
    EndFile(EndReason),
    /// A seek started.
    Seek,
    /// Playback restarted after a seek, or began.
    PlaybackRestart,
    /// An observed property changed.
    Property {
        /// The id given to [`Handle::observe`].
        id: u64,
        /// The new value, [`Value::None`] when unavailable.
        value: Value,
    },
    /// An event this backend does not use.
    Other,
}

/// An initialised or initialising libmpv player.
///
/// libmpv's client API is thread-safe, so a handle is shared by reference
/// between the control, event and render threads.
pub struct Handle {
    raw: NonNull<sys::mpv_handle>,
}

// SAFETY: the client API may be called from any thread, concurrently.
unsafe impl Send for Handle {}
// SAFETY: as above.
unsafe impl Sync for Handle {}

impl Handle {
    /// Creates a player that is not yet initialised.
    ///
    /// # Errors
    ///
    /// libmpv could not allocate a player.
    pub fn create() -> Result<Self, MpvError> {
        // SAFETY: no preconditions beyond a "C" `LC_NUMERIC`, which a Rust
        // process has because it never calls `setlocale`.
        let raw = unsafe { sys::mpv_create() };
        NonNull::new(raw)
            .map(|raw| Self { raw })
            .ok_or(MpvError(sys::mpv_error_MPV_ERROR_NOMEM))
    }

    /// The raw pointer, for registering callbacks.
    #[must_use]
    pub const fn as_ptr(&self) -> *mut sys::mpv_handle {
        self.raw.as_ptr()
    }

    /// Sets an option before [`Handle::initialize`].
    ///
    /// # Errors
    ///
    /// The option does not exist or rejects the value.
    pub fn set_option(&self, name: &str, value: &str) -> Result<(), MpvError> {
        let (name, value) = (c_string(name)?, c_string(value)?);
        // SAFETY: valid handle and NUL-terminated strings.
        check(unsafe {
            sys::mpv_set_option_string(self.raw.as_ptr(), name.as_ptr(), value.as_ptr())
        })
    }

    /// Finishes configuration and starts the player.
    ///
    /// # Errors
    ///
    /// libmpv could not start with these options.
    pub fn initialize(&self) -> Result<(), MpvError> {
        // SAFETY: valid, not yet initialised handle.
        check(unsafe { sys::mpv_initialize(self.raw.as_ptr()) })
    }

    /// Runs a command, waiting until libmpv has accepted it.
    ///
    /// # Errors
    ///
    /// The command failed.
    pub fn command(&self, args: &[&str]) -> Result<(), MpvError> {
        let owned: Vec<CString> = args
            .iter()
            .map(|arg| c_string(arg))
            .collect::<Result<_, _>>()?;
        let mut pointers: Vec<*const c_char> = owned.iter().map(|arg| arg.as_ptr()).collect();
        pointers.push(ptr::null());
        // SAFETY: a NULL-terminated array of valid strings, copied by libmpv.
        check(unsafe { sys::mpv_command(self.raw.as_ptr(), pointers.as_mut_ptr()) })
    }

    /// Sets a property from its string form.
    ///
    /// # Errors
    ///
    /// The property is unknown or rejects the value.
    pub fn set_property(&self, name: &str, value: &str) -> Result<(), MpvError> {
        let (name, value) = (c_string(name)?, c_string(value)?);
        // SAFETY: valid handle and strings.
        check(unsafe {
            sys::mpv_set_property_string(self.raw.as_ptr(), name.as_ptr(), value.as_ptr())
        })
    }

    /// Reads a property as a tree.
    ///
    /// # Errors
    ///
    /// The property is unknown or unavailable.
    pub fn property(&self, name: &str) -> Result<Value, MpvError> {
        let name = c_string(name)?;
        let mut node = sys::mpv_node {
            u: sys::mpv_node__bindgen_ty_1 { flag: 0 },
            format: sys::mpv_format_MPV_FORMAT_NONE,
        };
        // SAFETY: `node` is valid for libmpv to fill in.
        check(unsafe {
            sys::mpv_get_property(
                self.raw.as_ptr(),
                name.as_ptr(),
                sys::mpv_format_MPV_FORMAT_NODE,
                ptr::from_mut(&mut node).cast::<c_void>(),
            )
        })?;
        // SAFETY: libmpv just filled the node; it is freed right after.
        let value = unsafe { Value::from_node(&node) };
        // SAFETY: the node came from `mpv_get_property`.
        unsafe { sys::mpv_free_node_contents(&raw mut node) };
        Ok(value)
    }

    /// Reads a numeric property.
    #[must_use]
    pub fn number(&self, name: &str) -> Option<f64> {
        self.property(name).ok().and_then(|value| value.as_f64())
    }

    /// Asks for [`Event::Property`] when `name` changes.
    ///
    /// # Errors
    ///
    /// libmpv rejects the request.
    pub fn observe(&self, id: u64, name: &str) -> Result<(), MpvError> {
        let name = c_string(name)?;
        // SAFETY: valid handle and string.
        check(unsafe {
            sys::mpv_observe_property(
                self.raw.as_ptr(),
                id,
                name.as_ptr(),
                sys::mpv_format_MPV_FORMAT_NODE,
            )
        })
    }

    /// Asks for log lines at `level` ("error", "warn", ...).
    ///
    /// # Errors
    ///
    /// libmpv rejects the level.
    pub fn request_log(&self, level: &str) -> Result<(), MpvError> {
        let level = c_string(level)?;
        // SAFETY: valid handle and string.
        check(unsafe { sys::mpv_request_log_messages(self.raw.as_ptr(), level.as_ptr()) })
    }

    /// Calls `wake` whenever an event is queued, from any thread.
    ///
    /// # Safety
    ///
    /// `wake` must stay alive until this handle is dropped.
    pub unsafe fn set_wakeup(&self, wake: &Arc<Wake>) {
        // SAFETY: valid handle; the caller keeps `wake` alive, and libmpv
        // calls no callback once `mpv_terminate_destroy` has returned.
        unsafe {
            sys::mpv_set_wakeup_callback(
                self.raw.as_ptr(),
                Some(on_update),
                Arc::as_ptr(wake).cast_mut().cast::<c_void>(),
            );
        }
    }

    /// Waits up to `timeout` for the next event.
    pub fn wait_event(&self, timeout: Duration) -> Event {
        // SAFETY: valid handle; the event is read before the next call.
        let event = unsafe { &*sys::mpv_wait_event(self.raw.as_ptr(), timeout.as_secs_f64()) };
        // SAFETY: each payload pointer is the type libmpv documents for the
        // event id, valid until the next `mpv_wait_event` on this handle.
        unsafe {
            match event.event_id {
                sys::mpv_event_id_MPV_EVENT_NONE => Event::None,
                sys::mpv_event_id_MPV_EVENT_SHUTDOWN => Event::Shutdown,
                sys::mpv_event_id_MPV_EVENT_LOG_MESSAGE => {
                    let message = &*event.data.cast::<sys::mpv_event_log_message>();
                    Event::Log(format!(
                        "{}: {}",
                        owned(message.prefix),
                        owned(message.text).trim_end()
                    ))
                }
                sys::mpv_event_id_MPV_EVENT_FILE_LOADED => Event::FileLoaded,
                sys::mpv_event_id_MPV_EVENT_END_FILE => {
                    let end = &*event.data.cast::<sys::mpv_event_end_file>();
                    Event::EndFile(match end.reason {
                        sys::mpv_end_file_reason_MPV_END_FILE_REASON_EOF => EndReason::Eof,
                        sys::mpv_end_file_reason_MPV_END_FILE_REASON_STOP => EndReason::Stop,
                        sys::mpv_end_file_reason_MPV_END_FILE_REASON_QUIT => EndReason::Quit,
                        sys::mpv_end_file_reason_MPV_END_FILE_REASON_ERROR => {
                            EndReason::Error(MpvError(end.error))
                        }
                        _ => EndReason::Other,
                    })
                }
                sys::mpv_event_id_MPV_EVENT_SEEK => Event::Seek,
                sys::mpv_event_id_MPV_EVENT_PLAYBACK_RESTART => Event::PlaybackRestart,
                sys::mpv_event_id_MPV_EVENT_PROPERTY_CHANGE => {
                    let property = &*event.data.cast::<sys::mpv_event_property>();
                    let value = if property.format == sys::mpv_format_MPV_FORMAT_NODE
                        && !property.data.is_null()
                    {
                        Value::from_node(&*property.data.cast::<sys::mpv_node>())
                    } else {
                        Value::None
                    };
                    Event::Property {
                        id: event.reply_userdata,
                        value,
                    }
                }
                _ => Event::Other,
            }
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and this is its only owner; the call
        // waits for the core to stop, so no callback runs after it returns.
        unsafe { sys::mpv_terminate_destroy(self.raw.as_ptr()) };
    }
}

/// A flag libmpv's callbacks set and the pump thread waits on.
#[derive(Debug, Default)]
pub struct Wake {
    flag: Mutex<bool>,
    changed: Condvar,
}

impl Wake {
    fn lock(&self) -> MutexGuard<'_, bool> {
        self.flag.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Raises the flag and wakes a waiter.
    pub fn notify(&self) {
        *self.lock() = true;
        self.changed.notify_all();
    }

    /// Waits up to `timeout` for the flag, then clears it. Returns whether
    /// it was raised.
    pub fn wait(&self, timeout: Duration) -> bool {
        let mut flag = self.lock();
        if !*flag {
            flag = self
                .changed
                .wait_timeout(flag, timeout)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        std::mem::take(&mut *flag)
    }
}

/// Called by libmpv from any of its threads when there is a frame to render
/// or an event to read.
///
/// # Safety
///
/// `context` is the `Wake` registered with the render context, alive until
/// the context is freed.
unsafe extern "C" fn on_update(context: *mut c_void) {
    // SAFETY: by the contract above.
    unsafe { &*context.cast::<Wake>() }.notify();
}

/// What `mpv_render_context_update` can ask for.
pub const UPDATE_FRAME: u64 = sys::mpv_render_update_flag_MPV_RENDER_UPDATE_FRAME as u64;

/// The renderer's next picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingPicture {
    /// No picture is waiting.
    Empty,
    /// libmpv needs another render of the previous picture.
    Repeat,
    /// A new picture is waiting.
    New,
}

impl PendingPicture {
    fn from_flags(flags: u64) -> Self {
        let present = u64::from(sys::mpv_render_frame_info_flag_MPV_RENDER_FRAME_INFO_PRESENT);
        let repeat = u64::from(
            sys::mpv_render_frame_info_flag_MPV_RENDER_FRAME_INFO_REDRAW
                | sys::mpv_render_frame_info_flag_MPV_RENDER_FRAME_INFO_REPEAT,
        );
        if flags & present == 0 {
            return Self::Empty;
        }
        if flags & repeat != 0 {
            return Self::Repeat;
        }
        Self::New
    }
}

/// libmpv's software renderer for one player.
pub struct RenderContext {
    raw: NonNull<sys::mpv_render_context>,
    wake: Arc<Wake>,
}

// SAFETY: the render API may be used from one thread at a time, which the
// backend guarantees by giving the context to the render thread alone after
// creation.
unsafe impl Send for RenderContext {}
// SAFETY: only `render` and `update` are called, from that one thread.
unsafe impl Sync for RenderContext {}

impl RenderContext {
    /// Creates the software renderer. It must exist before a file loads.
    ///
    /// # Errors
    ///
    /// This libmpv has no software renderer, or the player is not initialised.
    pub fn software(handle: &Handle, wake: Arc<Wake>) -> Result<Self, MpvError> {
        let mut raw: *mut sys::mpv_render_context = ptr::null_mut();
        let mut api = *sys::MPV_RENDER_API_TYPE_SW;
        let mut params = [
            sys::mpv_render_param {
                type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_API_TYPE,
                data: api.as_mut_ptr().cast::<c_void>(),
            },
            sys::mpv_render_param {
                type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        // SAFETY: valid handle, a terminated parameter array and an out
        // pointer; `api` is NUL-terminated.
        check(unsafe {
            sys::mpv_render_context_create(&raw mut raw, handle.as_ptr(), params.as_mut_ptr())
        })?;
        let raw = NonNull::new(raw).ok_or(MpvError(sys::mpv_error_MPV_ERROR_GENERIC))?;
        // SAFETY: `wake` is kept alive by the context until it is freed.
        unsafe {
            sys::mpv_render_context_set_update_callback(
                raw.as_ptr(),
                Some(on_update),
                Arc::as_ptr(&wake).cast_mut().cast::<c_void>(),
            );
        }
        Ok(Self { raw, wake })
    }

    /// What libmpv wants done next; see [`UPDATE_FRAME`].
    #[must_use]
    pub fn update(&self) -> u64 {
        // SAFETY: valid context.
        unsafe { sys::mpv_render_context_update(self.raw.as_ptr()) }
    }

    /// The picture pending in the renderer. The frame announced by `update`
    /// can expire before the renderer checks its flags.
    #[must_use]
    pub fn pending_picture(&self) -> PendingPicture {
        let mut info = sys::mpv_render_frame_info {
            flags: 0,
            target_time: 0,
        };
        let param = sys::mpv_render_param {
            type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_NEXT_FRAME_INFO,
            data: ptr::from_mut(&mut info).cast::<c_void>(),
        };
        // SAFETY: valid context and a parameter pointing at a live struct of
        // the type this parameter fills.
        if unsafe { sys::mpv_render_context_get_info(self.raw.as_ptr(), param) } < 0 {
            return PendingPicture::New;
        }
        PendingPicture::from_flags(info.flags)
    }

    /// Renders the current frame as `bgr0` into `target`, `width` by
    /// `height` pixels with `stride` bytes per row, or consumes it without
    /// drawing when `target` is `None`. With `block_until_due` the call
    /// returns when mpv would show the frame, up to `video-timing-offset`
    /// (50 ms) later than the update that announced it.
    ///
    /// # Errors
    ///
    /// libmpv could not render.
    ///
    /// # Panics
    ///
    /// When `target` is too small for the size and stride: a caller bug.
    pub fn render(
        &self,
        target: Option<&mut [u8]>,
        width: u32,
        height: u32,
        stride: usize,
        block_until_due: bool,
    ) -> Result<(), MpvError> {
        let mut skip: c_int = i32::from(target.is_none());
        let mut block: c_int = i32::from(block_until_due);
        let mut size = [
            c_int::try_from(width)
                .map_err(|_| MpvError(sys::mpv_error_MPV_ERROR_INVALID_PARAMETER))?,
            c_int::try_from(height)
                .map_err(|_| MpvError(sys::mpv_error_MPV_ERROR_INVALID_PARAMETER))?,
        ];
        let mut format = *b"bgr0\0";
        let mut stride = stride;
        let mut params = vec![
            sys::mpv_render_param {
                type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: ptr::from_mut(&mut block).cast::<c_void>(),
            },
            sys::mpv_render_param {
                type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_SKIP_RENDERING,
                data: ptr::from_mut(&mut skip).cast::<c_void>(),
            },
        ];
        if let Some(target) = target {
            assert!(
                target.len() >= stride * height as usize && width as usize * 4 <= stride,
                "the render target is smaller than {width}x{height} at stride {stride}"
            );
            params.extend([
                sys::mpv_render_param {
                    type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_SW_SIZE,
                    data: size.as_mut_ptr().cast::<c_void>(),
                },
                sys::mpv_render_param {
                    type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_SW_FORMAT,
                    data: format.as_mut_ptr().cast::<c_void>(),
                },
                sys::mpv_render_param {
                    type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_SW_STRIDE,
                    data: ptr::from_mut(&mut stride).cast::<c_void>(),
                },
                sys::mpv_render_param {
                    type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_SW_POINTER,
                    data: target.as_mut_ptr().cast::<c_void>(),
                },
            ]);
        }
        params.push(sys::mpv_render_param {
            type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_INVALID,
            data: ptr::null_mut(),
        });
        // SAFETY: a terminated parameter array whose data pointers outlive
        // the call; the surface was checked to hold `stride * height` bytes.
        check(unsafe { sys::mpv_render_context_render(self.raw.as_ptr(), params.as_mut_ptr()) })
    }
}

impl Drop for RenderContext {
    fn drop(&mut self) {
        // SAFETY: no callback runs after the callback is cleared and the
        // context freed; `wake` outlives both because `self` still owns it.
        unsafe {
            sys::mpv_render_context_set_update_callback(self.raw.as_ptr(), None, ptr::null_mut());
            sys::mpv_render_context_free(self.raw.as_ptr());
        }
        let _ = &self.wake;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_flags_distinguish_a_discarded_frame_from_a_repeat() {
        let present = u64::from(sys::mpv_render_frame_info_flag_MPV_RENDER_FRAME_INFO_PRESENT);
        let redraw = u64::from(sys::mpv_render_frame_info_flag_MPV_RENDER_FRAME_INFO_REDRAW);
        let repeat = u64::from(sys::mpv_render_frame_info_flag_MPV_RENDER_FRAME_INFO_REPEAT);
        assert_eq!(PendingPicture::from_flags(0), PendingPicture::Empty);
        assert_eq!(PendingPicture::from_flags(present), PendingPicture::New);
        assert_eq!(
            PendingPicture::from_flags(present | redraw),
            PendingPicture::Repeat
        );
        assert_eq!(
            PendingPicture::from_flags(present | repeat),
            PendingPicture::Repeat
        );
    }
}
