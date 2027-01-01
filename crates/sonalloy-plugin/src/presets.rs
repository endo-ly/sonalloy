/// A built-in sound that needs no files outside the plugin.
pub(crate) struct Preset {
    pub(crate) category: &'static str,
    pub(crate) name: &'static str,
    pub(crate) definition: &'static str,
}

/// Built-in sounds grouped by category.
pub(crate) const PRESETS: &[Preset] = include!(concat!(env!("OUT_DIR"), "/presets.rs"));

const DEFAULT_PRESET: &str = "FM Electric Piano";

/// The sound a new plugin instance plays.
pub(crate) fn default_preset() -> &'static Preset {
    PRESETS
        .iter()
        .find(|preset| preset.name == DEFAULT_PRESET)
        .expect("the default preset is built in")
}
