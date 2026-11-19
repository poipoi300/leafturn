//! libmpv's custom stream protocol, which `libmpv2-sys` does not wrap.
//!
//! The declarations below match `mpv/stream_cb.h` of libmpv 0.42 (client API
//! 2.x), whose header calls the API "not stable yet". `mpv_stream_cb_add_ro`
//! registers a URL scheme; for every `loadfile` of that scheme libmpv calls
//! the open callback, which hands back a cookie and read, seek, size and close
//! callbacks. Here the cookie is a position in a shared [`ByteSource`], so
//! media inside an archive or a descriptor span plays without a path.

use std::ffi::{c_char, c_int, c_void};
use std::sync::Arc;

use libmpv2_sys::mpv_handle;
use lt_source::ByteSource;

type ReadFn = unsafe extern "C" fn(cookie: *mut c_void, buf: *mut c_char, nbytes: u64) -> i64;
type SeekFn = unsafe extern "C" fn(cookie: *mut c_void, offset: i64) -> i64;
type SizeFn = unsafe extern "C" fn(cookie: *mut c_void) -> i64;
type CloseFn = unsafe extern "C" fn(cookie: *mut c_void);
type CancelFn = unsafe extern "C" fn(cookie: *mut c_void);
type OpenFn =
    unsafe extern "C" fn(user_data: *mut c_void, uri: *mut c_char, info: *mut StreamInfo) -> c_int;

/// `mpv_stream_cb_info`.
#[repr(C)]
pub struct StreamInfo {
    cookie: *mut c_void,
    read_fn: Option<ReadFn>,
    seek_fn: Option<SeekFn>,
    size_fn: Option<SizeFn>,
    close_fn: Option<CloseFn>,
    /// Since client API 1.106.
    cancel_fn: Option<CancelFn>,
}

unsafe extern "C" {
    fn mpv_stream_cb_add_ro(
        ctx: *mut mpv_handle,
        protocol: *const c_char,
        user_data: *mut c_void,
        open_fn: OpenFn,
    ) -> c_int;
}

/// `MPV_ERROR_UNSUPPORTED` and `MPV_ERROR_GENERIC`, which the seek and size
/// callbacks return instead of a position.
const UNSUPPORTED: i64 = -18;
const GENERIC: i64 = -20;
/// `MPV_ERROR_LOADING_FAILED`, returned by the open callback.
const LOADING_FAILED: c_int = -13;

/// One open stream: the source and where the next read starts.
struct Cookie {
    source: Arc<dyn ByteSource>,
    position: u64,
}

/// What `user_data` points at: the source every open of the scheme reads.
pub struct Registered {
    source: Arc<dyn ByteSource>,
}

impl Registered {
    /// Registers `protocol` on `handle`; each open creates a stream over
    /// `source`. The returned value must outlive the handle: libmpv stops
    /// calling the callbacks once `mpv_terminate_destroy` returns.
    ///
    /// # Safety
    ///
    /// `handle` is a valid, not yet destroyed libmpv handle, and the caller
    /// keeps the returned box alive until after destroying it.
    pub unsafe fn register(
        handle: *mut mpv_handle,
        protocol: &std::ffi::CStr,
        source: Arc<dyn ByteSource>,
    ) -> Result<Box<Self>, c_int> {
        let registered = Box::new(Self { source });
        let user_data = std::ptr::from_ref::<Self>(&registered)
            .cast_mut()
            .cast::<c_void>();
        // SAFETY: the handle is valid by the caller's promise, and
        // `user_data` stays valid as long as the returned box lives.
        let status = unsafe { mpv_stream_cb_add_ro(handle, protocol.as_ptr(), user_data, open) };
        if status < 0 {
            Err(status)
        } else {
            Ok(registered)
        }
    }
}

