use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use egui::{
    self, Button, CentralPanel, CollapsingHeader, Color32, FontData, FontDefinitions, FontTweak,
    Grid, Panel, RichText, ScrollArea, Slider, Ui,
};
use nice_plug::context::gui::GuiContext;
use nice_plug::editor::dpi::LogicalSize;
use nice_plug::prelude::{AsyncExecutor, Param, ParamSetter};
use nice_plug_egui::baseview::HandlerError;
use nice_plug_egui::{
    EguiEditor, EguiEditorState, EguiNiceSettings, Frame, NiceEguiApp, RepaintNotifier,
    create_egui_editor,
};
use rfd::{AsyncFileDialog, FileHandle};
use sonalloy_schema::definition::{InstrumentDefinition, MAX_MACROS};
use sonalloy_schema::diagnostics::{Diagnostic, DiagnosticSeverity};

use crate::loader::InstrumentLoader;
use crate::params::{InstrumentSource, PluginParams, macro_defaults};
use crate::plugin::{BackgroundTask, SonalloyPlugin};
use crate::presets::PRESETS;

const WINDOW_SIZE: LogicalSize<f32> = LogicalSize::new(720.0, 480.0);
const BROWSER_WIDTH: f32 = 250.0;
/// Interval at which background loading and the file dialog are checked while the editor is open.
const REFRESH_INTERVAL: Duration = Duration::from_millis(100);

/// A system font for Japanese text, which the embedded font does not cover.
struct FallbackFont {
    path: &'static str,
    /// Half the font's line gap relative to its size. Glyphs are centered including the gap, which
    /// would otherwise place them above the baseline.
    y_offset_factor: f32,
}

/// The first installed font is used.
const FALLBACK_FONTS: &[FallbackFont] = &[
    FallbackFont {
        path: "C:/Windows/Fonts/meiryo.ttc",
        y_offset_factor: 0.0,
    },
    FallbackFont {
        path: "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
        y_offset_factor: 0.25,
    },
    FallbackFont {
        path: "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        y_offset_factor: 0.0,
    },
    FallbackFont {
        path: "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        y_offset_factor: 0.0,
    },
    FallbackFont {
        path: "/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Regular.ttc",
        y_offset_factor: 0.0,
    },
];

type PendingDialog = Pin<Box<dyn Future<Output = Option<FileHandle>> + Send>>;

/// The selected sound, parsed for display.
struct SelectedSound {
    revision: u64,
    source: InstrumentSource,
    /// `None` when a project contains a definition this version cannot read.
    definition: Option<InstrumentDefinition>,
}

/// A macro value sent to the host. Hosts that suspend silent tracks apply it only once processing
/// resumes, so the editor shows it until then.
#[derive(Clone, Copy)]
struct SentMacro {
    value: f32,
    /// Value that was in effect when this one was sent.
    replaced: f32,
}

/// Lets the user choose a sound, adjust its macros, and read diagnostics.
pub(crate) struct InstrumentEditor {
    params: Arc<PluginParams>,
    loader: Arc<InstrumentLoader>,
    executor: AsyncExecutor<SonalloyPlugin>,
    gui_context: Option<GuiContext>,
    dialog: Option<PendingDialog>,
    selected: Option<Arc<SelectedSound>>,
    sent_macros: [Option<SentMacro>; MAX_MACROS],
    /// Problems that prevented the last chosen file from being selected.
    rejected: Vec<Diagnostic>,
}

pub(crate) fn create(
    params: Arc<PluginParams>,
    loader: Arc<InstrumentLoader>,
    executor: AsyncExecutor<SonalloyPlugin>,
) -> Option<EguiEditor<InstrumentEditor>> {
    create_egui_editor(
        EguiEditorState::from_size(WINDOW_SIZE, 1.0),
        RepaintNotifier::new(),
        EguiNiceSettings::new(),
        InstrumentEditor {
            params,
            loader,
            executor,
            gui_context: None,
            dialog: None,
            selected: None,
            sent_macros: [None; MAX_MACROS],
            rejected: Vec::new(),
        },
    )
}

impl NiceEguiApp for InstrumentEditor {
    fn build(
        &mut self,
        egui_ctx: egui::Context,
        gui_context: GuiContext,
        _frame: &mut Frame,
    ) -> Result<(), HandlerError> {
        if let Some(fonts) = fonts_with_fallback() {
            egui_ctx.set_fonts(fonts);
        }
        self.gui_context = Some(gui_context);
        Ok(())
    }

