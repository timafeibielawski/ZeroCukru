//! Seals small secrets to the logged-in OS user, so a profile can open
//! without its passphrase on this PC only.
//!
//! Windows: DPAPI. Anyone signed in as this Windows user (or running code as
//! them) can unseal it; copying the file to another PC or account cannot.
//! Other systems: not supported yet, so the passphrase is always asked.

use std::io;

/// Ties sealed data to this app, so other DPAPI users can't be fed it.
#[cfg(windows)]
const ENTROPY: &[u8] = b"ZeroCukru remembered profile v1";

pub fn available() -> bool {
    cfg!(windows)
}

#[cfg(windows)]
pub fn seal(data: &[u8]) -> io::Result<Vec<u8>> {
    dpapi::run(data, true)
}

#[cfg(windows)]
pub fn unseal(data: &[u8]) -> io::Result<Vec<u8>> {
    dpapi::run(data, false)
}

#[cfg(not(windows))]
pub fn seal(_data: &[u8]) -> io::Result<Vec<u8>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no OS keystore on this system yet",
    ))
}

#[cfg(not(windows))]
pub fn unseal(_data: &[u8]) -> io::Result<Vec<u8>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no OS keystore on this system yet",
    ))
}

#[cfg(windows)]
mod dpapi {
    use std::io;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    fn blob(data: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
        Ok(CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(data.len()).map_err(|_| io::ErrorKind::InvalidInput)?,
            // DPAPI only reads input blobs.
            pbData: data.as_ptr().cast_mut(),
        })
    }

    pub fn run(data: &[u8], seal: bool) -> io::Result<Vec<u8>> {
        let input = blob(data)?;
        let entropy = blob(super::ENTROPY)?;
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: the input blobs point at live slices for the whole call;
        // on success DPAPI allocates `out`, which we copy and free once.
        unsafe {
            let ok = if seal {
                CryptProtectData(
                    &input,
                    std::ptr::null(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            // Wipe our copy's source before handing the buffer back.
            std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
            LocalFree(out.pbData.cast());
            Ok(bytes)
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn seal_roundtrip() {
        let sealed = super::seal(b"storage key").unwrap();
        assert_ne!(&sealed[..], b"storage key");
        assert_eq!(super::unseal(&sealed).unwrap(), b"storage key");
        let mut bad = sealed.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert!(super::unseal(&bad).is_err());
    }
}
