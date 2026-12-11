use std::sync::Arc;

use realfft::{ComplexToReal, RealFftPlanner, RealToComplex, num_complex::Complex};

use crate::compiler::convolution::{
    CONVOLUTION_DIRECT_TAPS, PreparedConvolutionDirect, PreparedConvolutionIr,
    PreparedConvolutionStage, PreparedConvolutionStageSpectra,
};
use crate::process::{ProcessError, ProcessorFailureKind};

use super::ValueSpan;

pub(crate) struct ConvolutionRuntime {
    ir: Arc<PreparedConvolutionIr>,
    direct_left: DirectFir,
    direct_right: DirectFir,
    stages: Box<[ConvolutionStageRuntime]>,
}

struct DirectFir {
    history: [f32; CONVOLUTION_DIRECT_TAPS],
    position: usize,
}

struct ConvolutionStageRuntime {
    block_size: usize,
    fft_size: usize,
    ir_offset: usize,
    partition_count: usize,
    bin_count: usize,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    input_left: Vec<f32>,
    input_right: Vec<f32>,
    input_count: usize,
    history_left: Vec<Box<[Complex<f32>]>>,
    history_right: Vec<Box<[Complex<f32>]>>,
    history_position: usize,
    accumulated_left: Vec<Complex<f32>>,
    accumulated_right: Vec<Complex<f32>>,
    delayed_products_done: usize,
    pending_left: Vec<f32>,
    pending_right: Vec<f32>,
    pending_cursor: usize,
    forward_input: Vec<f32>,
    fft_left: Vec<Complex<f32>>,
    fft_right: Vec<Complex<f32>>,
    inverse_output: Vec<f32>,
    scratch: Vec<Complex<f32>>,
}

impl ConvolutionRuntime {
    pub(crate) fn new(
        ir: Arc<PreparedConvolutionIr>,
        sample_rate: f32,
    ) -> Result<Self, ProcessError> {
        if ir.prepared_frames == 0
            || ir.stages.is_empty()
            || !sample_rate.is_finite()
            || (ir.sample_rate - f64::from(sample_rate)).abs() > 0.01
        {
            return Err(invalid_state());
        }
        let mut stages = Vec::with_capacity(ir.stages.len());
        for stage in &ir.stages {
            stages.push(ConvolutionStageRuntime::new(stage)?);
        }
        Ok(Self {
            ir,
            direct_left: DirectFir::new(),
            direct_right: DirectFir::new(),
            stages: stages.into_boxed_slice(),
        })
    }

    pub(crate) fn process(
        &mut self,
        gain_db: ValueSpan,
        mix: ValueSpan,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), ProcessError> {
        if left.len() != right.len() {
            return Err(invalid_state());
        }
        for index in 0..left.len() {
            let gain = 10.0_f32.powf(gain_db.value_at(index, left.len()) / 20.0);
            let mix = mix.value_at(index, left.len());
            if !gain.is_finite() || !mix.is_finite() {
                return Err(non_finite());
            }
            let dry_left = left[index];
            let dry_right = right[index];
            if !dry_left.is_finite() || !dry_right.is_finite() {
                return Err(non_finite());
            }
            self.direct_left.push(dry_left);
            self.direct_right.push(dry_right);
            let (mut wet_left, mut wet_right) = self.direct_output();
            for stage in 0..self.stages.len() {
                let (stage_left, stage_right) = self.stages[stage].process_sample(
                    dry_left,
                    dry_right,
                    &self.ir.stages[stage],
                )?;
                wet_left += stage_left;
                wet_right += stage_right;
            }
            left[index] = dry_left * (1.0 - mix) + wet_left * gain * mix;
            right[index] = dry_right * (1.0 - mix) + wet_right * gain * mix;
            if !left[index].is_finite() || !right[index].is_finite() {
                return Err(non_finite());
            }
        }
        Ok(())
    }