/// Fills `info` for a new stream. libmpv calls it from a demuxer thread.
///
/// # Safety
///
/// Called by libmpv with the `user_data` given to `register` and a valid
/// `info`.
unsafe extern "C" fn open(
    user_data: *mut c_void,
    _uri: *mut c_char,
    info: *mut StreamInfo,
) -> c_int {
    // SAFETY: `user_data` is the `Registered` box, alive until the handle is
    // destroyed; `info` is valid for this call.
    let (registered, info) = unsafe { (&*user_data.cast::<Registered>(), &mut *info) };
    let cookie = Box::new(Cookie {
        source: Arc::clone(&registered.source),
        position: 0,
    });
    info.cookie = Box::into_raw(cookie).cast();
    info.read_fn = Some(read);
    info.seek_fn = Some(seek);
    info.size_fn = Some(size);
    info.close_fn = Some(close);
    info.cancel_fn = None;
    if registered.source.len().is_none() {
        // A stream of unknown length cannot be seeked; refuse it rather than
        // play something half of the suite cannot rely on.
        // SAFETY: `info.cookie` was just created from a box above.
        drop(unsafe { Box::from_raw(info.cookie.cast::<Cookie>()) });
        info.cookie = std::ptr::null_mut();
        return LOADING_FAILED;
    }
    0
}

/// # Safety
///
/// `cookie` came from [`open`] and `buf` has room for `nbytes`.
unsafe extern "C" fn read(cookie: *mut c_void, buf: *mut c_char, nbytes: u64) -> i64 {
    // SAFETY: the cookie is a live `Cookie` until `close`, and libmpv does
    // not call two callbacks of one stream at once.
    let cookie = unsafe { &mut *cookie.cast::<Cookie>() };
    let want =
        usize::try_from(nbytes).map_or(lt_source::MAX_READ_AT, |n| n.min(lt_source::MAX_READ_AT));
    // SAFETY: `buf` holds `nbytes >= want` writable bytes.
    let out = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), want) };
    match cookie.source.read_at(cookie.position, out) {
        Ok(read) => {
            cookie.position += read as u64;
            i64::try_from(read).unwrap_or(-1)
        }
        Err(_) => -1,
    }
}

/// # Safety
///
/// `cookie` came from [`open`].
unsafe extern "C" fn seek(cookie: *mut c_void, offset: i64) -> i64 {
    // SAFETY: as in `read`.
    let cookie = unsafe { &mut *cookie.cast::<Cookie>() };
    let (Ok(target), Some(len)) = (u64::try_from(offset), cookie.source.len()) else {
        return GENERIC;
    };
    if target > len {
        return GENERIC;
    }
    cookie.position = target;
    offset
}

/// # Safety
///
/// `cookie` came from [`open`].
unsafe extern "C" fn size(cookie: *mut c_void) -> i64 {
    // SAFETY: as in `read`.
    let cookie = unsafe { &*cookie.cast::<Cookie>() };
    cookie
        .source
        .len()
        .and_then(|len| i64::try_from(len).ok())
        .unwrap_or(UNSUPPORTED)
}

