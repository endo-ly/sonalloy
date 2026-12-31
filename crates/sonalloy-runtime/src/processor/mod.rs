mod bitcrusher;
mod chorus;
mod compressor;
mod convolution;
mod delay;
mod drive;
mod envelope_transfer;
mod eq;
mod filter;
mod flanger;
mod formant;
mod frequency_shifter;
mod gate;
mod ladder;
mod limiter;
mod modulation_fx;
mod phaser;
mod resonator;
mod reverb;
mod spectral_morph;
#[cfg(test)]
pub(crate) mod test_support;
mod transient_shaper;
mod vocoder;

use crate::external_audio::ExternalAudioBlock;
use crate::ir::{CompiledProcessor, CompiledProcessorKind, GeneratorOutputMode};
use crate::process::{ProcessError, ProcessSpec};

use super::modulation::ValueSpan;

pub(crate) use bitcrusher::BitcrusherRuntime;
pub(crate) use chorus::ChorusRuntime;
pub(crate) use compressor::CompressorRuntime;
pub(crate) use convolution::ConvolutionRuntime;
pub(crate) use delay::StereoDelayRuntime;
pub(crate) use drive::DriveRuntime;
pub(crate) use envelope_transfer::EnvelopeTransferRuntime;
pub(crate) use eq::{EqRuntime, EqSpans};
pub(crate) use filter::SvfProcessorRuntime;
pub(crate) use flanger::FlangerRuntime;
pub(crate) use formant::FormantProcessorRuntime;
pub(crate) use frequency_shifter::FrequencyShifterRuntime;
pub(crate) use gate::GateRuntime;
pub(crate) use ladder::LadderFilterRuntime;
pub use limiter::LimiterRuntime;
use modulation_fx::ModulationFxSpans;
pub(crate) use phaser::PhaserRuntime;
pub(crate) use resonator::ResonatorRuntime;
pub use reverb::ReverbRuntime;
pub(crate) use spectral_morph::SpectralMorphRuntime;
pub(crate) use transient_shaper::TransientShaperRuntime;
pub(crate) use vocoder::VocoderRuntime;

pub(crate) fn spectral_morph_runtime_buffer_bytes(alignment_frames: usize) -> usize {
    spectral_morph::SpectralMorphRuntime::runtime_buffer_bytes_for_alignment(alignment_frames)
}

/// Runtime values corresponding to one compiled processor in a chain.
#[derive(Clone, Copy)]
pub enum ProcessorTargetSpan {
    Filter {
        cutoff: ValueSpan,
        resonance: ValueSpan,
    },
    LadderFilter {
        cutoff: ValueSpan,
        resonance: ValueSpan,
        drive: ValueSpan,
    },
    Drive {
        amount: ValueSpan,
        mix: ValueSpan,
    },
    Eq {
        low_gain_db: ValueSpan,
        mid_gain_db: ValueSpan,
        high_gain_db: ValueSpan,
        low_q: ValueSpan,
        high_q: ValueSpan,
    },
    Formant {
        vowel_position: ValueSpan,
        formant_shift: ValueSpan,
        throat: ValueSpan,
        mix: ValueSpan,
    },
    Resonator {
        frequency_hz: ValueSpan,
        decay_seconds: ValueSpan,
        damping: ValueSpan,
        mix: ValueSpan,
    },
    Bitcrusher {
        bit_depth: ValueSpan,
        sample_rate_ratio: ValueSpan,
        mix: ValueSpan,
    },
    Chorus {
        rate_hz: ValueSpan,
        depth: ValueSpan,
        feedback: ValueSpan,
        width: ValueSpan,
        mix: ValueSpan,
    },
    Flanger {
        rate_hz: ValueSpan,
        depth: ValueSpan,
        feedback: ValueSpan,
        width: ValueSpan,
        mix: ValueSpan,
    },
    Phaser {
        rate_hz: ValueSpan,
        depth: ValueSpan,
        feedback: ValueSpan,
        width: ValueSpan,
        mix: ValueSpan,
    },
    FrequencyShifter {
        shift_hz: ValueSpan,
        mix: ValueSpan,
    },
    Delay {
        feedback: ValueSpan,
        mix: ValueSpan,
    },
    Reverb {
        decay: ValueSpan,
        damping: ValueSpan,
        width: ValueSpan,
        mix: ValueSpan,
    },
    Convolution {
        gain_db: ValueSpan,
        mix: ValueSpan,
    },
    Gate {
        threshold_db: ValueSpan,
        range_db: ValueSpan,
    },
    Vocoder {
        modulator_gain_db: ValueSpan,
        output_gain_db: ValueSpan,
        mix: ValueSpan,
    },
    EnvelopeTransfer {
        input_gain_db: ValueSpan,
        floor_db: ValueSpan,
        mix: ValueSpan,
    },
    SpectralMorph {
        morph: ValueSpan,
        output_gain_db: ValueSpan,
    },
    TransientShaper {
        attack: ValueSpan,
        sustain: ValueSpan,
        mix: ValueSpan,
    },
    Compressor {
        threshold_db: ValueSpan,
        ratio: ValueSpan,
        makeup_gain_db: ValueSpan,
        mix: ValueSpan,
    },
    Limiter {
        ceiling_db: ValueSpan,
        input_gain_db: ValueSpan,
    },
}

