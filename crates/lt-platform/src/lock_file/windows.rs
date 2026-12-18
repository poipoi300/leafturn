//! What Windows says about an open lock file: how many names it has, and
//! who owns it.

use std::{
    ffi::c_void,
    fs::File,
    io,
    os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
    ptr,
};

use windows_sys::Win32::{
    Foundation::{ERROR_SUCCESS, HANDLE, LocalFree},
    Security::{
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER, TokenOwner, TokenUser,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle, GetFinalPathNameByHandleW,
        GetVolumeInformationByHandleW, VOLUME_NAME_NT,
    },
    System::{
        SystemServices::FILE_PERSISTENT_ACLS,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

/// Whose files a lock may be. A file this process makes belongs to its
/// token's default owner: its user, or for an elevated administrator the
/// Administrators group, which no one outside it can give a file to.
#[derive(Clone, Copy, Debug)]
pub(super) enum Owners {
    /// The user and the default owner of this process's token.
    Token,
    /// The Null SID, which owns no file a test makes: another user, as far
    /// as the checks can tell, as making their file takes a privilege.
    #[cfg(test)]
    Nobody,
}

/// How many names the file `file` has.
pub(super) fn names(file: &File) -> io::Result<u32> {
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the call writes one `BY_HANDLE_FILE_INFORMATION` into
    // `information`, which outlives it, and `file` is open for the call.
    check(unsafe { GetFileInformationByHandle(handle(file), &raw mut information) })?;
    Ok(information.nNumberOfLinks)
}

/// Whether `owners` own `file`, or `true` where owners mean nothing: on a
/// volume that keeps no access lists, such as FAT, which reports every
/// file as everyone's, and on a network share, which names its own
/// accounts, never this machine's.
pub(super) fn owned_by(file: &File, owners: Owners) -> io::Result<bool> {
    if !keeps_owners(file)? {
        return Ok(true);
    }
    let descriptor = Descriptor::owner_of(file)?;
    match owners {
        Owners::Token => {
            let token = Token::of_this_process()?;
            // SAFETY: the descriptor holds a valid SID, and outlives both.
            unsafe {
                Ok(token.has(Role::User, descriptor.owner)?
                    || token.has(Role::DefaultOwner, descriptor.owner)?)
            }
        }
        #[cfg(test)]
        Owners::Nobody => {
            /// A SID's bytes, aligned for its sub-authorities.
            #[repr(C, align(4))]
            struct Sid([u8; 12]);
            // S-1-0-0: revision 1, one sub-authority, authority 0, and 0.
            let mut nobody = Sid([1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            // SAFETY: `nobody` is a valid SID, and the descriptor holds a
            // valid one; both outlive the call.
            Ok(unsafe { equal((&raw mut nobody).cast(), descriptor.owner) })
        }
    }
}

/// Whether the volume `file` is on keeps owners this machine's users have.
fn keeps_owners(file: &File) -> io::Result<bool> {
    let mut flags = 0;
    // SAFETY: the call writes one `u32` into `flags`, which outlives it,
    // and no buffer, as every other pointer is null; `file` is open for it.
    check(unsafe {
        GetVolumeInformationByHandleW(
            handle(file),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &raw mut flags,
            ptr::null_mut(),
            0,
        )
    })?;
    Ok(flags & FILE_PERSISTENT_ACLS != 0 && !is_remote(file)?)
}

/// Whether `file` is on a network share. Every share, whatever its drive
/// letter, is reached through the multiple UNC provider.
fn is_remote(file: &File) -> io::Result<bool> {
    const PROVIDER: &str = r"\device\mup\";
    let mut path = vec![0_u16; 260];
    loop {
        let capacity = u32::try_from(path.len()).unwrap_or(u32::MAX);
        // SAFETY: the call writes at most `capacity` units into `path`,
        // which outlives it, and `file` is open for the call.
        let written = unsafe {
            GetFinalPathNameByHandleW(handle(file), path.as_mut_ptr(), capacity, VOLUME_NAME_NT)
        };
        let written = usize::try_from(written).expect("a u32 fits in a usize on Windows");
        match written {
            0 => return Err(io::Error::last_os_error()),
            // Too short: `written` is the length it needs.
            needed if needed >= path.len() => path.resize(needed, 0),
            written => {
                let path = String::from_utf16_lossy(&path[..written]);
                return Ok(path
                    .get(..PROVIDER.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(PROVIDER)));
            }
        }
    }
}

/// The owner part of a file's security descriptor, which the system
/// allocated.
struct Descriptor {
    descriptor: PSECURITY_DESCRIPTOR,
    /// Points into `descriptor`.
    owner: PSID,
}

impl Descriptor {
    fn owner_of(file: &File) -> io::Result<Self> {
        let mut owner = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        // SAFETY: the call writes two pointers into `owner` and
        // `descriptor`, which outlive it, and none through the null ones;
        // `file`, opened to read, has the right to read its owner.
        let error = unsafe {
            GetSecurityInfo(
                handle(file),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &raw mut owner,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut descriptor,
            )
        };
        if error != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(error.cast_signed()));
        }
        let descriptor = Self { descriptor, owner };
        if descriptor.owner.is_null() {
            return Err(io::Error::other("the file has no owner"));
        }
        Ok(descriptor)
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: `GetSecurityInfo` allocated the descriptor for this one
        // owner to free with `LocalFree`, and nothing points into it now.
        unsafe { LocalFree(self.descriptor) };
    }
}

/// This process's access token, open to read.
struct Token(OwnedHandle);

impl Token {
    fn of_this_process() -> io::Result<Self> {
        let mut token = ptr::null_mut();
        // SAFETY: the call writes one handle into `token`, which outlives
        // it, and the pseudo-handle of this process needs no closing.
        check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) })?;
        // SAFETY: `token` is a new handle that nothing else owns.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(token) }))
    }

    /// Whether the token's `role` is `sid`.
    ///
    /// # Safety
    ///
    /// `sid` must point to a valid SID that outlives the call.
    unsafe fn has(&self, role: Role, sid: PSID) -> io::Result<bool> {
        let class = match role {
            Role::User => TokenUser,
            Role::DefaultOwner => TokenOwner,
        };
        // Room for a `TOKEN_USER` and the longest SID, aligned for both.
        let mut buffer = [0_u64; 16];
        let size = u32::try_from(size_of_val(&buffer)).expect("the buffer is small");
        let mut written = 0;
        // SAFETY: the call writes at most `size` bytes into `buffer`, which
        // outlives it, and one `u32` into `written`; the token is open.
        check(unsafe {
            GetTokenInformation(
                self.0.as_raw_handle(),
                class,
                buffer.as_mut_ptr().cast::<c_void>(),
                size,
                &raw mut written,
            )
        })?;
        let start = buffer.as_ptr();
        // SAFETY: the call wrote the structure `class` names at the start of
        // `buffer`, which is aligned for it, and its SID points into
        // `buffer`, which is still alive.
        let held = unsafe {
            match role {
                Role::User => (*start.cast::<TOKEN_USER>()).User.Sid,
                Role::DefaultOwner => (*start.cast::<TOKEN_OWNER>()).Owner,
            }
        };
        // SAFETY: `held` points into `buffer`, and `sid` is valid for the
        // caller; both outlive the call.
        Ok(unsafe { equal(held, sid) })
    }
}

/// A SID a token holds.
#[derive(Clone, Copy)]
enum Role {
    /// The user the token is for.
    User,
    /// The owner the token gives each object it makes.
    DefaultOwner,
}

/// Whether two SIDs are the same.
///
/// # Safety
///
/// Both must point to valid SIDs that outlive the call.
unsafe fn equal(one: PSID, other: PSID) -> bool {
    // SAFETY: the caller passes two valid SIDs, which the call only reads.
    unsafe { EqualSid(one, other) != 0 }
}

fn handle(file: &File) -> HANDLE {
    file.as_raw_handle()
}

/// The error of a call that returned `FALSE`.
fn check(succeeded: windows_sys::core::BOOL) -> io::Result<()> {
    if succeeded == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
