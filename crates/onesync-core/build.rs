//! Puts every file of the folder `locales` into the program, so that a new language needs
//! nothing but its file.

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
            let code = p.file_stem().unwrap().to_str().unwrap();
            format!("    ({code:?}, include_str!({:?})),\n", p.display().to_string())
        })
        .collect();
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("locales.rs");
    fs::write(out, format!("const FILES: &[(&str, &str)] = &[\n{list}];\n")).unwrap();
}
