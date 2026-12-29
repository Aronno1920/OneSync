//! Short texts in the registry of Windows. Other systems have none, so nothing is ever found there.

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, RegSetKeyValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_SZ,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn read(root: HKEY, key: &str, name: &str) -> Option<String> {
        let (key, name) = (wide(key), wide(name));
        let mut text = [0u16; 1024];
        let mut size = size_of_val(&text) as u32;
        // SAFETY: the names are null-terminated, and `size` is that of the buffer in bytes.
        let code = unsafe {
            let value = text.as_mut_ptr() as _;
            RegGetValueW(root, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), value, &mut size)
        };
        let end = text.iter().position(|c| *c == 0)?;
        (code == 0 && end > 0).then(|| String::from_utf16_lossy(&text[..end]))
    }

    pub fn of_computer(key: &str, name: &str) -> Option<String> {
        read(HKEY_LOCAL_MACHINE, key, name)
    }

    pub fn of_user(key: &str, name: &str) -> Option<String> {
        read(HKEY_CURRENT_USER, key, name)
    }

    /// Returns whether it worked.
    pub fn set_of_user(key: &str, name: &str, value: &str) -> bool {
        let (key, name, value) = (wide(key), wide(name), wide(value));
        // SAFETY: all texts are null-terminated, and the size is that of `value` in bytes.
        let code = unsafe {
            let size = size_of_val(&value[..]) as u32;
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, value.as_ptr() as _, size)
        };
        code == 0
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn of_user(_key: &str, _name: &str) -> Option<String> {
        None
    }

    pub fn set_of_user(_key: &str, _name: &str, _value: &str) -> bool {
        false
    }
}

pub use imp::*;
