use std::env;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use sonalloy_schema::definition::InstrumentDefinition;

/// Embed every self-contained preset definition, ordered by category and number.
fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let presets = manifest_dir
        .join("../../presets")
        .canonicalize()
        .expect("preset directory exists");
    // A directory is scanned recursively, so this covers every preset file.
    println!("cargo:rerun-if-changed={}", presets.display());

    let mut source = String::from("&[\n");
    for category in directories(&presets) {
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
    let text = fs::read_to_string(path).expect("preset definition is readable");
    let mut definition = InstrumentDefinition::from_json(&text).unwrap_or_else(|error| {
        panic!("{} is not a definition: {}", path.display(), error.message)
    });
    // The plugin embeds only the definition, so presets that reference assets cannot play.
    if definition.try_for_each_asset_mut(|_, _| Err(())).is_err() {
        return;
    }
    let metadata = &definition.metadata;
    let category = metadata
        .category
        .as_deref()
        .unwrap_or_else(|| panic!("{} has no metadata.category", path.display()));
    writeln!(
        source,
        "Preset {{ category: {category:?}, name: {:?}, definition: include_str!({:?}) }},",
        metadata.name,
        path.display().to_string(),
    )
    .expect("writing to a string succeeds");
}