    fn editor_closed(&mut self) {
        self.gui_context = None;
        self.dialog = None;
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut Frame) {
        let Some(gui_context) = self.gui_context.clone() else {
            return;
        };
        let setter = gui_context.param_setter();
        if let Some(path) = self.poll_dialog() {
            self.select(InstrumentSource::read(&path), &setter);
        }
        Panel::left("browser")
            .resizable(false)
            .exact_size(BROWSER_WIDTH)
            .show(ui, |ui| self.show_browser(ui, &setter));
        CentralPanel::default().show(ui, |ui| self.show_sound(ui, &setter));
        ui.ctx().request_repaint_after(REFRESH_INTERVAL);
    }
}

impl InstrumentEditor {
    fn show_browser(&mut self, ui: &mut Ui, setter: &ParamSetter) {
        ui.add_space(6.0);
        ui.heading("Sonalloy");
        ui.weak("Choose a sound");
        ui.separator();
        Panel::bottom("open file").show(ui, |ui| {
            ui.add_space(6.0);
            let open = ui
                .add_enabled(self.dialog.is_none(), Button::new("Open instrument file…"))
                .on_hover_text("Play an instrument definition (.json) made with Sonalloy");
            if open.clicked() {
                self.dialog = Some(open_dialog(self.sound().source.path.as_deref()));
            }
            ui.add_space(6.0);
        });
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let sound = self.sound();
            let source = &sound.source;
            for presets in PRESETS.chunk_by(|left, right| left.category == right.category) {
                let current = presets.iter().position(|preset| {
                    source.path.is_none() && source.definition == preset.definition
                });
                let chosen = CollapsingHeader::new(presets[0].category)
                    .default_open(current.is_some())
                    .show(ui, |ui| {
                        let mut chosen = None;
                        for (index, preset) in presets.iter().enumerate() {
                            if ui
                                .selectable_label(current == Some(index), preset.name)
                                .clicked()
                            {
                                chosen = Some(preset);
                            }
                        }
                        chosen
                    });
                if let Some(preset) = chosen.body_returned.flatten() {
                    self.select(InstrumentSource::from_preset(preset), setter);
                }
            }
        });
    }

    fn show_sound(&mut self, ui: &mut Ui, setter: &ParamSetter) {
        let report = self.loader.report();
        let sound = self.sound();
        ui.horizontal(|ui| {
            if let Some(definition) = &sound.definition {
                ui.heading(&definition.metadata.name);
            }
            if report.loading {
                ui.spinner();
            }
        });
        if let Some(path) = &sound.source.path {
            ui.horizontal(|ui| {
                if ui
                    .button("Reload")
                    .on_hover_text("Read the file again after editing it")
                    .clicked()
                {
                    self.select(InstrumentSource::read(path), setter);
                }
                ui.label(RichText::new(path.to_string_lossy()).small().weak());
            });
        }
        ui.separator();
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if !self.rejected.is_empty() {
                ui.strong("The file could not be opened. The current sound is unchanged.");
            }
            for diagnostic in self.rejected.iter().chain(&report.diagnostics) {
                show_diagnostic(ui, diagnostic);
            }
            if let Some(definition) = &sound.definition {
                if let Some(description) = &definition.metadata.description {
                    ui.label(description);
                }
                self.show_macros(ui, definition, setter);
            }
            ui.add_space(12.0);
            ui.weak("Play with a MIDI keyboard or MIDI notes on this track.");
        });
    }

    fn show_macros(
        &mut self,
        ui: &mut Ui,
        definition: &InstrumentDefinition,
        setter: &ParamSetter,
    ) {
        if definition.macros.is_empty() {
            return;
        }
        let params = Arc::clone(&self.params);
        ui.add_space(12.0);
        ui.strong("Controls");
        Grid::new("macros").num_columns(3).show(ui, |ui| {
            for (index, definition) in definition.macros.iter().enumerate() {
                let param = &params.macros[index].value;
                let mut value = self.macro_value(index);
                ui.label(&definition.name);
                let slider = ui.add(Slider::new(&mut value, 0.0..=1.0).fixed_decimals(2));
                // Typing a value changes it without a drag.
                let typed = slider.changed() && !slider.dragged() && !slider.drag_stopped();
                if slider.drag_started() || typed {
                    setter.begin_set_parameter(param);
                }
                if slider.changed() {
                    self.send_macro(index, value, setter);
                }
                if slider.drag_stopped() || typed {
                    setter.end_set_parameter(param);
                }
                ui.weak(param.name())
                    .on_hover_text("Parameter name for automation in your DAW");
                ui.end_row();
            }
        });
    }

    /// Value to display for a macro: the one last sent until the host applies a change.
    fn macro_value(&mut self, index: usize) -> f32 {
        let applied = self.params.macros[index].value.value();
        let sent = &mut self.sent_macros[index];
        *sent = sent.filter(|sent| sent.replaced.to_bits() == applied.to_bits());
        sent.map_or(applied, |sent| sent.value)
    }

    fn send_macro(&mut self, index: usize, value: f32, setter: &ParamSetter) {
        let param = &self.params.macros[index].value;
        self.sent_macros[index] = Some(SentMacro {
            value,
            replaced: param.value(),
        });
        setter.set_parameter(param, value);
    }

    /// Return the selected sound, parsing it again only after the selection changed.
    fn sound(&mut self) -> Arc<SelectedSound> {
        let revision = self.params.instrument.revision();
        if let Some(selected) = &self.selected
            && selected.revision == revision
        {
            return Arc::clone(selected);
        }
        let (revision, source) = self.params.instrument.snapshot();
        let selected = Arc::new(SelectedSound {
            revision,
            definition: InstrumentDefinition::from_json(&source.definition).ok(),
            source,
        });
        self.selected = Some(Arc::clone(&selected));
        selected
    }

    /// Return the chosen path once the dialog closes. The file dialog drives itself, so polling it
    /// from the repaint loop is sufficient.
    fn poll_dialog(&mut self) -> Option<PathBuf> {
        let dialog = self.dialog.as_mut()?;
        let Poll::Ready(file) = dialog
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        else {
            return None;
        };
        self.dialog = None;
        file.map(|file| file.path().to_path_buf())
    }

    /// Play a valid instrument. An invalid one leaves the current instrument in place.
    fn select(
        &mut self,
        instrument: Result<(InstrumentSource, InstrumentDefinition), Vec<Diagnostic>>,
        setter: &ParamSetter,
    ) {
        match instrument {
            Ok((source, definition)) => {
                self.rejected.clear();
                let params = Arc::clone(&self.params);
                let defaults = macro_defaults(&definition);
                for (index, (slot, default)) in params.macros.iter().zip(defaults).enumerate() {
                    // Each gesture becomes a host undo step, so unchanged slots are left alone.
                    if self.macro_value(index).to_bits() == default.to_bits() {
                        continue;
                    }
                    setter.begin_set_parameter(&slot.value);
                    self.send_macro(index, default, setter);
                    setter.end_set_parameter(&slot.value);
                }
                self.params.instrument.select(source);
                self.executor
                    .execute_background(BackgroundTask::LoadInstrument);
            }
            Err(diagnostics) => self.rejected = diagnostics,
        }
    }
}