    fn direct_output(&self) -> (f32, f32) {
        let mut left = 0.0;
        let mut right = 0.0;
        match &self.ir.direct {
            PreparedConvolutionDirect::Mono(coefficients) => {
                for tap in 0..CONVOLUTION_DIRECT_TAPS {
                    left += coefficients[tap] * self.direct_left.sample(tap);
                    right += coefficients[tap] * self.direct_right.sample(tap);
                }
            }
            PreparedConvolutionDirect::Stereo {
                left: left_coefficients,
                right: right_coefficients,
            } => {
                for tap in 0..CONVOLUTION_DIRECT_TAPS {
                    left += left_coefficients[tap] * self.direct_left.sample(tap);
                    right += right_coefficients[tap] * self.direct_right.sample(tap);
                }
            }
            PreparedConvolutionDirect::TrueStereo { ll, lr, rl, rr } => {
                for tap in 0..CONVOLUTION_DIRECT_TAPS {
                    let input_left = self.direct_left.sample(tap);
                    let input_right = self.direct_right.sample(tap);
                    left += ll[tap] * input_left + rl[tap] * input_right;
                    right += lr[tap] * input_left + rr[tap] * input_right;
                }
            }
        }
        (left, right)
    }

    pub(crate) fn reset(&mut self) {
        self.direct_left.reset();
        self.direct_right.reset();
        for stage in &mut self.stages {
            stage.reset();
        }
    }
}

impl DirectFir {
    fn new() -> Self {
        Self {
            history: [0.0; CONVOLUTION_DIRECT_TAPS],
            position: 0,
        }
    }

    fn push(&mut self, input: f32) {
        self.history[self.position] = input;
        self.position = (self.position + 1) % CONVOLUTION_DIRECT_TAPS;
    }

    fn sample(&self, lag: usize) -> f32 {
        self.history[(self.position + CONVOLUTION_DIRECT_TAPS - 1 - lag) % CONVOLUTION_DIRECT_TAPS]
    }

    fn reset(&mut self) {
        self.history.fill(0.0);
        self.position = 0;
    }
}

impl ConvolutionStageRuntime {
    fn new(stage: &PreparedConvolutionStage) -> Result<Self, ProcessError> {
        let partition_count = stage.partition_count();
        if stage.block_size == 0
            || stage.fft_size != stage.block_size * 2
            || stage.ir_offset < stage.block_size
            || !stage_spectra_lengths_match(&stage.spectra, partition_count)
        {
            return Err(invalid_state());
        }
        let bin_count = stage.fft_size / 2 + 1;
        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(stage.fft_size);
        let inverse = planner.plan_fft_inverse(stage.fft_size);
        let scratch_len = forward.get_scratch_len().max(inverse.get_scratch_len());
        Ok(Self {
            block_size: stage.block_size,
            fft_size: stage.fft_size,
            ir_offset: stage.ir_offset,
            partition_count,
            bin_count,
            forward,
            inverse,
            input_left: vec![0.0; stage.block_size],
            input_right: vec![0.0; stage.block_size],
            input_count: 0,
            history_left: vec![
                vec![Complex::new(0.0, 0.0); bin_count].into_boxed_slice();
                partition_count
            ],
            history_right: vec![
                vec![Complex::new(0.0, 0.0); bin_count].into_boxed_slice();
                partition_count
            ],
            history_position: 0,
            accumulated_left: vec![Complex::new(0.0, 0.0); bin_count],
            accumulated_right: vec![Complex::new(0.0, 0.0); bin_count],
            delayed_products_done: 0,
            pending_left: vec![0.0; stage.ir_offset + stage.block_size],
            pending_right: vec![0.0; stage.ir_offset + stage.block_size],
            pending_cursor: 0,
            forward_input: vec![0.0; stage.fft_size],
            fft_left: vec![Complex::new(0.0, 0.0); bin_count],
            fft_right: vec![Complex::new(0.0, 0.0); bin_count],
            inverse_output: vec![0.0; stage.fft_size],
            scratch: vec![Complex::new(0.0, 0.0); scratch_len],
        })
    }

