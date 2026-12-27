//! Protection of stored passwords and keys.
//!
//! Windows: DPAPI, tied to the Windows account. Copying the settings file to another
//! account or computer makes the passwords unreadable, and they have to be typed again.
//! Other systems: no protection beyond file permissions, marked as such in the file.

use crate::error::{Error, Result};
use crate::text;
use base64::{engine::general_purpose::STANDARD, Engine};

const DPAPI: &str = "dpapi:";
const PLAIN: &str = "plain:";

pub fn protect(secret: &str) -> Result<String> {
    if secret.is_empty() {
        return Ok(String::new());
    }
    #[cfg(windows)]
    return Ok(format!("{DPAPI}{}", STANDARD.encode(dpapi::transform(secret.as_bytes(), true)?)));
    #[cfg(not(windows))]
    Ok(format!("{PLAIN}{}", STANDARD.encode(secret)))
}

pub fn unprotect(stored: &str) -> Result<String> {
    if stored.is_empty() {
        return Ok(String::new());
    }
    let bad = || Error::other(text!("error.password_unreadable"));
    let bytes = if let Some(data) = stored.strip_prefix(DPAPI) {
        let data = STANDARD.decode(data).map_err(|_| bad())?;
        dpapi::transform(&data, false).map_err(|_| bad())?
    } else if let Some(data) = stored.strip_prefix(PLAIN) {
        STANDARD.decode(data).map_err(|_| bad())?
    } else {
        return Err(bad());
    };
    String::from_utf8(bytes).map_err(|_| bad())
}

#[cfg(not(windows))]
mod dpapi {
    pub fn transform(_data: &[u8], _protect: bool) -> super::Result<Vec<u8>> {
        Err(super::Error::other(super::text!("error.windows_only")))
    }
}

#[cfg(windows)]
mod dpapi {
    use super::*;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    pub fn transform(data: &[u8], protect: bool) -> Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        // SAFETY: `input` describes `data`, which is only read. On success the system
        // allocates `out`, which is copied and then released with LocalFree.
        unsafe {
            let (null, none) = (std::ptr::null(), std::ptr::null());
            let ok = if protect {
                CryptProtectData(&input, null, none, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    none,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            };
            if ok == 0 {
                return Err(Error::io(std::io::Error::last_os_error(), text!("error.credential_protection")));
            }
            let result = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            LocalFree(out.pbData as _);
            Ok(result)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let p = protect("pä$$ word").unwrap();
        assert!(!p.contains("word"));
        assert_eq!(unprotect(&p).unwrap(), "pä$$ word");
        assert_eq!(protect("").unwrap(), "");
        assert!(unprotect("just text").is_err());
        assert!(unprotect("dpapi:AAAA").is_err());
    }
}
