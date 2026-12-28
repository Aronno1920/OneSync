//! Puts every file of the folder `locales` into the program, so that a new language needs
//! nothing but its file.

use serde_json::Value;
use std::{env, fs, path::Path};

fn main() {
    let dir = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../locales");
    let dir = dir.canonicalize().expect("the folder \"locales\" is missing");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    let list: String = files
        .iter()
        .map(|p| {
            println!("cargo:rerun-if-changed={}", p.display());
            let shown = p.display().to_string();
            let texts: Value = serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap_or_else(|e| panic!("{shown}: {e}"));
            // The list of languages is needed at every start, all their texts are not.
            let name = |key: &str| texts[key].as_str().unwrap_or_else(|| panic!("{shown}: {key} is missing")).to_string();
            let code = p.file_stem().unwrap().to_str().unwrap();
            format!(
                "    File {{ code: {code:?}, name: {:?}, english: {:?}, texts: include_str!({shown:?}) }},\n",
                name("language.name"),
                name("language.english"),
            )
        })
        .collect();
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("locales.rs");
    fs::write(out, format!("const FILES: &[File] = &[\n{list}];\n")).unwrap();
}