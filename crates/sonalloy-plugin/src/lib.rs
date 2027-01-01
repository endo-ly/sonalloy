//! CLAP and VST3 instrument plugin for Sonalloy.
//!
//! The plugin adapts a DAW to the same compile and process contracts used by the other Sonalloy
//! frontends. Responsibilities are split by thread:
//!
//! - `params` holds the state saved in the DAW project: the instrument source and the macros.
//! - `loader` compiles instruments on the control side and hands them to the audio thread.
//! - `engine` owns the active runtime on the audio thread, and `events` translates host notes.
//! - `presets` embeds the built-in sounds.
//! - `editor` lets the user choose an instrument and shows diagnostics.
//! - `plugin` connects these parts to the host callbacks.

mod editor;
mod engine;
mod events;
mod loader;
mod params;
mod plugin;
mod presets;

use plugin::SonalloyPlugin;

nice_plug::nice_export_clap!(SonalloyPlugin);
nice_plug::nice_export_vst3!(SonalloyPlugin);
