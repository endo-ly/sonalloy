use crate::ir::{CompiledDriveProcessor, GeneratorOutputMode};
use crate::process::{ProcessError, ProcessSpec};
use sonalloy_schema::definition::DriveTopologyDefinition;

use super::super::dsp::{
    Adaa1State, Adaa2State, DEFAULT_DC_BLOCKER_CUTOFF_HZ, DcBlocker, HardClipShaper,
    MonoOversampler, OversamplingFactor, SinWavefolder, SvfCoefficients, SvfFilter, SvfMode,
    TanhShaper, TubeShaper,
};
use super::ValueSpan;

const BUTTERWORTH_Q: f32 = std::f32::consts::FRAC_1_SQRT_2;

pub(crate) struct DriveRuntime {
    topology: DriveTopologyDefinition,
    pre_coefficients: SvfCoefficients,
    post_coefficients: SvfCoefficients,
    dry_left: Vec<f32>,
    dry_right: Vec<f32>,
    left: DriveChannel,
    right: Option<DriveChannel>,
}

struct DriveChannel {
    pre: SvfFilter,
    post: SvfFilter,
    dc_blocker: DcBlocker,
    adaa1: Adaa1State,
    adaa2: Adaa2State,
    oversampler: MonoOversampler,
}

impl DriveChannel {
    fn new(sample_rate: f64, oversampling: OversamplingFactor) -> Self {
        Self {
            pre: SvfFilter::default(),
            post: SvfFilter::default(),
            dc_blocker: DcBlocker::new(sample_rate, DEFAULT_DC_BLOCKER_CUTOFF_HZ),
            adaa1: Adaa1State::default(),
            adaa2: Adaa2State::default(),
            oversampler: MonoOversampler::new(oversampling),
        }
    }

    fn reset(&mut self) {
        self.pre.reset();
        self.post.reset();
        self.dc_blocker.reset();
        self.adaa1.reset();
        self.adaa2.reset();
        self.oversampler.reset();
    }
}

impl DriveRuntime {
    pub(crate) fn new(
        compiled: &CompiledDriveProcessor,
        spec: ProcessSpec,
        output_mode: GeneratorOutputMode,
    ) -> Self {
        Self {
            topology: compiled.topology,
            pre_coefficients: SvfCoefficients::compute(
                spec.sample_rate,
                SvfMode::HighPass,
                compiled.pre_high_pass_hz,
                BUTTERWORTH_Q,
                0.0,
            ),
            post_coefficients: SvfCoefficients::compute(
                spec.sample_rate,
                SvfMode::LowPass,
                compiled.post_low_pass_hz,
                BUTTERWORTH_Q,
                0.0,
            ),
            dry_left: vec![0.0; spec.max_block_size],
            dry_right: vec![0.0; spec.max_block_size],
            left: DriveChannel::new(
                spec.sample_rate,
                OversamplingFactor::from(compiled.oversampling),
            ),
            right: matches!(output_mode, GeneratorOutputMode::Stereo).then(|| {
                DriveChannel::new(
                    spec.sample_rate,
                    OversamplingFactor::from(compiled.oversampling),
                )
            }),
        }
    }

    pub(crate) fn process_mono(
        &mut self,
        amount: ValueSpan,
        mix: ValueSpan,
        buffer: &mut [f32],
    ) -> Result<(), ProcessError> {
        let frames = buffer.len();
        if frames > self.dry_left.len() {
            return Err(ProcessError::invalid_state());
        }
        self.dry_left[..frames].copy_from_slice(buffer);
        let Self {
            topology,
            pre_coefficients,
            post_coefficients,
            dry_left,
            left,
            ..
        } = self;
        process_channel(
            left,
            *topology,
            pre_coefficients,
            post_coefficients,
            &dry_left[..frames],
            amount,
            mix,
            buffer,
        )
    }

