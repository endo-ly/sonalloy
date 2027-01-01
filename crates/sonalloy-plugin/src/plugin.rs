use std::sync::Arc;

use nice_plug::prelude::*;
use nice_plug_egui::EguiEditor;

use crate::editor::{self, InstrumentEditor};
use crate::engine::{EVENT_CAPACITY, Engine};
use crate::loader::{InstrumentLoader, StreamFormat};
use crate::params::PluginParams;

const STEREO: NonZeroU32 = new_nonzero_u32(2);

/// Work deferred from the audio or GUI thread.
#[derive(Debug, Clone, Copy)]
pub(crate) enum BackgroundTask {
    /// Prepare the selected instrument.
    LoadInstrument,
    /// Destroy the instrument replaced by the last load.
    ReleaseInstrument,
}

/// The Sonalloy instrument as seen by a plugin host.
pub(crate) struct SonalloyPlugin {
    params: Arc<PluginParams>,
    loader: Arc<InstrumentLoader>,
    engine: Engine,
    /// Instrument revision for which the last load was requested.
    requested_revision: u64,
}

impl Default for SonalloyPlugin {
    fn default() -> Self {
        let params = Arc::new(PluginParams::default());
        Self {
            loader: Arc::new(InstrumentLoader::new(Arc::clone(&params))),
            params,
            engine: Engine::new(),
            requested_revision: 0,
        }
    }
}

impl SonalloyPlugin {
    /// Follow instrument changes made by the editor or by the host restoring state. Hosts may
    /// restore state without reactivating the plugin, so this is checked for every block.
    fn update_instrument(&mut self, context: &impl ProcessContext<Self>) {
        let revision = self.params.instrument.revision();
        if revision != self.requested_revision {
            self.requested_revision = revision;
            context.execute_background(BackgroundTask::LoadInstrument);
        }
        if self.engine.exchange(&self.loader) {
            context.set_latency_samples(latency_samples(&self.engine));
            context.execute_background(BackgroundTask::ReleaseInstrument);
        }
    }
}

impl Plugin for SonalloyPlugin {
    const NAME: &'static str = "Sonalloy";
    const VENDOR: &'static str = "endo-ly";
    const URL: &'static str = env!("CARGO_PKG_REPOSITORY");
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    // No audio inputs: nice-plug 0.4.2 reads past the end of the bus list when a VST3 host disables
    // an auxiliary input.
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: None,
        main_output_channels: Some(STEREO),
        ..AudioIOLayout::const_default()
    }];
    const MIDI_INPUT: MidiConfig = MidiConfig::MidiCCs;
    const SAMPLE_ACCURATE_AUTOMATION: bool = true;
    const INPUT_EVENT_CAPACITY: usize = EVENT_CAPACITY;

    type Editor = EguiEditor<InstrumentEditor>;
    type SysExMessage = ();
    type BackgroundTask = BackgroundTask;

    fn task_executor(&mut self) -> TaskExecutor<Self> {
        let loader = Arc::clone(&self.loader);
        Box::new(move |task| match task {
            BackgroundTask::LoadInstrument => loader.load(),
            BackgroundTask::ReleaseInstrument => loader.release_retired(),
        })
    }

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, executor: AsyncExecutor<Self>) -> Option<Self::Editor> {
        editor::create(Arc::clone(&self.params), Arc::clone(&self.loader), executor)
    }

    fn activate(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        context: &mut impl ActivateContext<Self>,
    ) -> bool {
        let format = StreamFormat {
            sample_rate: f64::from(buffer_config.sample_rate),
            max_block_size: buffer_config.max_buffer_size as usize,
        };
        self.engine.prepare(format);
        self.loader.set_format(format);
        self.requested_revision = self.params.instrument.revision();
        // Loading synchronously makes offline rendering start with the instrument in place.
        context.execute(BackgroundTask::LoadInstrument);
        self.engine.exchange(&self.loader);
        context.set_latency_samples(latency_samples(&self.engine));
        true
    }

    fn reset(&mut self) {
        if let Err(error) = self.engine.reset() {
            self.loader.record_fault(error);
        }
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        self.update_instrument(context);

        let frames = buffer.samples();
        let [left, right] = buffer.as_slice() else {
            return ProcessStatus::Error("stereo output is required");
        };
        if frames > 0 {
            let macros = self.params.macros.iter().map(|slot| slot.value.value());
            self.engine.begin_block(macros);
            while let Some(event) = context.next_event() {
                self.engine.push_event(&event, frames);
            }
            if let Err(error) = self.engine.render(context.transport(), left, right) {
                self.loader.record_fault(error);
            }
        }
        // Delays and reverbs can be silent between echoes, so the host must not suspend processing
        // based on the current output level.
        ProcessStatus::KeepAlive
    }
}

