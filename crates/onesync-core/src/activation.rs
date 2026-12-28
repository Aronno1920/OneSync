//! OneSync Pro: the ID of this computer and activation keys, without a connection to any server.
//!
//! An activation key is the signature of the developer for one Computer Hardware ID. The program
//! contains only the public half of the developer's key, so nothing in it helps to make activation
//! keys. `crates/onesync-keys` makes them. It is not delivered.
//!
//! Besides, there is one general activation key, which the owner chose. It is valid on every computer.

use crate::config::{write_atomic, DataDir};
use crate::error::{Error, Result};
use crate::text;
use crate::vars;
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use std::sync::OnceLock;

/// Belongs to the private key of the developer. Another one makes all issued activation keys useless.
const PUBLIC_KEY: &str = "ffa4514b9e3242c213beba96c21f4af7ee570423d7ed47e1457b24808011edb0";

/// The fingerprint of the general activation key. The key itself must not stand in the sources or in
/// the program, where anybody could read it.
const GENERAL_KEY: &str = "58678a212ebba473d642e643211dd14b7f778c102e282dd27a5da755be3cd0e1";

/// The first byte of every signed key, so that a later version can tell other kinds apart.
const FORMAT: u8 = 1;
const SIGNATURE: usize = 64;

/// 16 digits that stay the same as long as the computer does. They reveal nothing about it.
pub fn hardware_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let computer = system::board().or_else(system::installation).unwrap_or_else(vars::computer_name);
        blake3::derive_key("OneSync 2026-12-28 Computer Hardware ID", computer.to_lowercase().as_bytes())[..8]
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect()
    })
}

/// Whether a valid key for this computer is stored.
pub fn is_active(dir: &DataDir) -> bool {
    std::fs::read_to_string(dir.activation()).is_ok_and(|key| check(&key, hardware_id()).is_ok())
}

/// Store a key if it is valid for this computer. A wrong one changes nothing.
pub fn activate(dir: &DataDir, key: &str) -> Result<()> {
    check(key, hardware_id())?;
    write_atomic(&dir.activation(), key.trim())
}

/// Whether a key is valid for the computer with this ID.
pub fn check(key: &str, id: &str) -> Result<()> {
    if fingerprint(key) == GENERAL_KEY {
        return Ok(());
    }
    let public: Vec<u8> = (0..PUBLIC_KEY.len()).step_by(2).filter_map(|i| u8::from_str_radix(&PUBLIC_KEY[i..i + 2], 16).ok()).collect();
    verify(key, id, &public)
}

/// From which nobody can find out the key.
fn fingerprint(key: &str) -> String {
    let key: String = digits(key).collect();
    blake3::Hash::from(blake3::derive_key("OneSync 2026-12-28 general activation key", key.as_bytes())).to_hex().to_string()
}

fn verify(key: &str, id: &str, public: &[u8]) -> Result<()> {
    let bytes = decode(key).filter(|b| b.len() == 1 + SIGNATURE && b[0] == FORMAT);
    let bytes = bytes.ok_or_else(|| Error::other(text!("activation.incomplete")))?;
    UnparsedPublicKey::new(&ED25519, public)
        .verify(&message(id), &bytes[1..])
        .map_err(|_| Error::other(text!("activation.wrong")))
}

/// Make a key for the computer with this ID. `None` if the private key (PKCS #8) is unusable.
pub fn issue(private: &[u8], id: &str) -> Option<String> {
    let signature = Ed25519KeyPair::from_pkcs8(private).ok()?.sign(&message(id));
    let key = encode(&[&[FORMAT], signature.as_ref()].concat());
    // In groups, for people who have to type it.
    Some(key.as_bytes().chunks(8).map(|g| String::from_utf8_lossy(g)).collect::<Vec<_>>().join("-"))
}