    pub(crate) fn process_stereo(
        &mut self,
        amount: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(ProcessError::invalid_state());
        }
        let frames = left.len();
        if frames > self.dry_left.len() || frames > self.dry_right.len() {
            return Err(ProcessError::invalid_state());
        }
        self.dry_left[..frames].copy_from_slice(left);
        self.dry_right[..frames].copy_from_slice(right);
        let Self {
            topology,
            pre_coefficients,
            post_coefficients,
            dry_left,
            dry_right,
            left: left_channel,
            right: right_channel,
            ..
        } = self;
        let right_channel = right_channel
            .as_mut()
            .ok_or_else(ProcessError::invalid_state)?;
        process_channel(
            left_channel,
            *topology,
            pre_coefficients,
            post_coefficients,
            &dry_left[..frames],
            amount,
            mix,
            left,
        )?;
        process_channel(
            right_channel,
            *topology,
            pre_coefficients,
            post_coefficients,
            &dry_right[..frames],
            amount,
            mix,
            right,
        )
    }

    pub(crate) fn reset(&mut self) {
        self.left.reset();
        if let Some(right) = &mut self.right {
            right.reset();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn process_channel(
    channel: &mut DriveChannel,
    topology: DriveTopologyDefinition,
    pre_coefficients: &SvfCoefficients,
    post_coefficients: &SvfCoefficients,
    dry: &[f32],
    amount: ValueSpan,
    mix: ValueSpan,
    buffer: &mut [f32],
) -> Result<(), ProcessError> {
    let frames = buffer.len();
    for sample in buffer.iter_mut() {
        if !sample.is_finite() {
            return Err(ProcessError::non_finite());
        }
        *sample = channel.pre.process_with_coeffs(*sample, pre_coefficients);
    }
    apply_nonlinear(channel, topology, amount, buffer)?;
    for (index, sample) in buffer.iter_mut().enumerate() {
        let wet = channel
            .post
            .process_with_coeffs(channel.dc_blocker.process(*sample), post_coefficients);
        let mix = mix.value_at(index, frames);
        *sample = ProcessError::finite(dry[index] + (wet - dry[index]) * mix)?;
    }
    Ok(())
}

fn apply_nonlinear(
    channel: &mut DriveChannel,
    topology: DriveTopologyDefinition,
    amount: ValueSpan,
    buffer: &mut [f32],
) -> Result<(), ProcessError> {
    let DriveChannel {
        adaa1,
        adaa2,
        oversampler,
        ..
    } = channel;
    match topology {
        DriveTopologyDefinition::SoftClip => apply_shaper(
            oversampler,
            amount,
            buffer,
            |amount| {
                let gain = 1.0 + amount * 15.0;
                (gain, 1.0 / gain.min(4.0).tanh())
            },
            |sample, (gain, normalization)| {
                adaa1.process(&TanhShaper, gain * sample) * normalization
            },
        ),
        DriveTopologyDefinition::Tube => apply_shaper(
            oversampler,
            amount,
            buffer,
            |amount| (1.0 + amount * 15.0, 0.15 * amount),
            |sample, (gain, bias)| adaa1.process(&TubeShaper, gain * sample + bias),
        ),
        DriveTopologyDefinition::HardClip => apply_shaper(
            oversampler,
            amount,
            buffer,
            |amount| 1.0 + amount * 15.0,
            |sample, gain| adaa2.process(&HardClipShaper, gain * sample),
        ),
        DriveTopologyDefinition::Fold => apply_shaper(
            oversampler,
            amount,
            buffer,
            |amount| 1.0 + amount * 9.0,
            |sample, gain| adaa2.process(&SinWavefolder, gain * sample),
        ),
    }
    if buffer.iter().all(|sample| sample.is_finite()) {
        Ok(())
    } else {
        Err(ProcessError::non_finite())
    }
}

#[inline]
fn apply_shaper<P: Copy>(
    oversampler: &mut MonoOversampler,
    amount: ValueSpan,
    buffer: &mut [f32],
    params: impl Fn(f32) -> P,
    mut shape: impl FnMut(f32, P) -> f32,
) {
    if amount.is_constant() {
        let state = params(amount.start);
        oversampler.process_in_place(buffer, |samples, _| {
            for sample in samples {
                *sample = shape(*sample, state);
            }
        });
    } else {
        let frames = buffer.len();
        let multiplier = oversampler.factor().multiplier();
        oversampler.process_in_place(buffer, |samples, offset| {
            for (frame_offset, chunk) in samples.chunks_exact_mut(multiplier).enumerate() {
                let state = params(amount.value_at(offset + frame_offset, frames));
                for sample in chunk {
                    *sample = shape(*sample, state);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::DriveRuntime;
    use crate::ir::CompiledDriveProcessor;
    use crate::ir::GeneratorOutputMode;
    use crate::modulation::ValueSpan;
    use crate::process::ProcessSpec;
    use sonalloy_schema::definition::{DriveTopologyDefinition, OversamplingModeDefinition};
    use sonalloy_schema::parameter::ParameterHandle;

    use super::super::test_support::{
        assert_block_size_and_reset_determinism, sine, span, subspan,
    };

    const SAMPLE_RATE: f64 = 48_000.0;
    const ALIAS_FREQUENCIES: [f64; 4] = [21_540.0, 18_600.0, 15_660.0, 12_720.0];

    fn compiled(
        topology: DriveTopologyDefinition,
        oversampling: OversamplingModeDefinition,
    ) -> CompiledDriveProcessor {
        CompiledDriveProcessor {
            amount: ParameterHandle::new(0),
            mix: ParameterHandle::new(1),
            topology,
            oversampling,
            pre_high_pass_hz: 20.0,
            post_low_pass_hz: 18_000.0,
        }
    }

    fn runtime(
        topology: DriveTopologyDefinition,
        oversampling: OversamplingModeDefinition,
        block_size: usize,
    ) -> DriveRuntime {
        DriveRuntime::new(
            &compiled(topology, oversampling),
            ProcessSpec::new(SAMPLE_RATE, block_size, 0, 2).expect("valid process spec"),
            GeneratorOutputMode::Mono,
        )
    }

    fn alias_energy(samples: &[f32]) -> f64 {
        let length = samples.len();
        let window: Vec<f64> = (0..length)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let phase = std::f64::consts::TAU * index as f64 / (length - 1) as f64;
                0.5 - 0.5 * phase.cos()
            })
            .collect();
        ALIAS_FREQUENCIES
            .iter()
            .map(|frequency| {
                let omega = std::f64::consts::TAU * frequency / SAMPLE_RATE;
                let mut real = 0.0;
                let mut imaginary = 0.0;
                for (index, sample) in samples.iter().enumerate() {
                    #[allow(clippy::cast_precision_loss)]
                    let phase = omega * index as f64;
                    real += f64::from(*sample) * window[index] * phase.cos();
                    imaginary -= f64::from(*sample) * window[index] * phase.sin();
                }
                real.hypot(imaginary)
            })
            .sum()
    }

    #[test]
    fn oversampling_reduces_alias_energy_for_every_topology() {
        for topology in [
            DriveTopologyDefinition::SoftClip,
            DriveTopologyDefinition::Tube,
            DriveTopologyDefinition::HardClip,
            DriveTopologyDefinition::Fold,
        ] {
            let input = sine(2_940.0, 48_000, SAMPLE_RATE, 0.25, 0.0);
            let mut plain = input.clone();
            runtime(topology, OversamplingModeDefinition::None, 48_000)
                .process_mono(span(0.8), span(1.0), &mut plain)
                .expect("plain drive renders");
            let mut oversampled = input;
            runtime(topology, OversamplingModeDefinition::X2, 48_000)
                .process_mono(span(0.8), span(1.0), &mut oversampled)
                .expect("oversampled drive renders");
            let plain_aliases = alias_energy(&plain[4_800..]);
            let oversampled_aliases = alias_energy(&oversampled[4_800..]);
            assert!(
                oversampled_aliases < plain_aliases * 0.1,
                "{topology:?}: {plain_aliases} -> {oversampled_aliases}"
            );
        }
    }

    #[test]
    fn full_mix_outputs_only_the_shaped_signal() {
        let mut drive = runtime(
            DriveTopologyDefinition::SoftClip,
            OversamplingModeDefinition::None,
            9_600,
        );
        let mut buffer = sine(1_000.0, 9_600, SAMPLE_RATE, 0.5, 0.0);
        drive
            .process_mono(span(0.0), span(1.0), &mut buffer)
            .expect("drive renders");

        let peak = buffer[4_800..]
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        let expected = 0.5_f32.tanh() / 1.0_f32.tanh();
        assert!(
            (peak - expected).abs() < expected * 0.02,
            "peak {peak}, expected {expected}"
        );
    }

    #[test]
    fn tube_stage_leaves_no_dc_offset() {
        let input = sine(440.0, 48_000, SAMPLE_RATE, 0.5, 0.0);
        let mut buffer = input;
        runtime(
            DriveTopologyDefinition::Tube,
            OversamplingModeDefinition::X2,
            48_000,
        )
        .process_mono(span(0.8), span(1.0), &mut buffer)
        .expect("tube drive renders");
        #[allow(clippy::cast_precision_loss)]
        let mean = buffer[36_000..].iter().sum::<f32>() / 12_000.0;
        assert!(mean.abs() < 1.0e-4, "dc offset {mean}");
    }

    #[test]
    fn process_is_block_size_independent_and_deterministic() {
        #[allow(clippy::cast_precision_loss)]
        let input: Vec<f32> = (0..256)
            .map(|index| (index as f32 * 0.23).sin() * 0.3)
            .collect();
        let amount = ValueSpan::linear(0.0, 1.0);
        let mix = ValueSpan::linear(0.2, 0.9);
        assert_block_size_and_reset_determinism(
            &input,
            &[1, 16, 32, 128],
            1.0e-5,
            |block_size| {
                runtime(
                    DriveTopologyDefinition::HardClip,
                    OversamplingModeDefinition::X4,
                    block_size,
                )
            },
            |runtime, buffer, offset, frames| {
                let end = offset + buffer.len();
                runtime
                    .process_mono(
                        subspan(amount, offset, end, frames),
                        subspan(mix, offset, end, frames),
                        buffer,
                    )
                    .expect("drive renders");
            },
            DriveRuntime::reset,
        );
    }
}