    fn process_sample(
        &mut self,
        input_left: f32,
        input_right: f32,
        stage: &PreparedConvolutionStage,
    ) -> Result<(f32, f32), ProcessError> {
        if self.partition_count == 0 {
            return Ok((0.0, 0.0));
        }
        let output_left = self.pending_left[self.pending_cursor];
        let output_right = self.pending_right[self.pending_cursor];
        self.pending_left[self.pending_cursor] = 0.0;
        self.pending_right[self.pending_cursor] = 0.0;
        self.pending_cursor = (self.pending_cursor + 1) % self.pending_left.len();

        self.input_left[self.input_count] = input_left;
        self.input_right[self.input_count] = input_right;
        self.input_count += 1;
        self.accumulate_delayed_products(stage);
        if self.input_count == self.block_size {
            self.compute_block(stage)?;
        }
        if output_left.is_finite() && output_right.is_finite() {
            Ok((output_left, output_right))
        } else {
            Err(non_finite())
        }
    }

    fn accumulate_delayed_products(&mut self, stage: &PreparedConvolutionStage) {
        let product_units = self.partition_count.saturating_sub(1) * self.bin_count;
        if product_units == 0 {
            return;
        }
        let due = (self.input_count * product_units).div_ceil(self.block_size);
        while self.delayed_products_done < due {
            let partition = 1 + self.delayed_products_done / self.bin_count;
            let bin = self.delayed_products_done % self.bin_count;
            let history_index =
                (self.history_position + self.partition_count - partition) % self.partition_count;
            let input_left = self.history_left[history_index][bin];
            let input_right = self.history_right[history_index][bin];
            let (left_product, right_product) =
                product_at(&stage.spectra, partition, bin, input_left, input_right);
            self.accumulated_left[bin] += left_product;
            self.accumulated_right[bin] += right_product;
            self.delayed_products_done += 1;
        }
    }

    fn compute_block(&mut self, stage: &PreparedConvolutionStage) -> Result<(), ProcessError> {
        self.forward_channel(false)?;
        self.forward_channel(true)?;
        self.history_left[self.history_position].copy_from_slice(&self.fft_left);
        self.history_right[self.history_position].copy_from_slice(&self.fft_right);
        for bin in 0..self.bin_count {
            let (left_product, right_product) = product_at(
                &stage.spectra,
                0,
                bin,
                self.fft_left[bin],
                self.fft_right[bin],
            );
            self.accumulated_left[bin] += left_product;
            self.accumulated_right[bin] += right_product;
        }

        let output_start = self.pending_cursor + (self.ir_offset - self.block_size);
        self.inverse
            .process_with_scratch(
                &mut self.accumulated_left,
                &mut self.inverse_output,
                &mut self.scratch,
            )
            .map_err(|_| invalid_state())?;
        self.accumulate_inverse(output_start, false);
        self.inverse
            .process_with_scratch(
                &mut self.accumulated_right,
                &mut self.inverse_output,
                &mut self.scratch,
            )
            .map_err(|_| invalid_state())?;
        self.accumulate_inverse(output_start, true);

        self.accumulated_left.fill(Complex::new(0.0, 0.0));
        self.accumulated_right.fill(Complex::new(0.0, 0.0));
        self.delayed_products_done = 0;
        self.input_count = 0;
        self.history_position = (self.history_position + 1) % self.partition_count;
        if self.pending_left.iter().all(|sample| sample.is_finite())
            && self.pending_right.iter().all(|sample| sample.is_finite())
        {
            Ok(())
        } else {
            Err(non_finite())
        }
    }

