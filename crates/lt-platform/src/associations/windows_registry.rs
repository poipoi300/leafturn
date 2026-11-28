use std::{io, ptr};

use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS},
    System::Registry::{
        HKEY_CURRENT_USER, REG_NONE, REG_SZ, RRF_RT_REG_NONE, RRF_RT_REG_SZ, RegDeleteKeyValueW,
        RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
    },
    UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify},
};

use super::{RegistryStore, RegistryValue};

/// The native registry for the current Windows user.
#[derive(Clone, Copy, Debug, Default)]
pub struct CurrentUserRegistry;

impl RegistryStore for CurrentUserRegistry {
    fn read_value(&self, key: &str, name: &str) -> io::Result<Option<RegistryValue>> {
        let key = wide_key(key)?;
        let name = wide(name)?;
        let mut kind = 0;
        let mut bytes = 0;
        let flags = RRF_RT_REG_NONE | RRF_RT_REG_SZ;
        // SAFETY: Both strings are terminated. A null data pointer requests the size.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                flags,
                &mut kind,
                ptr::null_mut(),
                &mut bytes,
            )
        };
        if missing(status) {
            return Ok(None);
        }
        checked(status)?;
        // Leave room for the terminator RegGetValueW may append to REG_SZ.
        let mut data = vec![0_u16; usize::try_from(bytes.div_ceil(2)).unwrap() + 1];
        bytes = byte_len(&data)?;
        // SAFETY: The buffer is aligned for UTF-16 and bytes initially holds its size.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                flags,
                &mut kind,
                data.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if missing(status) {
            return Ok(None);
        }
        checked(status)?;
        let value = match kind {
            REG_NONE if bytes == 0 => RegistryValue::None,
            REG_SZ if bytes.is_multiple_of(2) => {
                data.truncate(usize::try_from(bytes / 2).unwrap());
                let units = data.strip_suffix(&[0]).ok_or_else(invalid_value)?;
                RegistryValue::String(String::from_utf16(units).map_err(|_| invalid_value())?)
            }
            _ => return Err(invalid_value()),
        };
        Ok(Some(value))
    }

    fn set_value(&mut self, key: &str, name: &str, value: &RegistryValue) -> io::Result<()> {
        let key = wide_key(key)?;
        let name = wide(name)?;
        let (kind, data) = match value {
            RegistryValue::String(text) => (REG_SZ, wide(text)?),
            RegistryValue::None => (REG_NONE, Vec::new()),
        };
        let bytes = byte_len(&data)?;
        let data = if data.is_empty() {
            ptr::null()
        } else {
            data.as_ptr().cast()
        };
        // SAFETY: Both strings are terminated and the value buffer holds the declared size.
        checked(unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                kind,
                data,
                bytes,
            )
        })
    }

    fn delete_value(&mut self, key: &str, name: &str) -> io::Result<()> {
        let key = wide_key(key)?;
        let name = wide(name)?;
        // SAFETY: Both strings are terminated and remain alive throughout the call.
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        if missing(status) {
            Ok(())
        } else {
            checked(status)
        }
    }

    fn delete_tree(&mut self, key: &str) -> io::Result<()> {
        let key = wide_key(key)?;
        // SAFETY: The nonempty, terminated key is relative to HKEY_CURRENT_USER.
        let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
        if missing(status) {
            Ok(())
        } else {
            checked(status)
        }
    }

    fn associations_changed(&mut self) {
        // SAFETY: SHCNE_ASSOCCHANGED takes no item pointers.
        unsafe {
            SHChangeNotify(
                SHCNE_ASSOCCHANGED as i32,
                SHCNF_IDLIST,
                ptr::null(),
                ptr::null(),
            );
        }
    }
}

fn wide_key(key: &str) -> io::Result<Vec<u16>> {
    super::validate_registry_key(key)?;
    wide(key)
}

fn wide(text: &str) -> io::Result<Vec<u16>> {
    if text.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in registry string",
        ));
    }
    Ok(text.encode_utf16().chain([0]).collect())
}

fn byte_len(data: &[u16]) -> io::Result<u32> {
    u32::try_from(std::mem::size_of_val(data)).map_err(|_| invalid_value())
}

fn invalid_value() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid association registry value",
    )
}

fn missing(status: u32) -> bool {
    matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)
}

fn checked(status: u32) -> io::Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(i32::from_ne_bytes(
            status.to_ne_bytes(),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_native_store_round_trips_in_a_temporary_current_user_key() {
        struct ScratchKey(String);
        impl Drop for ScratchKey {
            fn drop(&mut self) {
                let _ = CurrentUserRegistry.delete_tree(&self.0);
            }
        }

        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).unwrap();
        let root = ScratchKey(format!(
            r"Software\Leafturn.RegistryTest.{:032x}",
            u128::from_ne_bytes(random)
        ));
        let key = format!(r"{}\Child", root.0);
        let mut store = CurrentUserRegistry;
        let book = RegistryValue::String("漫画のページ.cbz".to_owned());

        assert_eq!(store.read_value(&key, "").unwrap(), None);
        store.set_value(&key, "", &book).unwrap();
        store
            .set_value(&key, "Marker", &RegistryValue::None)
            .unwrap();
        assert_eq!(store.read_value(&key, "").unwrap(), Some(book));
        assert_eq!(
            store.read_value(&key, "marker").unwrap(),
            Some(RegistryValue::None)
        );
        store.delete_value(&key, "Marker").unwrap();
        store.delete_value(&key, "Marker").unwrap();
        assert_eq!(store.read_value(&key, "Marker").unwrap(), None);
        assert!(store.delete_tree("").is_err());
        assert!(store.delete_tree(r"\").is_err());
        assert!(store.delete_tree(r"Software\..\Leafturn").is_err());
        assert!(store.read_value(&key, "bad\0name").is_err());

        store.delete_tree(&root.0).unwrap();
        assert_eq!(store.read_value(&key, "").unwrap(), None);
        store.delete_tree(&root.0).unwrap();
    }
}
