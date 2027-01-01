use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use egui::{self, Color32, FontData, FontDefinitions, RichText, ScrollArea, Ui};
use nice_plug::context::gui::GuiContext;
use nice_plug::editor::dpi::LogicalSize;
use nice_plug::prelude::{AsyncExecutor, ParamSetter};
use nice_plug_egui::baseview::HandlerError;
use nice_plug_egui::widgets::ParamSlider;
use nice_plug_egui::{
    EguiEditor, EguiEditorState, EguiNiceSettings, Frame, NiceEguiApp, RepaintNotifier,
    create_egui_editor,
};
use rfd::{AsyncFileDialog, FileHandle};
use sonalloy_runtime::ir::CompiledInstrument;
use sonalloy_schema::definition::InstrumentDefinition;
use sonalloy_schema::diagnostics::{Diagnostic, DiagnosticSeverity};

use crate::loader::InstrumentLoader;
use crate::params::{InstrumentSource, PluginParams};
use crate::plugin::{BackgroundTask, SonalloyPlugin};

const WINDOW_SIZE: LogicalSize<f32> = LogicalSize::new(480.0, 420.0);
/// Interval at which background loading and the file dialog are checked while the editor is open.
const REFRESH_INTERVAL: Duration = Duration::from_millis(100);

/// System fonts covering Japanese instrument names, paths, and OS error messages, which the embedded
/// font does not. The first installed font is used.
const FALLBACK_FONTS: &[&str] = &[
    "C:/Windows/Fonts/YuGothM.ttc",
    "C:/Windows/Fonts/meiryo.ttc",
    "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Regular.ttc",
];

type PendingDialog = Pin<Box<dyn Future<Output = Option<FileHandle>> + Send>>;

/// Lets the user choose an instrument, adjust its macros, and read diagnostics.
pub struct InstrumentEditor {
    params: Arc<PluginParams>,
    loader: Arc<InstrumentLoader>,
    executor: AsyncExecutor<SonalloyPlugin>,
    gui_context: Option<GuiContext>,
    dialog: Option<PendingDialog>,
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
            self.select_file(&path, &setter);
        }

        let selected = self.params.instrument.path();
        let report = self.loader.report();
        egui::Frame::central_panel(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Sonalloy");
                if ui
                    .add_enabled(self.dialog.is_none(), egui::Button::new("Open…"))
                    .clicked()
                {
                    self.dialog = Some(open_dialog(selected.as_deref()));
                }
                if let Some(path) = &selected
                    && ui.button("Reload").clicked()
                {
                    self.select_file(path, &setter);
                }
                if report.loading {
                    ui.spinner();
                }
            });
            if let Some(path) = &selected {
                ui.label(RichText::new(path.to_string_lossy()).small().weak());
            } else {
                ui.label("Open an instrument definition (JSON) to start playing.");
            }
            ui.separator();
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for diagnostic in self.rejected.iter().chain(&report.diagnostics) {
                    show_diagnostic(ui, diagnostic);
                }
                if let Some(instrument) = &report.instrument {
                    show_instrument(ui, instrument, &self.params, &setter);
                }
            });
        });
        ui.ctx().request_repaint_after(REFRESH_INTERVAL);
    }
}

impl InstrumentEditor {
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

    /// Select a valid definition file. An invalid file leaves the current instrument in place.
    fn select_file(&mut self, path: &Path, setter: &ParamSetter) {
        match InstrumentSource::read(path) {
            Ok((source, definition)) => {
                self.rejected.clear();
                self.set_macro_defaults(&definition, setter);
                self.params.instrument.select(Some(source));
                self.executor
                    .execute_background(BackgroundTask::LoadInstrument);
            }
            Err(diagnostics) => self.rejected = diagnostics,
        }
    }

    fn set_macro_defaults(&self, definition: &InstrumentDefinition, setter: &ParamSetter) {
        let defaults = definition
            .macros
            .iter()
            .map(|definition| definition.default)
            .chain(std::iter::repeat(0.0));
        for (slot, default) in self.params.macros.iter().zip(defaults) {
            setter.begin_set_parameter(&slot.value);
            setter.set_parameter(&slot.value, default);
            setter.end_set_parameter(&slot.value);
        }
    }
}

fn fonts_with_fallback() -> Option<FontDefinitions> {
    let data = FALLBACK_FONTS
        .iter()
        .find_map(|path| std::fs::read(path).ok())?;
    let mut fonts = FontDefinitions::default();
    fonts
        .font_data
        .insert("fallback".to_owned(), Arc::new(FontData::from_owned(data)));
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

fn show_instrument(
    ui: &mut Ui,
    instrument: &CompiledInstrument,
    params: &PluginParams,
    setter: &ParamSetter,
) {
    ui.strong(&instrument.metadata.name);
    if instrument.macro_definitions.is_empty() {
        ui.weak("This instrument has no macros.");
    }
    egui::Grid::new("macros").num_columns(2).show(ui, |ui| {
        for (definition, slot) in instrument.macro_definitions.iter().zip(&params.macros) {
            ui.label(&definition.name);
            ui.add(ParamSlider::for_param(&slot.value, setter));
            ui.end_row();
        }
    });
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