/// The public half of a private key, as it has to stand in `PUBLIC_KEY`.
pub fn public_key(private: &[u8]) -> Option<String> {
    let pair = Ed25519KeyPair::from_pkcs8(private).ok()?;
    Some(pair.public_key().as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

fn message(id: &str) -> Vec<u8> {
    format!("OneSync Pro\n{FORMAT}\n{id}").into_bytes()
}

// ---------------------------------------------------------------- spelling

/// Without I, L, O and U, which are easily confused.
const DIGITS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn encode(bytes: &[u8]) -> String {
    let bits: Vec<u8> = bytes.iter().flat_map(|b| (0..8).rev().map(move |i| b >> i & 1)).collect();
    bits.chunks(5).map(|c| DIGITS[c.iter().fold(0, |n, b| n << 1 | b) as usize] as char).collect()
}

/// Ignores spaces, dashes and line breaks, wherever a message has put them.
fn digits(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|c| c.is_alphanumeric()).map(|c| match c.to_ascii_uppercase() {
        'O' => '0',
        'I' | 'L' => '1',
        c => c,
    })
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let mut bits = Vec::new();
    for c in digits(text) {
        let n = DIGITS.iter().position(|d| *d as char == c)?;
        bits.extend((0..5).rev().map(|i| (n >> i & 1) as u8));
    }
    Some(bits.as_chunks::<8>().0.iter().map(|c| c.iter().fold(0, |n, b| n << 1 | b)).collect())
}

// ---------------------------------------------------------------- the computer

/// The number that the manufacturer gave the computer, if it is one. Many boards contain only a
/// placeholder, with which all of them would be the same computer.
fn unique(uuid: &[u8]) -> Option<String> {
    const PLACEHOLDER: [u8; 16] = [0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0, 7, 0, 8, 0, 9];
    if uuid.len() != 16 || uuid.iter().all(|b| *b == uuid[0]) || uuid == PLACEHOLDER {
        return None;
    }
    Some(uuid.iter().map(|b| format!("{b:02x}")).collect())
}

/// Finds the number in the description of the hardware (SMBIOS), which is a row of structures:
/// a kind, a length, the content of that length, and texts up to two zeros.
fn number_in(mut table: &[u8]) -> Option<String> {
    while let [kind, length, ..] = *table {
        let length = length as usize;
        if length < 4 || length > table.len() {
            return None;
        }
        if kind == 1 {
            return unique(table[..length].get(8..24)?);
        }
        let texts = table[length..].windows(2).position(|w| w == [0, 0])?;
        table = &table[length + texts + 2..];
    }
    None
}

#[cfg(windows)]
mod system {
    use windows_sys::Win32::System::SystemInformation::GetSystemFirmwareTable;

    /// Survives a new installation of Windows.
    pub fn board() -> Option<String> {
        const SMBIOS: u32 = u32::from_be_bytes(*b"RSMB");
        // SAFETY: without a buffer, the function only tells the size.
        let size = unsafe { GetSystemFirmwareTable(SMBIOS, 0, std::ptr::null_mut(), 0) };
        let mut data = vec![0u8; size as usize];
        // SAFETY: the buffer has the size given.
        let read = unsafe { GetSystemFirmwareTable(SMBIOS, 0, data.as_mut_ptr() as _, size) };
        // Windows puts version numbers and the length in front.
        super::number_in(data.get(8..read.min(size) as usize)?)
    }

    /// Windows makes it up when it is installed.
    pub fn installation() -> Option<String> {
        crate::registry::of_computer(r"SOFTWARE\Microsoft\Cryptography", "MachineGuid")
    }
}

#[cfg(not(windows))]
mod system {
    /// Only the administrator may read it.
    pub fn board() -> Option<String> {
        None
    }

    pub fn installation() -> Option<String> {
        let id = std::fs::read_to_string("/etc/machine-id").ok()?;
        Some(id.trim().to_string()).filter(|id| !id.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::rand::SystemRandom;

    const ID: &str = "6E6B15BE9194EA41";

    fn developer() -> (Vec<u8>, Vec<u8>) {
        let private = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap().as_ref().to_vec();
        let public = Ed25519KeyPair::from_pkcs8(&private).unwrap().public_key().as_ref().to_vec();
        (private, public)
    }

    /// The entry that explains the problem.
    fn problem(r: Result<()>) -> String {
        r.unwrap_err().text().store()
    }

    #[test]
    fn a_key_activates_one_computer() {
        let (private, public) = developer();
        let key = issue(&private, ID).unwrap();
        assert_eq!((key.len(), key.split('-').count()), (116, 13), "{key}");
        verify(&key, ID, &public).unwrap();
        assert!(problem(verify(&key, "6E6B15BE9194EA42", &public)).contains("activation.wrong"));
        // Made by somebody else.
        let forged = issue(&developer().0, ID).unwrap();
        assert!(problem(verify(&forged, ID, &public)).contains("activation.wrong"));
        assert!(check(&forged, ID).is_err());
        assert!(issue(b"no key", ID).is_none());
    }

    #[test]
    fn keys_may_be_typed_or_come_from_a_message() {
        let (private, public) = developer();
        let key = issue(&private, ID).unwrap();
        for typed in [
            key.to_lowercase(),
            key.replace('-', ""),
            key.replace('-', " \u{2013}\r\n> "),
            format!("  {key}\n"),
            key.replace('0', "O").replace('1', "l"),
        ] {
            verify(&typed, ID, &public).unwrap_or_else(|e| panic!("{typed}: {e}"));
        }
    }

    #[test]
    fn incomplete_and_mistyped_keys_are_told_apart() {
        let (private, public) = developer();
        let key = issue(&private, ID).unwrap();
        for part in ["", "   ", "1234", &key[..key.len() - 1], &format!("{key}-00000000"), &key.replacen('0', "U", 1), "ছবি"] {
            assert!(problem(verify(part, ID, &public)).contains("activation.incomplete"), "{part}");
        }
        for n in 2..key.len() {
            let other = if &key[n..=n] == "7" { "8" } else { "7" };
            if &key[n..=n] != "-" {
                let typed = format!("{}{other}{}", &key[..n], &key[n + 1..]);
                assert!(problem(verify(&typed, ID, &public)).contains("activation.wrong"), "{typed}");
            }
        }
    }

    #[test]
    fn the_general_key_is_recognized_in_every_spelling_and_no_other_one_is() {
        let known = fingerprint("0EXAMP1E1");
        for typed in ["0EXAMP1E1", "0examp1e1", "OEXAMPLEI", " 0EXA-MP1 E1\r\n"] {
            assert_eq!(fingerprint(typed), known, "{typed}");
        }
        for other in ["", "0EXAMP1E", "0EXAMP1E11", "0EXAMP1E2"] {
            assert_ne!(fingerprint(other), known, "{other}");
            assert!(check(other, ID).is_err(), "{other}");
        }
        assert!(GENERAL_KEY.len() == 64 && GENERAL_KEY.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    }

    #[test]
    fn a_wrong_key_does_not_replace_a_stored_one() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir(tmp.path().to_path_buf());
        assert!(!is_active(&dir));
        std::fs::write(dir.activation(), "stored before").unwrap();
        assert!(activate(&dir, &issue(&developer().0, hardware_id()).unwrap()).is_err());
        assert_eq!(std::fs::read_to_string(dir.activation()).unwrap(), "stored before");
        assert!(!is_active(&dir), "what is stored is checked, not only that something is there");
    }

    #[test]
    fn the_program_contains_a_usable_public_key() {
        assert_eq!(PUBLIC_KEY.len(), 64);
        assert!(PUBLIC_KEY.bytes().all(|b| b.is_ascii_hexdigit()) && PUBLIC_KEY.bytes().any(|b| b != b'0'));
    }

    #[test]
    fn this_computer_has_an_id() {
        let id = hardware_id();
        assert!(id.len() == 16 && id.bytes().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b)), "{id}");
        assert_eq!(id, hardware_id());
        #[cfg(windows)]
        assert!(system::installation().is_some_and(|i| i.len() == 36));
    }

    #[test]
    fn the_number_of_the_computer_is_found_and_placeholders_are_not() {
        let number: Vec<u8> = (10..26).collect();
        let table = |uuid: &[u8]| {
            // BIOS with two texts, a structure without texts, then the computer.
            let mut t = vec![0, 6, 0, 0, 1, 2];
            t.extend(b"Maker\0Version\0\0");
            t.extend([12, 4, 1, 0, 0, 0]);
            t.extend([1, 27, 2, 0, 1, 2, 3, 4]);
            t.extend(uuid);
            t.extend([6, 0, 0]);
            t.extend(b"Name\0\0");
            t
        };
        assert_eq!(number_in(&table(&number)).unwrap(), "0a0b0c0d0e0f10111213141516171819");
        for useless in [[0u8; 16], [255; 16], [0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0, 7, 0, 8, 0, 9]] {
            assert_eq!(number_in(&table(&useless)), None);
        }
        // Cut off or damaged anywhere: no number, and no crash.
        let whole = table(&number);
        for n in 0..whole.len() {
            let _ = number_in(&whole[..n]);
        }
        assert_eq!(number_in(&[1, 0, 0, 0]), None);
    }
}
