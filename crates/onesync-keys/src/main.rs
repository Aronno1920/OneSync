//! Makes activation keys for OneSync Pro. For the developer only.
//!
//! Whoever has the private key can activate OneSync on any computer. It is therefore kept
//! outside the folder of the sources, and never shown.

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::Ed25519KeyPair;
use base64::{engine::general_purpose::STANDARD, Engine};
use onesync_core::config::DataDir;
use onesync_core::{activation, edition, i18n};
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const HELP: &str = "\
Makes activation keys for OneSync Pro.

  onesync-keys <Computer Hardware ID>   Shows the activation key for this computer.
  onesync-keys --this-computer          The same for the computer that it runs on.
  onesync-keys --new                    Makes the private key, once and for all.
  onesync-keys --public                 Shows the public key, which belongs into
                                        crates/onesync-core/src/activation.rs.
  --file <path>                         Uses another file for the private key.
  --free-edition <days> <data folder>   For tests: as if the free edition had been started
                                        that many days ago on this computer.
";

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> ExitCode {
    i18n::set_language("en");
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("onesync-keys: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut args: Vec<String>) -> Result<()> {
    let mut file = default_file();
    if let Some(n) = args.iter().position(|a| a == "--file") {
        file = args.get(n + 1).map(PathBuf::from).ok_or("--file needs a path")?;
        args.drain(n..n + 2);
    }
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--new"] => {
            make(&file)?;
            println!("Private key: {}", file.display());
            println!("Public key:  {}", public(&read(&file)?)?);
            println!("\nKeep a copy of the private key in a safe place, and give it to nobody.");
            println!("Without it, no more activation keys can be made for the versions that contain its public key.");
        }
        ["--public"] => println!("{}", public(&read(&file)?)?),
        ["--free-edition", days, folder] => {
            let file = DataDir(PathBuf::from(folder)).free_edition();
            fs::write(file, edition::started_before(days.parse()?))?;
        }
        ["--this-computer"] => println!("{}", key_for(&read(&file)?, activation::hardware_id())?),
        [id] if !id.starts_with('-') => println!("{}", key_for(&read(&file)?, id)?),
        _ => print!("{HELP}"),
    }
    Ok(())
}

fn default_file() -> PathBuf {
    let home = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
    PathBuf::from(home).join("OneSync-keys").join("private-key.txt")
}

fn make(file: &Path) -> Result<()> {
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "no random numbers available")?;
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    // Never replaces a key: all copies of OneSync that were given away depend on it.
    let mut f = OpenOptions::new().write(true).create_new(true).open(file).map_err(|e| format!("{}: {e}", file.display()))?;
    f.write_all(STANDARD.encode(key.as_ref()).as_bytes())?;
    f.sync_all()?;
    Ok(())
}

fn read(file: &Path) -> Result<Vec<u8>> {
    let text = fs::read_to_string(file).map_err(|e| format!("cannot read the private key {}: {e}", file.display()))?;
    Ok(STANDARD.decode(text.trim()).map_err(|_| format!("{} is damaged", file.display()))?)
}

fn public(private: &[u8]) -> Result<String> {
    activation::public_key(private).ok_or_else(|| "the private key is damaged".into())
}

fn key_for(private: &[u8], id: &str) -> Result<String> {
    let id = id.trim().to_uppercase();
    if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("\"{id}\" is not a Computer Hardware ID. It has 16 digits from 0 to 9 and A to F.").into());
    }
    let key = activation::issue(private, &id).ok_or("the private key is damaged")?;
    // A key that OneSync refuses must not reach a customer.
    activation::check(&key, &id).map_err(|_| "this private key does not belong to the public key in activation.rs")?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_private_key_is_made_once_and_never_replaced() {
        let folder = std::env::temp_dir().join(format!("onesync-keys-{}", std::process::id()));
        let file = folder.join("sub").join("private-key.txt");
        make(&file).unwrap();
        let first = read(&file).unwrap();
        assert_eq!(public(&first).unwrap().len(), 64);
        assert!(make(&file).is_err());
        assert_eq!(read(&file).unwrap(), first);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn only_usable_keys_are_shown() {
        let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let problem = |id: &str| key_for(key.as_ref(), id).unwrap_err().to_string();
        for id in ["", "123", "6E6B15BE9194EA4G", "6E6B15BE9194EA411"] {
            assert!(problem(id).contains("not a Computer Hardware ID"), "{id}");
        }
        // Not the private key that belongs to the program.
        assert!(problem(" 6e6b15be9194ea41 ").contains("does not belong"));
    }
}