pub(crate) struct LayerProcessorChain {
    processors: Vec<LayerProcessorRuntime>,
}

enum LayerProcessorRuntime {
    Filter(SvfProcessorRuntime),
    LadderFilter(Box<LadderFilterRuntime>),
    Drive(Box<DriveRuntime>),
    Eq(Box<EqRuntime>),
    Formant(Box<FormantProcessorRuntime>),
    Resonator(ResonatorRuntime),
    Bitcrusher(BitcrusherRuntime),
}

impl LayerProcessorChain {
    pub(crate) fn new(
        processors: &[CompiledProcessor],
        spec: ProcessSpec,
        output_mode: GeneratorOutputMode,
    ) -> Result<Self, ProcessError> {
        let mut runtime = Vec::with_capacity(processors.len());
        for processor in processors {
            match &processor.processor {
                CompiledProcessorKind::Filter(value) => {
                    runtime.push(LayerProcessorRuntime::Filter(SvfProcessorRuntime::new(
                        spec.sample_rate,
                        value.mode,
                        output_mode,
                    )));
                }
                CompiledProcessorKind::LadderFilter(value) => {
                    runtime.push(LayerProcessorRuntime::LadderFilter(Box::new(
                        LadderFilterRuntime::new(value, spec, output_mode),
                    )));
                }
                CompiledProcessorKind::Drive(value) => {
                    runtime.push(LayerProcessorRuntime::Drive(Box::new(DriveRuntime::new(
                        value,
                        spec,
                        output_mode,
                    ))));
                }
                CompiledProcessorKind::Eq(value) => {
                    #[allow(clippy::cast_possible_truncation)]
                    let sample_rate = spec.sample_rate as f32;
                    runtime.push(LayerProcessorRuntime::Eq(Box::new(EqRuntime::new(
                        value,
                        sample_rate,
                        output_mode,
                    ))));
                }
                CompiledProcessorKind::Resonator(value) => {
                    runtime.push(LayerProcessorRuntime::Resonator(ResonatorRuntime::new(
                        value,
                        output_mode,
                    )));
                }
                CompiledProcessorKind::Formant(value) => {
                    #[allow(clippy::cast_possible_truncation)]
                    let sample_rate = spec.sample_rate as f32;
                    runtime.push(LayerProcessorRuntime::Formant(Box::new(
                        FormantProcessorRuntime::new(&value.profiles, sample_rate, value.topology)?,
                    )));
                }
                CompiledProcessorKind::Bitcrusher(value) => {
                    runtime.push(LayerProcessorRuntime::Bitcrusher(BitcrusherRuntime::new(
                        value,
                        spec.sample_rate,
                    )));
                }
                CompiledProcessorKind::Chorus(_)
                | CompiledProcessorKind::Flanger(_)
                | CompiledProcessorKind::Phaser(_)
                | CompiledProcessorKind::Delay(_)
                | CompiledProcessorKind::Reverb(_)
                | CompiledProcessorKind::Compressor(_)
                | CompiledProcessorKind::Limiter(_)
                | CompiledProcessorKind::FrequencyShifter(_)
                | CompiledProcessorKind::Convolution(_)
                | CompiledProcessorKind::Gate(_)
                | CompiledProcessorKind::Vocoder(_)
                | CompiledProcessorKind::EnvelopeTransfer(_)
                | CompiledProcessorKind::SpectralMorph(_)
                | CompiledProcessorKind::TransientShaper(_) => {
                    return Err(ProcessError::invalid_state());
                }
            }
        }
        Ok(Self {
            processors: runtime,
        })
    }