    fn forward_channel(&mut self, right: bool) -> Result<(), ProcessError> {
        let input = if right {
            &self.input_right
        } else {
            &self.input_left
        };
        self.forward_input[..self.block_size].copy_from_slice(input);
        self.forward_input[self.block_size..].fill(0.0);
        let output = if right {
            &mut self.fft_right
        } else {
            &mut self.fft_left
        };
        self.forward
            .process_with_scratch(&mut self.forward_input, output, &mut self.scratch)
            .map_err(|_| invalid_state())
    }

    fn accumulate_inverse(&mut self, start: usize, right: bool) {
        #[allow(clippy::cast_precision_loss)]
        let normalization = self.fft_size as f32;
        let (pending, output) = if right {
            (&mut self.pending_right, &self.inverse_output)
        } else {
            (&mut self.pending_left, &self.inverse_output)
        };
        for (index, sample) in output.iter().enumerate() {
            let target = (start + index) % pending.len();
            pending[target] += sample / normalization;
        }
    }

    fn reset(&mut self) {
        self.input_left.fill(0.0);
        self.input_right.fill(0.0);
        self.input_count = 0;
        for partition in &mut self.history_left {
            partition.fill(Complex::new(0.0, 0.0));
        }
        for partition in &mut self.history_right {
            partition.fill(Complex::new(0.0, 0.0));
        }
        self.history_position = 0;
        self.accumulated_left.fill(Complex::new(0.0, 0.0));
        self.accumulated_right.fill(Complex::new(0.0, 0.0));
        self.delayed_products_done = 0;
        self.pending_left.fill(0.0);
        self.pending_right.fill(0.0);
        self.pending_cursor = 0;
        self.forward_input.fill(0.0);
        self.fft_left.fill(Complex::new(0.0, 0.0));
        self.fft_right.fill(Complex::new(0.0, 0.0));
        self.inverse_output.fill(0.0);
        self.scratch.fill(Complex::new(0.0, 0.0));
    }
}

fn stage_spectra_lengths_match(
    spectra: &PreparedConvolutionStageSpectra,
    partition_count: usize,
) -> bool {
    match spectra {
        PreparedConvolutionStageSpectra::Mono(partitions) => partitions.len() == partition_count,
        PreparedConvolutionStageSpectra::Stereo { left, right } => {
            left.len() == partition_count && right.len() == partition_count
        }
        PreparedConvolutionStageSpectra::TrueStereo { ll, lr, rl, rr } => {
            ll.len() == partition_count
                && lr.len() == partition_count
                && rl.len() == partition_count
                && rr.len() == partition_count
        }
    }
}

fn product_at(
    spectra: &PreparedConvolutionStageSpectra,
    partition: usize,
    bin: usize,
    input_left: Complex<f32>,
    input_right: Complex<f32>,
) -> (Complex<f32>, Complex<f32>) {
    match spectra {
        PreparedConvolutionStageSpectra::Mono(partitions) => {
            let response = partitions[partition][bin];
            (input_left * response, input_right * response)
        }
        PreparedConvolutionStageSpectra::Stereo { left, right } => (
            input_left * left[partition][bin],
            input_right * right[partition][bin],
        ),
        PreparedConvolutionStageSpectra::TrueStereo { ll, lr, rl, rr } => (
            input_left * ll[partition][bin] + input_right * rl[partition][bin],
            input_left * lr[partition][bin] + input_right * rr[partition][bin],
        ),
    }
}

fn invalid_state() -> ProcessError {
    ProcessError::ProcessorFailure {
        kind: ProcessorFailureKind::InvalidState,
    }
}