fn latency_samples(engine: &Engine) -> u32 {
    u32::try_from(engine.latency_frames()).unwrap_or(u32::MAX)
}

impl ClapPlugin for SonalloyPlugin {
    // Projects find the plugin by this ID, so it must never change.
    const CLAP_ID: &'static str = "io.github.endo-ly.sonalloy";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("Hybrid synthesizer defined in JSON");
    const CLAP_MANUAL_URL: Option<&'static str> = Some(concat!(
        env!("CARGO_PKG_REPOSITORY"),
        "/blob/main/docs/plugin.md"
    ));
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::Instrument,
        ClapFeature::Synthesizer,
        ClapFeature::Stereo,
    ];
}

impl Vst3Plugin for SonalloyPlugin {
    // Projects find the plugin by this ID, so it must never change.
    const VST3_CLASS_ID: [u8; 16] = *b"SonalloyInstrum1";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[
        Vst3SubCategory::Instrument,
        Vst3SubCategory::Synth,
        Vst3SubCategory::Stereo,
    ];
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::path::PathBuf;

    use nice_plug::context::process::SendEventError;
    use nice_plug::midi::{Channel, Key, VoiceID};
    use serde_json::{Value, json};
    use sonalloy_schema::diagnostics::{DiagnosticCode, DiagnosticSeverity};

    use super::*;
    use crate::params::InstrumentSource;

    const BLOCK_SIZE: usize = 256;
    const SAMPLE_RATE: f32 = 48_000.0;

    /// Minimal host that drives the plugin callbacks and runs background tasks on request.
    struct TestHost {
        plugin: SonalloyPlugin,
        context: HostContext,
    }

    struct HostContext {
        execute: TaskExecutor<SonalloyPlugin>,
        background: RefCell<Vec<BackgroundTask>>,
        latency: Cell<u32>,
        events: VecDeque<NoteEvent<()>>,
        transport: Transport,
    }

    impl ActivateContext<SonalloyPlugin> for HostContext {
        fn plugin_api(&self) -> PluginApi {
            PluginApi::Clap
        }

        fn execute(&self, task: BackgroundTask) {
            (self.execute)(task);
        }

        fn set_latency_samples(&self, samples: u32) {
            self.latency.set(samples);
        }

        fn set_current_voice_capacity(&self, _capacity: u32) {}
    }

    impl ProcessContext<SonalloyPlugin> for HostContext {
        fn plugin_api(&self) -> PluginApi {
            PluginApi::Clap
        }

        fn execute_background(&self, task: BackgroundTask) {
            self.background.borrow_mut().push(task);
        }

        fn execute_gui(&self, _task: BackgroundTask) {}

        fn transport(&self) -> &Transport {
            &self.transport
        }

        fn next_event(&mut self) -> Option<NoteEvent<()>> {
            self.events.pop_front()
        }

        fn try_send_event(
            &mut self,
            event: NoteEvent<()>,
        ) -> Result<(), (NoteEvent<()>, SendEventError)> {
            Err((event, SendEventError::NoOutputBuffer))
        }

        fn set_latency_samples(&self, samples: u32) {
            self.latency.set(samples);
        }

        fn request_restart(&self) {}

        fn set_current_voice_capacity(&self, _capacity: u32) {}
    }

    impl TestHost {
        fn new() -> Self {
            let mut plugin = SonalloyPlugin::default();
            let execute = plugin.task_executor();
            Self {
                plugin,
                context: HostContext {
                    execute,
                    background: RefCell::default(),
                    latency: Cell::new(0),
                    events: VecDeque::new(),
                    transport: Transport::new(SAMPLE_RATE),
                },
            }
        }

        fn activate(&mut self) {
            self.activate_with_block_size(BLOCK_SIZE);
        }

        fn activate_with_block_size(&mut self, block_size: usize) {
            let config = BufferConfig {
                sample_rate: SAMPLE_RATE,
                min_buffer_size: None,
                max_buffer_size: u32::try_from(block_size).expect("block size fits"),
                process_mode: ProcessMode::Realtime,
            };
            let layout = SonalloyPlugin::AUDIO_IO_LAYOUTS[0];
            assert!(self.plugin.activate(&layout, &config, &mut self.context));
            self.plugin.reset();
        }

        fn select(&self, definition: &Value) {
            self.plugin.params.instrument.select(InstrumentSource {
                path: None,
                definition: definition.to_string(),
            });
        }

        fn press_key(&mut self) {
            self.context.events.push_back(NoteEvent::NoteOn {
                timing: 0,
                voice_id: VoiceID::Wildcard,
                channel: Channel::Number(0),
                key: Key::MIDDLE_C,
                velocity: 1.0,
            });
        }

        fn run_background_tasks(&self) {
            for task in self.context.background.take() {
                (self.context.execute)(task);
            }
        }