    pub(crate) fn process_mono(
        &mut self,
        targets: &[ProcessorTargetSpan],
        buffer: &mut [f32],
    ) -> Result<(), ProcessError> {
        if self.processors.len() != targets.len() {
            return Err(ProcessError::invalid_state());
        }
        for (processor, target) in self.processors.iter_mut().zip(targets) {
            match (processor, *target) {
                (
                    LayerProcessorRuntime::Filter(runtime),
                    ProcessorTargetSpan::Filter { cutoff, resonance },
                ) => runtime.process_mono(cutoff, resonance, buffer)?,
                (
                    LayerProcessorRuntime::LadderFilter(runtime),
                    ProcessorTargetSpan::LadderFilter {
                        cutoff,
                        resonance,
                        drive,
                    },
                ) => runtime.process_mono(cutoff, resonance, drive, buffer)?,
                (
                    LayerProcessorRuntime::Drive(runtime),
                    ProcessorTargetSpan::Drive { amount, mix },
                ) => runtime.process_mono(amount, mix, buffer)?,
                (
                    LayerProcessorRuntime::Eq(runtime),
                    ProcessorTargetSpan::Eq {
                        low_gain_db,
                        mid_gain_db,
                        high_gain_db,
                        low_q,
                        high_q,
                    },
                ) => runtime.process_mono(
                    EqSpans {
                        low_gain_db,
                        mid_gain_db,
                        high_gain_db,
                        low_q,
                        high_q,
                    },
                    buffer,
                )?,
                (
                    LayerProcessorRuntime::Formant(runtime),
                    ProcessorTargetSpan::Formant {
                        vowel_position,
                        formant_shift,
                        throat,
                        mix,
                    },
                ) => runtime.process_mono(vowel_position, formant_shift, throat, mix, buffer)?,
                (
                    LayerProcessorRuntime::Resonator(runtime),
                    ProcessorTargetSpan::Resonator {
                        frequency_hz,
                        decay_seconds,
                        damping,
                        mix,
                    },
                ) => runtime.process_mono(frequency_hz, decay_seconds, damping, mix, buffer)?,
                (
                    LayerProcessorRuntime::Bitcrusher(runtime),
                    ProcessorTargetSpan::Bitcrusher {
                        bit_depth,
                        sample_rate_ratio,
                        mix,
                    },
                ) => runtime.process_mono(bit_depth, sample_rate_ratio, mix, buffer)?,
                _ => {
                    return Err(ProcessError::invalid_state());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn process_stereo(
        &mut self,
        targets: &[ProcessorTargetSpan],
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if self.processors.len() != targets.len() {
            return Err(ProcessError::invalid_state());
        }
        for (processor, target) in self.processors.iter_mut().zip(targets) {
            match (processor, *target) {
                (
                    LayerProcessorRuntime::Filter(runtime),
                    ProcessorTargetSpan::Filter { cutoff, resonance },
                ) => runtime.process_stereo(cutoff, resonance, left, right)?,
                (
                    LayerProcessorRuntime::LadderFilter(runtime),
                    ProcessorTargetSpan::LadderFilter {
                        cutoff,
                        resonance,
                        drive,
                    },
                ) => runtime.process_stereo(cutoff, resonance, drive, left, right)?,
                (
                    LayerProcessorRuntime::Drive(runtime),
                    ProcessorTargetSpan::Drive { amount, mix },
                ) => runtime.process_stereo(amount, mix, left, right)?,
                (
                    LayerProcessorRuntime::Eq(runtime),
                    ProcessorTargetSpan::Eq {
                        low_gain_db,
                        mid_gain_db,
                        high_gain_db,
                        low_q,
                        high_q,
                    },
                ) => runtime.process_stereo(
                    EqSpans {
                        low_gain_db,
                        mid_gain_db,
                        high_gain_db,
                        low_q,
                        high_q,
                    },
                    left,
                    right,
                )?,
                (
                    LayerProcessorRuntime::Formant(runtime),
                    ProcessorTargetSpan::Formant {
                        vowel_position,
                        formant_shift,
                        throat,
                        mix,
                    },
                ) => runtime.process_stereo(
                    vowel_position,
                    formant_shift,
                    throat,
                    mix,
                    left,
                    right,
                )?,
                (
                    LayerProcessorRuntime::Resonator(runtime),
                    ProcessorTargetSpan::Resonator {
                        frequency_hz,
                        decay_seconds,
                        damping,
                        mix,
                    },
                ) => runtime.process_stereo(
                    frequency_hz,
                    decay_seconds,
                    damping,
                    mix,
                    left,
                    right,
                )?,
                (
                    LayerProcessorRuntime::Bitcrusher(runtime),
                    ProcessorTargetSpan::Bitcrusher {
                        bit_depth,
                        sample_rate_ratio,
                        mix,
                    },
                ) => runtime.process_stereo(bit_depth, sample_rate_ratio, mix, left, right)?,
                _ => {
                    return Err(ProcessError::invalid_state());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        for processor in &mut self.processors {
            match processor {
                LayerProcessorRuntime::Filter(runtime) => runtime.reset(),
                LayerProcessorRuntime::LadderFilter(runtime) => runtime.reset(),
                LayerProcessorRuntime::Drive(runtime) => runtime.reset(),
                LayerProcessorRuntime::Eq(runtime) => runtime.reset(),
                LayerProcessorRuntime::Formant(runtime) => runtime.reset(),
                LayerProcessorRuntime::Resonator(runtime) => runtime.reset(),
                LayerProcessorRuntime::Bitcrusher(runtime) => runtime.reset(),
            }
        }
    }
}

impl ProcessorTargetSpan {
    #[allow(clippy::too_many_lines)]
    pub(crate) fn zero_for(processor: &CompiledProcessorKind) -> Self {
        let zero = ValueSpan::linear(0.0, 0.0);
        match processor {
            CompiledProcessorKind::Filter(_) => Self::Filter {
                cutoff: zero,
                resonance: zero,
            },
            CompiledProcessorKind::LadderFilter(_) => Self::LadderFilter {
                cutoff: zero,
                resonance: zero,
                drive: zero,
            },
            CompiledProcessorKind::Drive(_) => Self::Drive {
                amount: zero,
                mix: zero,
            },
            CompiledProcessorKind::Eq(_) => Self::Eq {
                low_gain_db: zero,
                mid_gain_db: zero,
                high_gain_db: zero,
                low_q: zero,
                high_q: zero,
            },
            CompiledProcessorKind::Formant(_) => Self::Formant {
                vowel_position: zero,
                formant_shift: zero,
                throat: zero,
                mix: zero,
            },
            CompiledProcessorKind::Resonator(_) => Self::Resonator {
                frequency_hz: zero,
                decay_seconds: zero,
                damping: zero,
                mix: zero,
            },
            CompiledProcessorKind::Bitcrusher(_) => Self::Bitcrusher {
                bit_depth: zero,
                sample_rate_ratio: zero,
                mix: zero,
            },
            CompiledProcessorKind::Chorus(_) => Self::Chorus {
                rate_hz: zero,
                depth: zero,
                feedback: zero,
                width: zero,
                mix: zero,
            },
            CompiledProcessorKind::Flanger(_) => Self::Flanger {
                rate_hz: zero,
                depth: zero,
                feedback: zero,
                width: zero,
                mix: zero,
            },
            CompiledProcessorKind::Phaser(_) => Self::Phaser {
                rate_hz: zero,
                depth: zero,
                feedback: zero,
                width: zero,
                mix: zero,
            },
            CompiledProcessorKind::FrequencyShifter(_) => Self::FrequencyShifter {
                shift_hz: zero,
                mix: zero,
            },
            CompiledProcessorKind::Delay(_) => Self::Delay {
                feedback: zero,
                mix: zero,
            },
            CompiledProcessorKind::Reverb(_) => Self::Reverb {
                decay: zero,
                damping: zero,
                width: zero,
                mix: zero,
            },
            CompiledProcessorKind::Convolution(_) => Self::Convolution {
                gain_db: zero,
                mix: zero,
            },
            CompiledProcessorKind::Gate(_) => Self::Gate {
                threshold_db: zero,
                range_db: zero,
            },
            CompiledProcessorKind::Vocoder(_) => Self::Vocoder {
                modulator_gain_db: zero,
                output_gain_db: zero,
                mix: zero,
            },
            CompiledProcessorKind::EnvelopeTransfer(_) => Self::EnvelopeTransfer {
                input_gain_db: zero,
                floor_db: zero,
                mix: zero,
            },
            CompiledProcessorKind::SpectralMorph(_) => Self::SpectralMorph {
                morph: zero,
                output_gain_db: zero,
            },
            CompiledProcessorKind::TransientShaper(_) => Self::TransientShaper {
                attack: zero,
                sustain: zero,
                mix: zero,
            },
            CompiledProcessorKind::Compressor(_) => Self::Compressor {
                threshold_db: zero,
                ratio: zero,
                makeup_gain_db: zero,
                mix: zero,
            },
            CompiledProcessorKind::Limiter(_) => Self::Limiter {
                ceiling_db: zero,
                input_gain_db: zero,
            },
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn clear(&mut self) {
        let zero = ValueSpan::linear(0.0, 0.0);
        match self {
            Self::Filter { cutoff, resonance } => {
                *cutoff = zero;
                *resonance = zero;
            }
            Self::LadderFilter {
                cutoff,
                resonance,
                drive,
            } => {
                *cutoff = zero;
                *resonance = zero;
                *drive = zero;
            }
            Self::Drive { amount, mix } => {
                *amount = zero;
                *mix = zero;
            }
            Self::Eq {
                low_gain_db,
                mid_gain_db,
                high_gain_db,
                low_q,
                high_q,
            } => {
                *low_gain_db = zero;
                *mid_gain_db = zero;
                *high_gain_db = zero;
                *low_q = zero;
                *high_q = zero;
            }
            Self::Formant {
                vowel_position,
                formant_shift,
                throat,
                mix,
            } => {
                *vowel_position = zero;
                *formant_shift = zero;
                *throat = zero;
                *mix = zero;
            }
            Self::Resonator {
                frequency_hz,
                decay_seconds,
                damping,
                mix,
            } => {
                *frequency_hz = zero;
                *decay_seconds = zero;
                *damping = zero;
                *mix = zero;
            }
            Self::Bitcrusher {
                bit_depth,
                sample_rate_ratio,
                mix,
            } => {
                *bit_depth = zero;
                *sample_rate_ratio = zero;
                *mix = zero;
            }
            Self::Chorus {
                rate_hz,
                depth,
                feedback,
                width,
                mix,
            }
            | Self::Flanger {
                rate_hz,
                depth,
                feedback,
                width,
                mix,
            }
            | Self::Phaser {
                rate_hz,
                depth,
                feedback,
                width,
                mix,
            } => {
                *rate_hz = zero;
                *depth = zero;
                *feedback = zero;
                *width = zero;
                *mix = zero;
            }
            Self::FrequencyShifter { shift_hz, mix } => {
                *shift_hz = zero;
                *mix = zero;
            }
            Self::Delay { feedback, mix } => {
                *feedback = zero;
                *mix = zero;
            }
            Self::Reverb {
                decay,
                damping,
                width,
                mix,
            } => {
                *decay = zero;
                *damping = zero;
                *width = zero;
                *mix = zero;
            }
            Self::Convolution { gain_db, mix } => {
                *gain_db = zero;
                *mix = zero;
            }
            Self::Gate {
                threshold_db,
                range_db,
            } => {
                *threshold_db = zero;
                *range_db = zero;
            }
            Self::Vocoder {
                modulator_gain_db,
                output_gain_db,
                mix,
            } => {
                *modulator_gain_db = zero;
                *output_gain_db = zero;
                *mix = zero;
            }
            Self::EnvelopeTransfer {
                input_gain_db,
                floor_db,
                mix,
            } => {
                *input_gain_db = zero;
                *floor_db = zero;
                *mix = zero;
            }
            Self::SpectralMorph {
                morph,
                output_gain_db,
            } => {
                *morph = zero;
                *output_gain_db = zero;
            }
            Self::TransientShaper {
                attack,
                sustain,
                mix,
            } => {
                *attack = zero;
                *sustain = zero;
                *mix = zero;
            }
            Self::Compressor {
                threshold_db,
                ratio,
                makeup_gain_db,
                mix,
            } => {
                *threshold_db = zero;
                *ratio = zero;
                *makeup_gain_db = zero;
                *mix = zero;
            }
            Self::Limiter {
                ceiling_db,
                input_gain_db,
            } => {
                *ceiling_db = zero;
                *input_gain_db = zero;
            }
        }
    }
}

pub(crate) struct StereoProcessorChain {
    processors: Vec<StereoProcessorRuntime>,
}

enum StereoProcessorRuntime {
    Filter(SvfProcessorRuntime),
    LadderFilter(Box<LadderFilterRuntime>),
    Drive(Box<DriveRuntime>),
    Eq(Box<EqRuntime>),
    Formant(Box<FormantProcessorRuntime>),
    Resonator(ResonatorRuntime),
    Chorus(ChorusRuntime),
    Flanger(FlangerRuntime),
    Phaser(PhaserRuntime),
    FrequencyShifter(Box<FrequencyShifterRuntime>),
    Delay(StereoDelayRuntime),
    Reverb(Box<ReverbRuntime>),
    Convolution(Box<ConvolutionRuntime>),
    Gate(GateRuntime),
    Vocoder(Box<VocoderRuntime>),
    EnvelopeTransfer(EnvelopeTransferRuntime),
    SpectralMorph(Box<SpectralMorphRuntime>),
    TransientShaper(TransientShaperRuntime),
    Compressor(CompressorRuntime),
    Limiter(LimiterRuntime),
}

impl StereoProcessorChain {
    #[allow(clippy::too_many_lines)]
    pub(crate) fn new(
        processors: &[CompiledProcessor],
        spec: ProcessSpec,
    ) -> Result<Self, ProcessError> {
        let mut runtime = Vec::with_capacity(processors.len());
        for processor in processors {
            match &processor.processor {
                CompiledProcessorKind::Filter(value) => {
                    runtime.push(StereoProcessorRuntime::Filter(SvfProcessorRuntime::new(
                        spec.sample_rate,
                        value.mode,
                        GeneratorOutputMode::Stereo,
                    )));
                }
                CompiledProcessorKind::LadderFilter(value) => {
                    runtime.push(StereoProcessorRuntime::LadderFilter(Box::new(
                        LadderFilterRuntime::new(value, spec, GeneratorOutputMode::Stereo),
                    )));
                }
                CompiledProcessorKind::Drive(value) => {
                    runtime.push(StereoProcessorRuntime::Drive(Box::new(DriveRuntime::new(
                        value,
                        spec,
                        GeneratorOutputMode::Stereo,
                    ))));
                }
                CompiledProcessorKind::Eq(value) => {
                    #[allow(clippy::cast_possible_truncation)]
                    let sample_rate = spec.sample_rate as f32;
                    runtime.push(StereoProcessorRuntime::Eq(Box::new(EqRuntime::new(
                        value,
                        sample_rate,
                        GeneratorOutputMode::Stereo,
                    ))));
                }
                CompiledProcessorKind::Resonator(value) => {
                    runtime.push(StereoProcessorRuntime::Resonator(ResonatorRuntime::new(
                        value,
                        GeneratorOutputMode::Stereo,
                    )));
                }
                CompiledProcessorKind::Formant(value) => {
                    #[allow(clippy::cast_possible_truncation)]
                    let sample_rate = spec.sample_rate as f32;
                    runtime.push(StereoProcessorRuntime::Formant(Box::new(
                        FormantProcessorRuntime::new(&value.profiles, sample_rate, value.topology)?,
                    )));
                }
                CompiledProcessorKind::Chorus(value) => {
                    runtime.push(StereoProcessorRuntime::Chorus(ChorusRuntime::new(value)?));
                }
                CompiledProcessorKind::Flanger(value) => {
                    runtime.push(StereoProcessorRuntime::Flanger(FlangerRuntime::new(value)));
                }
                CompiledProcessorKind::Phaser(value) => {
                    runtime.push(StereoProcessorRuntime::Phaser(PhaserRuntime::new(value)));
                }
                CompiledProcessorKind::FrequencyShifter(value) => {
                    #[allow(clippy::cast_possible_truncation)]
                    let sample_rate = spec.sample_rate as f32;
                    runtime.push(StereoProcessorRuntime::FrequencyShifter(Box::new(
                        FrequencyShifterRuntime::new(value.stereo_mode, sample_rate),
                    )));
                }
                CompiledProcessorKind::Delay(value) => {
                    #[allow(clippy::cast_possible_truncation)]
                    let sample_rate = spec.sample_rate as f32;
                    runtime.push(StereoProcessorRuntime::Delay(StereoDelayRuntime::new(
                        value,
                        sample_rate,
                    )));
                }
                CompiledProcessorKind::Reverb(value) => runtime.push(
                    StereoProcessorRuntime::Reverb(Box::new(ReverbRuntime::new(value))),
                ),
                CompiledProcessorKind::Convolution(value) => {
                    #[allow(clippy::cast_possible_truncation)]
                    let sample_rate = spec.sample_rate as f32;
                    runtime.push(StereoProcessorRuntime::Convolution(Box::new(
                        ConvolutionRuntime::new(value.prepared_ir.clone(), sample_rate)?,
                    )));
                }
                CompiledProcessorKind::Gate(value) => {
                    runtime.push(StereoProcessorRuntime::Gate(GateRuntime::new(value)));
                }
                CompiledProcessorKind::Vocoder(value) => {
                    runtime.push(StereoProcessorRuntime::Vocoder(Box::new(
                        VocoderRuntime::new(value, spec)?,
                    )));
                }
                CompiledProcessorKind::EnvelopeTransfer(value) => {
                    runtime.push(StereoProcessorRuntime::EnvelopeTransfer(
                        EnvelopeTransferRuntime::new(value),
                    ));
                }
                CompiledProcessorKind::SpectralMorph(value) => {
                    runtime.push(StereoProcessorRuntime::SpectralMorph(Box::new(
                        SpectralMorphRuntime::new(value, spec),
                    )));
                }
                CompiledProcessorKind::TransientShaper(value) => runtime.push(
                    StereoProcessorRuntime::TransientShaper(TransientShaperRuntime::new(value)),
                ),
                CompiledProcessorKind::Compressor(value) => {
                    runtime.push(StereoProcessorRuntime::Compressor(CompressorRuntime::new(
                        value,
                    )));
                }
                CompiledProcessorKind::Limiter(value) => {
                    runtime.push(StereoProcessorRuntime::Limiter(LimiterRuntime::new(value)));
                }
                CompiledProcessorKind::Bitcrusher(_) => {
                    return Err(ProcessError::invalid_state());
                }
            }
        }
        Ok(Self {
            processors: runtime,
        })
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn process(
        &mut self,
        targets: &[ProcessorTargetSpan],
        tempo_bpm: f64,
        external: ExternalAudioBlock<'_>,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if self.processors.len() != targets.len() {
            return Err(ProcessError::invalid_state());
        }
        for (processor, target) in self.processors.iter_mut().zip(targets) {
            match (processor, *target) {
                (
                    StereoProcessorRuntime::Filter(runtime),
                    ProcessorTargetSpan::Filter { cutoff, resonance },
                ) => runtime.process_stereo(cutoff, resonance, left, right)?,
                (
                    StereoProcessorRuntime::LadderFilter(runtime),
                    ProcessorTargetSpan::LadderFilter {
                        cutoff,
                        resonance,
                        drive,
                    },
                ) => runtime.process_stereo(cutoff, resonance, drive, left, right)?,
                (
                    StereoProcessorRuntime::Drive(runtime),
                    ProcessorTargetSpan::Drive { amount, mix },
                ) => runtime.process_stereo(amount, mix, left, right)?,
                (
                    StereoProcessorRuntime::Eq(runtime),
                    ProcessorTargetSpan::Eq {
                        low_gain_db,
                        mid_gain_db,
                        high_gain_db,
                        low_q,
                        high_q,
                    },
                ) => runtime.process_stereo(
                    EqSpans {
                        low_gain_db,
                        mid_gain_db,
                        high_gain_db,
                        low_q,
                        high_q,
                    },
                    left,
                    right,
                )?,
                (
                    StereoProcessorRuntime::Formant(runtime),
                    ProcessorTargetSpan::Formant {
                        vowel_position,
                        formant_shift,
                        throat,
                        mix,
                    },
                ) => runtime.process_stereo(
                    vowel_position,
                    formant_shift,
                    throat,
                    mix,
                    left,
                    right,
                )?,
                (
                    StereoProcessorRuntime::Resonator(runtime),
                    ProcessorTargetSpan::Resonator {
                        frequency_hz,
                        decay_seconds,
                        damping,
                        mix,
                    },
                ) => runtime.process_stereo(
                    frequency_hz,
                    decay_seconds,
                    damping,
                    mix,
                    left,
                    right,
                )?,
                (
                    StereoProcessorRuntime::Chorus(runtime),
                    ProcessorTargetSpan::Chorus {
                        rate_hz,
                        depth,
                        feedback,
                        width,
                        mix,
                    },
                ) => runtime.process(
                    ModulationFxSpans {
                        rate_hz,
                        depth,
                        feedback,
                        width,
                        mix,
                    },
                    left,
                    right,
                )?,
                (
                    StereoProcessorRuntime::Flanger(runtime),
                    ProcessorTargetSpan::Flanger {
                        rate_hz,
                        depth,
                        feedback,
                        width,
                        mix,
                    },
                ) => runtime.process(
                    ModulationFxSpans {
                        rate_hz,
                        depth,
                        feedback,
                        width,
                        mix,
                    },
                    left,
                    right,
                )?,
                (
                    StereoProcessorRuntime::Phaser(runtime),
                    ProcessorTargetSpan::Phaser {
                        rate_hz,
                        depth,
                        feedback,
                        width,
                        mix,
                    },
                ) => runtime.process(
                    ModulationFxSpans {
                        rate_hz,
                        depth,
                        feedback,
                        width,
                        mix,
                    },
                    left,
                    right,
                )?,
                (
                    StereoProcessorRuntime::FrequencyShifter(runtime),
                    ProcessorTargetSpan::FrequencyShifter { shift_hz, mix },
                ) => runtime.process(shift_hz, mix, left, right)?,
                (
                    StereoProcessorRuntime::Delay(delay),
                    ProcessorTargetSpan::Delay { feedback, mix },
                ) => delay.process(feedback, mix, tempo_bpm, left, right)?,
                (
                    StereoProcessorRuntime::Reverb(reverb),
                    ProcessorTargetSpan::Reverb {
                        decay,
                        damping,
                        width,
                        mix,
                    },
                ) => reverb.process(decay, damping, width, mix, left, right)?,
                (
                    StereoProcessorRuntime::Convolution(runtime),
                    ProcessorTargetSpan::Convolution { gain_db, mix },
                ) => runtime.process(gain_db, mix, left, right)?,
                (
                    StereoProcessorRuntime::Gate(runtime),
                    ProcessorTargetSpan::Gate {
                        threshold_db,
                        range_db,
                    },
                ) => runtime.process(threshold_db, range_db, external, left, right)?,
                (
                    StereoProcessorRuntime::Vocoder(runtime),
                    ProcessorTargetSpan::Vocoder {
                        modulator_gain_db,
                        output_gain_db,
                        mix,
                    },
                ) => runtime.process(
                    modulator_gain_db,
                    output_gain_db,
                    mix,
                    external,
                    left,
                    right,
                )?,
                (
                    StereoProcessorRuntime::EnvelopeTransfer(runtime),
                    ProcessorTargetSpan::EnvelopeTransfer {
                        input_gain_db,
                        floor_db,
                        mix,
                    },
                ) => runtime.process(input_gain_db, floor_db, mix, external, left, right)?,
                (
                    StereoProcessorRuntime::SpectralMorph(runtime),
                    ProcessorTargetSpan::SpectralMorph {
                        morph,
                        output_gain_db,
                    },
                ) => runtime.process(morph, output_gain_db, external, left, right)?,
                (
                    StereoProcessorRuntime::TransientShaper(runtime),
                    ProcessorTargetSpan::TransientShaper {
                        attack,
                        sustain,
                        mix,
                    },
                ) => runtime.process(attack, sustain, mix, left, right)?,
                (
                    StereoProcessorRuntime::Compressor(runtime),
                    ProcessorTargetSpan::Compressor {
                        threshold_db,
                        ratio,
                        makeup_gain_db,
                        mix,
                    },
                ) => runtime.process(
                    threshold_db,
                    ratio,
                    makeup_gain_db,
                    mix,
                    external,
                    left,
                    right,
                )?,
                (
                    StereoProcessorRuntime::Limiter(runtime),
                    ProcessorTargetSpan::Limiter {
                        ceiling_db,
                        input_gain_db,
                    },
                ) => runtime.process(ceiling_db, input_gain_db, left, right)?,
                _ => {
                    return Err(ProcessError::invalid_state());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        for processor in &mut self.processors {
            match processor {
                StereoProcessorRuntime::Filter(runtime) => runtime.reset(),
                StereoProcessorRuntime::LadderFilter(runtime) => runtime.reset(),
                StereoProcessorRuntime::Drive(runtime) => runtime.reset(),
                StereoProcessorRuntime::Eq(runtime) => runtime.reset(),
                StereoProcessorRuntime::Formant(runtime) => runtime.reset(),
                StereoProcessorRuntime::Resonator(runtime) => runtime.reset(),
                StereoProcessorRuntime::Chorus(runtime) => runtime.reset(),
                StereoProcessorRuntime::Flanger(runtime) => runtime.reset(),
                StereoProcessorRuntime::Phaser(runtime) => runtime.reset(),
                StereoProcessorRuntime::Delay(delay) => delay.reset(),
                StereoProcessorRuntime::Reverb(reverb) => reverb.reset(),
                StereoProcessorRuntime::FrequencyShifter(runtime) => runtime.reset(),
                StereoProcessorRuntime::Convolution(runtime) => runtime.reset(),
                StereoProcessorRuntime::Gate(runtime) => runtime.reset(),
                StereoProcessorRuntime::Vocoder(runtime) => runtime.reset(),
                StereoProcessorRuntime::EnvelopeTransfer(runtime) => runtime.reset(),
                StereoProcessorRuntime::SpectralMorph(runtime) => runtime.reset(),
                StereoProcessorRuntime::TransientShaper(runtime) => runtime.reset(),
                StereoProcessorRuntime::Compressor(runtime) => runtime.reset(),
                StereoProcessorRuntime::Limiter(runtime) => runtime.reset(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::span;
    use super::{
        BitcrusherRuntime, CompressorRuntime, DriveRuntime, EqRuntime, EqSpans, ExternalAudioBlock,
        GeneratorOutputMode, ResonatorRuntime,
    };
    use crate::ir::{
        CompiledBitcrusherParameters, CompiledBitcrusherProcessor, CompiledCompressorDetectionMode,
        CompiledCompressorParameters, CompiledCompressorProcessor, CompiledDriveProcessor,
        CompiledDynamicsDetector, CompiledEqParameters, CompiledEqProcessor,
        CompiledResonatorParameters, CompiledResonatorProcessor,
    };
    use crate::process::ProcessSpec;
    use sonalloy_schema::parameter::ParameterHandle;

    type ChannelProcess = fn(&mut [f32], &mut [f32]);

    /// Each processor driven with its neutral setting must pass audio through unchanged.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn neutral_processor_settings_pass_audio_through_unchanged() {
        let original = [0.1_f32, -0.8, 0.4, 0.0, 0.7, -0.2];
        let neutral: &[(&str, ChannelProcess)] = &[
            ("bitcrusher", |left, right| {
                let mut runtime = BitcrusherRuntime::new(
                    &CompiledBitcrusherProcessor {
                        parameters: CompiledBitcrusherParameters {
                            bit_depth: ParameterHandle::new(0),
                            sample_rate_ratio: ParameterHandle::new(1),
                            mix: ParameterHandle::new(2),
                        },
                        dither: false,
                        post_filter_hz: None,
                    },
                    48_000.0,
                );
                for buffer in [left, right] {
                    runtime
                        .process_mono(span(4.0), span(0.25), span(0.0), buffer)
                        .expect("bitcrusher processes");
                }
            }),
            ("drive", |left, right| {
                let mut runtime = DriveRuntime::new(
                    &CompiledDriveProcessor {
                        amount: ParameterHandle::new(0),
                        mix: ParameterHandle::new(1),
                        topology: sonalloy_schema::definition::DriveTopologyDefinition::default(),
                        oversampling:
                            sonalloy_schema::definition::OversamplingModeDefinition::default(),
                        pre_high_pass_hz: 20.0,
                        post_low_pass_hz: 18_000.0,
                    },
                    ProcessSpec::new(48_000.0, 64, 0, 2).expect("valid process spec"),
                    GeneratorOutputMode::Mono,
                );
                for buffer in [left, right] {
                    runtime
                        .process_mono(span(1.0), span(0.0), buffer)
                        .expect("drive processes");
                }
            }),
            ("resonator", |left, right| {
                let mut runtime = ResonatorRuntime::new(
                    &CompiledResonatorProcessor {
                        parameters: CompiledResonatorParameters {
                            frequency_hz: ParameterHandle::new(0),
                            decay_seconds: ParameterHandle::new(1),
                            damping: ParameterHandle::new(2),
                            mix: ParameterHandle::new(3),
                        },
                        max_delay_frames: 48_000,
                        sample_rate: 48_000.0,
                    },
                    GeneratorOutputMode::Mono,
                );
                for buffer in [left, right] {
                    runtime
                        .process_mono(span(440.0), span(0.5), span(0.35), span(0.0), buffer)
                        .expect("resonator processes");
                }
            }),
            ("eq", |left, right| {
                let compiled = CompiledEqProcessor {
                    low_frequency_hz: 100.0,
                    mid_frequency_hz: 1_000.0,
                    mid_q: 1.0,
                    high_frequency_hz: 8_000.0,
                    high_pass_hz: None,
                    high_pass_slope: sonalloy_schema::definition::EqSlopeDefinition::default(),
                    low_pass_hz: None,
                    low_pass_slope: sonalloy_schema::definition::EqSlopeDefinition::default(),
                    parameters: CompiledEqParameters {
                        low_gain_db: ParameterHandle::new(0),
                        low_q: ParameterHandle::new(3),
                        mid_gain_db: ParameterHandle::new(1),
                        high_gain_db: ParameterHandle::new(2),
                        high_q: ParameterHandle::new(4),
                    },
                };
                let mut runtime = EqRuntime::new(&compiled, 48_000.0, GeneratorOutputMode::Mono);
                for buffer in [left, right] {
                    runtime
                        .process_mono(
                            EqSpans {
                                low_gain_db: span(0.0),
                                mid_gain_db: span(0.0),
                                high_gain_db: span(0.0),
                                low_q: span(0.707),
                                high_q: span(0.707),
                            },
                            buffer,
                        )
                        .expect("EQ processes");
                }
            }),
            ("compressor", |left, right| {
                let mut runtime = CompressorRuntime::new(&CompiledCompressorProcessor {
                    attack_coeff: 0.0,
                    release_coeff: 0.0,
                    release_fast_coeff: 0.0,
                    release_slow_coeff: 0.0,
                    program_coeff: 0.0,
                    auto_release: false,
                    knee_db: 0.0,
                    detection_mode: CompiledCompressorDetectionMode::Peak,
                    rms_coeff: 0.0,
                    sidechain_hpf: None,
                    stereo_link: 1.0,
                    detector: CompiledDynamicsDetector::SelfSignal,
                    external_input_alignment_frames: 0,
                    parameters: CompiledCompressorParameters {
                        threshold_db: ParameterHandle::new(0),
                        ratio: ParameterHandle::new(1),
                        makeup_gain_db: ParameterHandle::new(2),
                        mix: ParameterHandle::new(3),
                    },
                });
                runtime
                    .process(
                        span(-18.0),
                        span(1.0),
                        span(0.0),
                        span(1.0),
                        ExternalAudioBlock::new(&[]),
                        left,
                        right,
                    )
                    .expect("compressor processes");
            }),
        ];

        for (name, process) in neutral {
            let mut left = original;
            let mut right = original;
            process(&mut left, &mut right);
            for (channel, buffer) in [("left", &left), ("right", &right)] {
                for (actual, expected) in buffer.iter().zip(original) {
                    assert!(
                        (actual - expected).abs() < 1.0e-6,
                        "{name} changed the {channel} channel: {actual} != {expected}"
                    );
                }
            }
        }
    }
}