/// # Safety
///
/// `cookie` came from [`open`] and is not used again.
unsafe extern "C" fn close(cookie: *mut c_void) {
    // SAFETY: `open` made the cookie with `Box::into_raw`, and libmpv closes
    // each stream once.
    drop(unsafe { Box::from_raw(cookie.cast::<Cookie>()) });
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    #[derive(Debug)]
    struct Memory(Vec<u8>);

    impl ByteSource for Memory {
        fn len(&self) -> Option<u64> {
            Some(self.0.len() as u64)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            let start = usize::try_from(offset)
                .unwrap_or(usize::MAX)
                .min(self.0.len());
            let count = buf.len().min(self.0.len() - start).min(3);
            buf[..count].copy_from_slice(&self.0[start..start + count]);
            Ok(count)
        }
    }

    #[derive(Debug)]
    struct Unsized;

    impl ByteSource for Unsized {
        fn len(&self) -> Option<u64> {
            None
        }

        fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("unreadable"))
        }
    }

    fn open_stream(source: Arc<dyn ByteSource>) -> (Box<Registered>, StreamInfo, c_int) {
        let registered = Box::new(Registered { source });
        let mut info = StreamInfo {
            cookie: std::ptr::null_mut(),
            read_fn: None,
            seek_fn: None,
            size_fn: None,
            close_fn: None,
            cancel_fn: None,
        };
        let user_data = std::ptr::from_ref::<Registered>(&registered)
            .cast_mut()
            .cast::<c_void>();
        // SAFETY: `user_data` is a live `Registered` and `info` is valid.
        let status = unsafe { open(user_data, std::ptr::null_mut(), &raw mut info) };
        (registered, info, status)
    }

    #[test]
    fn a_stream_reads_seeks_and_reports_its_size_through_the_callbacks() {
        let (_registered, info, status) = open_stream(Arc::new(Memory(b"0123456789".to_vec())));
        assert_eq!(status, 0);
        let read = info.read_fn.unwrap();
        let seek = info.seek_fn.unwrap();
        let size = info.size_fn.unwrap();
        let mut buf = [0_u8; 8];
        // SAFETY: the cookie is the live stream `open` made, `buf` is
        // writable for 8 bytes, and the stream is closed once at the end.
        unsafe {
            assert_eq!(size(info.cookie), 10);
            // The source returns at most three bytes per call: a short read.
            assert_eq!(read(info.cookie, buf.as_mut_ptr().cast(), 8), 3);
            assert_eq!(&buf[..3], b"012");
            assert_eq!(seek(info.cookie, 8), 8);
            assert_eq!(read(info.cookie, buf.as_mut_ptr().cast(), 8), 2);
            assert_eq!(&buf[..2], b"89");
            assert_eq!(read(info.cookie, buf.as_mut_ptr().cast(), 8), 0);
            assert_eq!(seek(info.cookie, 10), 10);
            assert_eq!(seek(info.cookie, 11), GENERIC);
            assert_eq!(seek(info.cookie, -1), GENERIC);
            assert_eq!(seek(info.cookie, 0), 0);
            assert_eq!(read(info.cookie, buf.as_mut_ptr().cast(), 2), 2);
            assert_eq!(&buf[..2], b"01");
            info.close_fn.unwrap()(info.cookie);
        }
    }

    #[test]
    fn a_source_of_unknown_length_is_refused_at_open() {
        let (_registered, info, status) = open_stream(Arc::new(Unsized));
        assert_eq!(status, LOADING_FAILED);
        assert!(info.cookie.is_null());
    }

    #[test]
    fn a_failing_source_is_reported_as_a_read_error() {
        struct Failing;
        impl ByteSource for Failing {
            fn len(&self) -> Option<u64> {
                Some(10)
            }

            fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("disk gone"))
            }
        }
        let (_registered, info, status) = open_stream(Arc::new(Failing));
        assert_eq!(status, 0);
        let mut buf = [0_u8; 4];
        // SAFETY: the cookie is live until closed below; `buf` is writable.
        unsafe {
            assert_eq!(
                info.read_fn.unwrap()(info.cookie, buf.as_mut_ptr().cast(), 4),
                -1
            );
            info.close_fn.unwrap()(info.cookie);
        }
    }

    #[test]
    fn a_registered_scheme_is_a_valid_url_for_the_handle() {
        let name = std::ffi::CString::new("ltsrc").unwrap();
        // SAFETY: creating, registering on and destroying a private handle.
        unsafe {
            let handle = libmpv2_sys::mpv_create();
            assert!(!handle.is_null());
            let registered =
                Registered::register(handle, &name, Arc::new(Memory(vec![1, 2, 3]))).unwrap();
            libmpv2_sys::mpv_terminate_destroy(handle);
            drop(registered);
        }
    }
}