        /// Process several blocks and return the output energy.
        fn render_energy(&mut self) -> f32 {
            (0..16).map(|_| self.process_block()).sum()
        }

        fn process_block(&mut self) -> f32 {
            let mut output = [[1.0_f32; BLOCK_SIZE]; 2];
            {
                let mut main = Buffer::default();
                // SAFETY: The buffer only lives inside this scope, and every slice has
                // `BLOCK_SIZE` samples.
                unsafe {
                    main.set_slices(BLOCK_SIZE, |slices| {
                        slices.extend(output.iter_mut().map(<[f32; BLOCK_SIZE]>::as_mut_slice));
                    });
                }
                let mut aux = AuxiliaryBuffers {
                    inputs: &mut [],
                    outputs: &mut [],
                };
                let status = self.plugin.process(&mut main, &mut aux, &mut self.context);
                assert_eq!(status, ProcessStatus::KeepAlive);
            }
            output.iter().flatten().map(|sample| sample * sample).sum()
        }
    }

    fn fixture(name: &str) -> Value {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata/instruments")
            .join(name);
        let text = std::fs::read_to_string(path).expect("fixture reads");
        serde_json::from_str(&text).expect("fixture parses")
    }

    /// A synth whose limiter reports 240 frames of latency at `SAMPLE_RATE`.
    fn lookahead_synth() -> Value {
        let mut definition = fixture("basic-poly-synth.json");
        definition["global_processors"] = json!([{
            "type": "limiter",
            "id": "limit",
            "ceiling_db": -1.0,
            "release_ms": 50.0,
            "input_gain_db": 0.0,
            "true_peak": false,
            "lookahead_ms": 5.0,
        }]);
        definition
    }

    #[test]
    fn new_instance_plays_notes_with_the_default_sound() {
        let mut host = TestHost::new();
        host.activate();

        let idle = host.render_energy();
        host.press_key();
        let playing = host.render_energy();

        assert!(idle.abs() < f32::EPSILON);
        assert!(playing > 1.0);
    }

    #[test]
    fn instrument_restored_during_processing_loads_in_the_background() {
        let mut host = TestHost::new();
        host.activate();
        assert!(host.render_energy().abs() < f32::EPSILON);

        host.select(&lookahead_synth());
        host.process_block();
        host.run_background_tasks();
        host.press_key();

        assert!(host.render_energy() > 1.0);
        assert_eq!(host.context.latency.get(), 240);
    }

    #[test]
    fn reactivation_does_not_play_an_instrument_prepared_for_the_previous_stream() {
        let mut host = TestHost::new();
        host.activate();
        host.select(&lookahead_synth());
        host.process_block();
        host.run_background_tasks();

        host.activate_with_block_size(0);

        assert_eq!(host.context.latency.get(), 0);
    }

    #[test]
    fn failed_load_reports_diagnostics_and_keeps_the_playing_instrument() {
        let mut host = TestHost::new();
        host.select(&fixture("basic-poly-synth.json"));
        host.activate();

        host.select(&json!({ "schema_version": 7 }));
        host.process_block();
        host.run_background_tasks();
        host.press_key();

        assert!(host.render_energy() > 1.0);
        let report = host.plugin.loader.report();
        assert_eq!(
            report.diagnostics[0].code,
            DiagnosticCode::RequiredFieldMissing
        );
    }

    #[test]
    fn host_macro_drives_the_instrument_macro_at_the_same_position() {
        let mut definition = fixture("basic-poly-synth.json");
        definition["macros"] = json!([
            { "id": "unused", "name": "Unused", "default": 0.0 },
            { "id": "level", "name": "Level", "default": 1.0 },
        ]);
        definition["modulation"]["routes"] = json!([{
            "source": "macro.level",
            "target": "layer.body.gain",
            "depth": { "value": 12.0, "unit": "decibels" },
            "curve": "linear",
        }]);
        let energy = |position: usize| {
            let mut host = TestHost::new();
            host.select(&definition);
            let parameter = &host.plugin.params.macros[position].value;
            // SAFETY: The parameter belongs to `host.plugin`, which outlives this call.
            unsafe { parameter.as_ptr()._internal_set_normalized_value(1.0) };
            host.activate();
            host.press_key();
            host.render_energy()
        };

        let unrelated = energy(0);
        let routed = energy(1);

        assert!(routed > unrelated * 8.0);
    }

    #[test]
    fn instrument_using_external_audio_plays_with_a_warning() {
        let mut host = TestHost::new();
        host.select(&fixture("sidechain-ducking.json"));
        host.activate();
        host.press_key();

        assert!(host.render_energy() > 1.0);
        let report = host.plugin.loader.report();
        assert_eq!(report.diagnostics[0].severity, DiagnosticSeverity::Warning);
    }
}
