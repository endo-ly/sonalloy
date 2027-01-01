use std::env;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Presets with this prefix in an asset path depend on files that are not embedded.
const ASSET_PREFIX: &str = "../../assets/";

/// Embed every self-contained preset definition, ordered by category and number.
fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let presets = manifest_dir
        .join("../../presets")
        .canonicalize()
        .expect("preset directory exists");

    let mut source = String::from("&[\n");
    for category in directories(&presets) {
        println!("cargo:rerun-if-changed={}", category.display());
        for preset in directories(&category) {
            let path = preset.join("definition.json");
            if path.is_file() {
                append_preset(&mut source, &path);
            }
        }
    }
    source.push_str("]\n");

    let output =
        PathBuf::from(env::var_os("OUT_DIR").expect("output directory")).join("presets.rs");
    fs::write(output, source).expect("generated presets are written");
}

fn directories(parent: &Path) -> Vec<PathBuf> {
    let mut directories: Vec<_> = fs::read_dir(parent)
        .expect("preset directory is readable")
        .map(|entry| entry.expect("preset directory entry is readable").path())
        .filter(|path| path.is_dir())
        .collect();
    directories.sort();
    directories
}

fn append_preset(source: &mut String, path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());
    let text = fs::read_to_string(path).expect("preset definition is readable");
    if text.contains(ASSET_PREFIX) {
        return;
    }
    let definition: Value = serde_json::from_str(&text).expect("preset definition is valid JSON");
    let field = |name: &str| {
        definition["metadata"][name]
            .as_str()
            .unwrap_or_else(|| panic!("{} has no metadata.{name}", path.display()))
    };
    writeln!(
        source,
        "Preset {{ category: {:?}, name: {:?}, definition: include_str!({:?}) }},",
        field("category"),
        field("name"),
        path.display().to_string(),
    )
    .expect("writing to a string succeeds");
}