fn non_finite() -> ProcessError {
    ProcessError::ProcessorFailure {
        kind: ProcessorFailureKind::NonFinite,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::ConvolutionRuntime;
    use crate::asset::{PreparedConvolutionAsset, PreparedConvolutionChannels, SampleMetadata};
    use crate::compiler::convolution::{PreparedConvolutionIr, prepare_convolution_ir};
    use crate::runtime::modulation::ValueSpan;

    fn asset(channels: PreparedConvolutionChannels, frames: usize) -> PreparedConvolutionAsset {
        PreparedConvolutionAsset {
            sample_rate: 48_000.0,
            frames,
            source_metadata: SampleMetadata {
                source_sample_rate: 48_000,
                source_channels: match channels {
                    PreparedConvolutionChannels::Mono { .. } => 1,
                    PreparedConvolutionChannels::Stereo { .. } => 2,
                    PreparedConvolutionChannels::Quad { .. } => 4,
                },
                bits_per_sample: Some(32),
                source_frames: frames,
            },
            channels,
        }
    }

    fn mono(samples: Vec<f32>) -> PreparedConvolutionChannels {
        PreparedConvolutionChannels::Mono {
            samples: Arc::from(samples),
        }
    }

    fn prepared(
        channels: PreparedConvolutionChannels,
        frames: usize,
    ) -> Arc<PreparedConvolutionIr> {
        Arc::new(
            prepare_convolution_ir(&asset(channels, frames))
                .expect("convolution response prepares"),
        )
    }

    fn span(value: f32) -> ValueSpan {
        ValueSpan::linear(value, value)
    }

    fn process(runtime: &mut ConvolutionRuntime, left: &mut [f32], right: &mut [f32], mix: f32) {
        runtime
            .process(span(0.0), span(mix), left, right)
            .expect("convolution processes");
    }

    #[test]
    fn direct_tap_has_zero_latency() {
        let ir = prepared(mono(vec![1.0, 0.5]), 2);
        let mut runtime = ConvolutionRuntime::new(ir, 48_000.0).expect("convolution prepares");
        let mut left = vec![0.0; 8];
        let mut right = vec![0.0; 8];
        left[0] = 1.0;
        right[0] = 1.0;
        process(&mut runtime, &mut left, &mut right, 1.0);
        assert!((left[0] - 1.0).abs() < 1.0e-6);
        assert!((left[1] - 0.5).abs() < 1.0e-6);
        assert!((right[0] - 1.0).abs() < 1.0e-6);
        assert!((right[1] - 0.5).abs() < 1.0e-6);
    }

    #[test]
    fn non_uniform_partitions_match_sparse_linear_convolution() {
        let frames = 20_000;
        let impulse_response: Vec<f32> = (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let value = (index % 17) as f32 / 170.0 - 0.04;
                if index == 0 { 0.9 } else { value * 0.01 }
            })
            .collect();
        let ir = prepared(mono(impulse_response.clone()), frames);
        let mut runtime = ConvolutionRuntime::new(ir, 48_000.0).expect("convolution prepares");
        let input_frames = 24_000;
        let mut left = vec![0.0; input_frames];
        let mut right = vec![0.0; input_frames];
        let impulses = [(0_usize, 1.0_f32), (1_000, -0.5), (17_000, 0.25)];
        for (position, gain) in impulses {
            left[position] = gain;
            right[position] = gain;
        }
        process(&mut runtime, &mut left, &mut right, 1.0);

        for index in 0..input_frames {
            let mut expected = 0.0;
            for (position, gain) in impulses {
                if let Some(ir_index) = index.checked_sub(position)
                    && ir_index < frames
                {
                    expected += gain * impulse_response[ir_index];
                }
            }
            assert!(
                (left[index] - expected).abs() < 1.0e-4,
                "sample {index}: {} != {expected}",
                left[index]
            );
            assert!((right[index] - left[index]).abs() < 1.0e-6);
        }
    }

    #[test]
    fn true_stereo_matrix_routes_each_channel_independently() {
        let frames = 18_001;
        let zero = || vec![0.0_f32; frames];
        let mut ll = zero();
        let mut lr = zero();
        let mut rl = zero();
        let mut rr = zero();
        ll[0] = 1.0;
        lr[1_000] = 0.5;
        rl[100] = 0.25;
        rr[18_000] = 0.75;
        let ir = prepared(
            PreparedConvolutionChannels::Quad {
                ll: Arc::from(ll),
                lr: Arc::from(lr),
                rl: Arc::from(rl),
                rr: Arc::from(rr),
            },
            frames,
        );

        let mut left_runtime =
            ConvolutionRuntime::new(Arc::clone(&ir), 48_000.0).expect("convolution prepares");
        let mut left = vec![0.0; 18_100];
        let mut right = vec![0.0; 18_100];
        left[0] = 1.0;
        process(&mut left_runtime, &mut left, &mut right, 1.0);
        assert!((left[0] - 1.0).abs() < 1.0e-5);
        assert!((right[1_000] - 0.5).abs() < 1.0e-5);
        assert!(left[100].abs() < 1.0e-5);

        let mut right_runtime =
            ConvolutionRuntime::new(Arc::clone(&ir), 48_000.0).expect("convolution prepares");
        let mut left = vec![0.0; 18_100];
        let mut right = vec![0.0; 18_100];
        right[0] = 1.0;
        process(&mut right_runtime, &mut left, &mut right, 1.0);
        assert!((left[100] - 0.25).abs() < 1.0e-5);
        assert!((right[18_000] - 0.75).abs() < 1.0e-5);
        assert!(right[1_000].abs() < 1.0e-5);
    }

    #[test]
    fn block_partitioning_and_reset_do_not_change_the_output() {
        let frames = 3_000;
        let samples: Vec<f32> = (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                #[allow(clippy::cast_precision_loss)]
                {
                    let value = (index % 13) as f32 / 130.0 - 0.05;
                    value * (-(index as f32) / 1_000.0).exp()
                }
            })
            .collect();
        let ir = prepared(mono(samples), frames);
        let mut input_left = vec![0.0; 4_096];
        let mut input_right = vec![0.0; 4_096];
        input_left[0] = 1.0;
        input_left[333] = -0.25;
        input_right[17] = 0.5;
        let mut whole =
            ConvolutionRuntime::new(Arc::clone(&ir), 48_000.0).expect("convolution prepares");
        let mut whole_left = input_left.clone();
        let mut whole_right = input_right.clone();
        process(&mut whole, &mut whole_left, &mut whole_right, 0.8);

        for chunk in [1, 17, 32, 256, 1_024] {
            let mut split =
                ConvolutionRuntime::new(Arc::clone(&ir), 48_000.0).expect("convolution prepares");
            let mut split_left = input_left.clone();
            let mut split_right = input_right.clone();
            for (left, right) in split_left
                .chunks_mut(chunk)
                .zip(split_right.chunks_mut(chunk))
            {
                process(&mut split, left, right, 0.8);
            }
            assert_eq!(whole_left, split_left, "chunk {chunk} differs");
            assert_eq!(whole_right, split_right, "chunk {chunk} differs");
        }

        whole.reset();
        let mut reset_left = input_left;
        let mut reset_right = input_right;
        process(&mut whole, &mut reset_left, &mut reset_right, 0.8);
        assert_eq!(whole_left, reset_left);
        assert_eq!(whole_right, reset_right);
    }

    #[test]
    fn realtime_processing_does_not_allocate() {
        let frames = 5_000;
        let samples: Vec<f32> = (0..frames)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                {
                    (index % 23) as f32 / 230.0
                }
            })
            .collect();
        let ir = prepared(mono(samples), frames);
        let mut runtime = ConvolutionRuntime::new(ir, 48_000.0).expect("convolution prepares");
        let mut left = vec![0.0; 512];
        let mut right = vec![0.0; 512];
        process(&mut runtime, &mut left, &mut right, 1.0);
        let allocations = crate::test_allocator::count_allocations(|| {
            process(&mut runtime, &mut left, &mut right, 1.0);
        });
        assert_eq!(allocations, 0);
    }
}