fn fonts_with_fallback() -> Option<FontDefinitions> {
    let (font, bytes) = FALLBACK_FONTS
        .iter()
        .find_map(|font| Some((font, std::fs::read(font.path).ok()?)))?;
    let data = FontData::from_owned(bytes).tweak(FontTweak {
        y_offset_factor: font.y_offset_factor,
        ..FontTweak::default()
    });
    let mut fonts = FontDefinitions::default();
    fonts
        .font_data
        .insert("fallback".to_owned(), Arc::new(data));
    for family in fonts.families.values_mut() {
        family.push("fallback".to_owned());
    }
    Some(fonts)
}

fn open_dialog(selected: Option<&Path>) -> PendingDialog {
    let mut dialog = AsyncFileDialog::new()
        .set_title("Open Sonalloy instrument")
        .add_filter("Instrument definition", &["json"]);
    if let Some(directory) = selected.and_then(Path::parent) {
        dialog = dialog.set_directory(directory);
    }
    Box::pin(dialog.pick_file())
}

fn show_diagnostic(ui: &mut Ui, diagnostic: &Diagnostic) {
    let color = match diagnostic.severity {
        DiagnosticSeverity::Error => Color32::LIGHT_RED,
        DiagnosticSeverity::Warning => Color32::YELLOW,
        DiagnosticSeverity::Info => Color32::LIGHT_GRAY,
    };
    let location = diagnostic
        .path
        .as_ref()
        .map_or_else(String::new, |path| format!("{path}: "));
    let detail = diagnostic
        .detail
        .as_ref()
        .map_or_else(String::new, |detail| format!(" ({detail})"));
    ui.colored_label(color, format!("{location}{}{detail}", diagnostic.message));
}
