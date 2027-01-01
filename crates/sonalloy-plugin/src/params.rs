use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use nice_plug::formatters::v2s_f32_rounded;
use nice_plug::params::persist::PersistentField;
use nice_plug::prelude::{FloatParam, FloatRange, Params};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use sonalloy_schema::definition::{InstrumentDefinition, MAX_MACROS};
use sonalloy_schema::diagnostics::{Diagnostic, DiagnosticCode, DiagnosticSeverity};

use crate::presets::{Preset, default_preset};

/// State saved by the DAW. Parameter and field identifiers are a compatibility contract with
/// existing projects: renaming one disconnects saved sounds or automation.
#[derive(Params)]
pub(crate) struct PluginParams {
    #[persist = "instrument"]
    pub(crate) instrument: InstrumentSlot,
    #[nested(array)]
    pub(crate) macros: [MacroParam; MAX_MACROS],
}

/// One automatable host parameter bound to the instrument macro at the same position.
#[derive(Params)]
pub(crate) struct MacroParam {
    #[id = "macro"]
    pub(crate) value: FloatParam,
}

impl Default for PluginParams {
    fn default() -> Self {
        let (source, definition) = InstrumentSource::from_preset(default_preset())
            .expect("the default preset is a valid definition");
        let defaults = macro_defaults(&definition);
        Self {
            instrument: InstrumentSlot::new(source),
            macros: std::array::from_fn(|index| MacroParam {
                value: FloatParam::new(
                    format!("Macro {}", index + 1),
                    defaults[index],
                    FloatRange::Linear { min: 0.0, max: 1.0 },
                )
                .with_value_to_string(v2s_f32_rounded(3)),
            }),
        }
    }
}

/// Initial value of every macro slot. Slots the instrument does not use are zero.
pub(crate) fn macro_defaults(definition: &InstrumentDefinition) -> [f32; MAX_MACROS] {
    let mut defaults = [0.0; MAX_MACROS];
    for (default, definition) in defaults.iter_mut().zip(&definition.macros) {
        *default = definition.default;
    }
    defaults
}

/// An instrument definition embedded in the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InstrumentSource {
    /// File the definition was read from, used to resolve its assets. Built-in sounds have none.
    pub(crate) path: Option<PathBuf>,
    pub(crate) definition: String,
}

impl InstrumentSource {
    pub(crate) fn from_preset(
        preset: &Preset,
    ) -> Result<(Self, InstrumentDefinition), Vec<Diagnostic>> {
        Self::parse(None, preset.definition.to_owned())
    }

    /// Read and validate a definition file.
    pub(crate) fn read(path: &Path) -> Result<(Self, InstrumentDefinition), Vec<Diagnostic>> {
        let text = std::fs::read_to_string(path).map_err(|error| {
            vec![
                Diagnostic::error(
                    DiagnosticCode::DefinitionError,
                    "could not read the instrument definition",
                )
                .with_path(path.to_string_lossy())
                .with_detail(error.to_string()),
            ]
        })?;
        Self::parse(Some(path.to_path_buf()), text)
    }

    fn parse(
        path: Option<PathBuf>,
        text: String,
    ) -> Result<(Self, InstrumentDefinition), Vec<Diagnostic>> {
        let definition =
            InstrumentDefinition::from_json(&text).map_err(|diagnostic| vec![diagnostic])?;
        let diagnostics = definition.validate();
        if diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
        {
            return Err(diagnostics);
        }
        let source = Self {
            path,
            definition: text,
        };
        Ok((source, definition))
    }

    /// Directory used to resolve relative asset paths.
    pub(crate) fn base_dir(&self) -> PathBuf {
        self.path
            .as_deref()
            .and_then(Path::parent)
            .map_or_else(PathBuf::new, Path::to_path_buf)
    }
}

/// The selected instrument and a revision that lets the audio thread detect replacements without
/// locking.
pub(crate) struct InstrumentSlot {
    source: RwLock<InstrumentSource>,
    revision: AtomicU64,
}

impl InstrumentSlot {
    fn new(source: InstrumentSource) -> Self {
        Self {
            source: RwLock::new(source),
            revision: AtomicU64::new(0),
        }
    }

    /// Select an instrument. Selecting identical text still advances the revision, because the
    /// assets it references may have changed.
    pub(crate) fn select(&self, source: InstrumentSource) {
        let mut current = self.source.write();
        *current = source;
        self.revision.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// Return the source together with the revision it belongs to.
    pub(crate) fn snapshot(&self) -> (u64, InstrumentSource) {
        let source = self.source.read();
        (self.revision(), source.clone())
    }
}

impl PersistentField<'_, InstrumentSource> for InstrumentSlot {
    /// Restore the source from a project. Hosts restore unchanged state while editing undo history,
    /// so identical sources keep the playing instrument.
    fn set(&self, source: InstrumentSource) {
        if *self.source.read() != source {
            self.select(source);
        }
    }

    fn map<F, R>(&self, function: F) -> R
    where
        F: Fn(&InstrumentSource) -> R,
    {
        function(&self.source.read())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_parameter_ids_are_stable() {
        let params = PluginParams::default();

        let ids: Vec<_> = params
            .param_map()
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();

        let expected: Vec<_> = (1..=16).map(|index| format!("macro_{index}")).collect();
        assert_eq!(ids, expected);
    }

    #[test]
    fn saved_instrument_restores_and_advances_the_revision_only_when_it_differs() {
        let source = InstrumentSource {
            path: Some(PathBuf::from("/instruments/lead.json")),
            definition: "{}".to_owned(),
        };
        let saved = PluginParams::default();
        saved.instrument.select(source.clone());
        let fields = saved.serialize_fields();
        let restored = PluginParams::default();

        restored.deserialize_fields(&fields);
        restored.deserialize_fields(&fields);

        assert_eq!(restored.instrument.snapshot(), (1, source));
    }
}
