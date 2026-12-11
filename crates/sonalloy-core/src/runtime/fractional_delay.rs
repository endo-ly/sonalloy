use crate::process::{ProcessError, ProcessorFailureKind};

use super::interpolation::cubic_interpolate;

use super::processor::biquad::flush_denormal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DelayInterpolationMode {
    Cubic,
    Thiran1,
    Thiran2,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FractionalDelayReader {
    mode: DelayInterpolationMode,
    y1: f32,
    y2: f32,
}

impl FractionalDelayReader {
    pub(crate) fn new(mode: DelayInterpolationMode) -> Self {
        Self {
            mode,
            y1: 0.0,
            y2: 0.0,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.y1 = 0.0;
        self.y2 = 0.0;
    }

    /// Effective phase delay of the selected allpass interpolation.
    ///
    /// Cubic interpolation reports `None` because its phase response is not
    /// modelled here.
    pub(crate) fn phase_delay(&self, delay_frames: f32, omega_rad: f64) -> Option<f64> {
        let terms = match self.mode {
            DelayInterpolationMode::Cubic => return None,
            DelayInterpolationMode::Thiran1 => thiran1_terms(delay_frames).ok()?,
            DelayInterpolationMode::Thiran2 => thiran2_terms(delay_frames).ok()?,
        };
        #[allow(clippy::cast_precision_loss)]
        let integer_delay = terms.integer_delay as f64;
        let phase_delay = if terms.second_order {
            allpass_phase_delay(
                &[terms.a2, terms.a1, 1.0],
                &[1.0, terms.a1, terms.a2],
                omega_rad,
            )
        } else {
            allpass_phase_delay(&[terms.a1, 1.0], &[1.0, terms.a1], omega_rad)
        };
        Some(integer_delay + phase_delay)
    }
}

struct ThiranTerms {
    integer_delay: usize,
    a1: f32,
    a2: f32,
    second_order: bool,
}

fn thiran1_terms(delay_frames: f32) -> Result<ThiranTerms, ProcessError> {
    if !delay_frames.is_finite() || delay_frames < 1.5 {
        return Err(invalid_state());
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let integer_delay = (delay_frames - 0.5).floor() as usize;
    #[allow(clippy::cast_precision_loss)]
    let fraction = delay_frames - integer_delay as f32;
    Ok(ThiranTerms {
        integer_delay,
        a1: (1.0 - fraction) / (1.0 + fraction),
        a2: 0.0,
        second_order: false,
    })
}

fn thiran2_terms(delay_frames: f32) -> Result<ThiranTerms, ProcessError> {
    if !delay_frames.is_finite() || delay_frames < 2.5 {
        return Err(invalid_state());
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let integer_delay = (delay_frames - 1.5).floor() as usize;
    #[allow(clippy::cast_precision_loss)]
    let fraction = delay_frames - integer_delay as f32;
    Ok(ThiranTerms {
        integer_delay,
        a1: -2.0 * (fraction - 2.0) / (fraction + 1.0),
        a2: (fraction - 1.0) * (fraction - 2.0) / ((fraction + 1.0) * (fraction + 2.0)),
        second_order: true,
    })
}

fn allpass_phase_delay(numerator: &[f32], denominator: &[f32], omega_rad: f64) -> f64 {
    let response = |coefficients: &[f32]| {
        let mut real = 0.0;
        let mut imaginary = 0.0;
        for (index, coefficient) in coefficients.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let phase = omega_rad * index as f64;
            real += f64::from(*coefficient) * phase.cos();
            imaginary -= f64::from(*coefficient) * phase.sin();
        }
        (real, imaginary)
    };
    let (numerator_real, numerator_imaginary) = response(numerator);
    let (denominator_real, denominator_imaginary) = response(denominator);
    let numerator_phase = numerator_imaginary.atan2(numerator_real);
    let denominator_phase = denominator_imaginary.atan2(denominator_real);
    (denominator_phase - numerator_phase) / omega_rad
}

pub(crate) struct FractionalDelayLine {
    buffer: Vec<f32>,
    write_position: usize,
}

impl FractionalDelayLine {
    pub(crate) fn new(max_delay_frames: usize) -> Self {
        Self {
            buffer: vec![0.0; max_delay_frames.saturating_add(6).max(12)],
            write_position: 0,
        }
    }

    pub(crate) fn read(&self, delay_frames: f32) -> Result<f32, ProcessError> {
        #[allow(clippy::cast_precision_loss)]
        let buffer_length = self.buffer.len() as f32;
        if !delay_frames.is_finite() || delay_frames < 0.0 || delay_frames + 2.0 >= buffer_length {
            return Err(ProcessError::ProcessorFailure {
                kind: ProcessorFailureKind::InvalidState,
            });
        }
        let length = self.buffer.len();
        // `write_position - delay_frames` may be just below an integer when the
        // delay is fractional. Keeping the buffer position as an integer and
        // carrying only the interpolation fraction avoids rounding a wrapped
        // float up to `length`.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let delay_ceiling = delay_frames.ceil() as usize;
        #[allow(clippy::cast_precision_loss)]
        let fraction = delay_ceiling as f32 - delay_frames;
        let index = (self.write_position + length - delay_ceiling % length) % length;
        let p0 = self.buffer[(index + length - 1) % length];
        let p1 = self.buffer[index];
        let p2 = self.buffer[(index + 1) % length];
        let p3 = self.buffer[(index + 2) % length];
        let value = cubic_interpolate(p0, p1, p2, p3, fraction);
        if value.is_finite() {
            Ok(value)
        } else {
            Err(ProcessError::ProcessorFailure {
                kind: ProcessorFailureKind::NonFinite,
            })
        }
    }

    /// Read one fixed integer-lag sample from the written history.
    pub(crate) fn read_tap(&self, delay_frames: usize) -> Result<f32, ProcessError> {
        let length = self.buffer.len();
        if delay_frames == 0 || delay_frames >= length {
            return Err(invalid_state());
        }
        let index = (self.write_position + length - delay_frames) % length;
        finite(self.buffer[index])
    }

    pub(crate) fn read_with(
        &self,
        reader: &mut FractionalDelayReader,
        delay_frames: f32,
    ) -> Result<f32, ProcessError> {
        match reader.mode {
            DelayInterpolationMode::Cubic => self.read(delay_frames),
            DelayInterpolationMode::Thiran1 => self.read_thiran1(reader, delay_frames),
            DelayInterpolationMode::Thiran2 => self.read_thiran2(reader, delay_frames),
        }
    }

    fn read_thiran1(
        &self,
        reader: &mut FractionalDelayReader,
        delay_frames: f32,
    ) -> Result<f32, ProcessError> {
        let length = self.buffer.len();
        let limit = length.saturating_sub(2);
        let terms = thiran1_terms(delay_frames)?;
        if terms.integer_delay < 1 || terms.integer_delay >= limit {
            return Err(invalid_state());
        }
        let x0 = self.sample_at(terms.integer_delay);
        let x1 = self.sample_at(terms.integer_delay + 1);
        let output = flush_denormal(terms.a1 * x0 + x1 - terms.a1 * reader.y1);
        reader.y1 = output;
        finite(output)
    }

    fn read_thiran2(
        &self,
        reader: &mut FractionalDelayReader,
        delay_frames: f32,
    ) -> Result<f32, ProcessError> {
        let length = self.buffer.len();
        let limit = length.saturating_sub(3);
        let terms = thiran2_terms(delay_frames)?;
        if terms.integer_delay < 1 || terms.integer_delay >= limit {
            return Err(invalid_state());
        }
        let x0 = self.sample_at(terms.integer_delay);
        let x1 = self.sample_at(terms.integer_delay + 1);
        let x2 = self.sample_at(terms.integer_delay + 2);
        let output = flush_denormal(
            terms.a2 * x0 + terms.a1 * x1 + x2 - terms.a1 * reader.y1 - terms.a2 * reader.y2,
        );
        reader.y2 = reader.y1;
        reader.y1 = output;
        finite(output)
    }

    fn sample_at(&self, lag: usize) -> f32 {
        let length = self.buffer.len();
        self.buffer[(self.write_position + length - lag % length) % length]
    }

    pub(crate) fn write(&mut self, value: f32) -> Result<(), ProcessError> {
        if !value.is_finite() {
            return Err(ProcessError::ProcessorFailure {
                kind: ProcessorFailureKind::NonFinite,
            });
        }
        self.buffer[self.write_position] = value;
        self.write_position = (self.write_position + 1) % self.buffer.len();
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.write_position = 0;
    }

    pub(crate) fn capacity(&self) -> usize {
        self.buffer.len()
    }
}

fn invalid_state() -> ProcessError {
    ProcessError::ProcessorFailure {
        kind: ProcessorFailureKind::InvalidState,
    }
}

fn finite(value: f32) -> Result<f32, ProcessError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(ProcessError::ProcessorFailure {
            kind: ProcessorFailureKind::NonFinite,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{DelayInterpolationMode, FractionalDelayLine, FractionalDelayReader};

    #[test]
    fn integer_delay_reads_the_written_impulse() {
        for mode in [
            DelayInterpolationMode::Cubic,
            DelayInterpolationMode::Thiran1,
            DelayInterpolationMode::Thiran2,
        ] {
            let mut line = FractionalDelayLine::new(8);
            let mut reader = FractionalDelayReader::new(mode);
            line.write(1.0).expect("write impulse");
            let delay = match mode {
                DelayInterpolationMode::Cubic => 1.0,
                DelayInterpolationMode::Thiran1 => 2.0,
                DelayInterpolationMode::Thiran2 => 3.0,
            };
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            for _ in 1..delay as usize {
                line.write(0.0).expect("advance delay line");
            }
            let value = line.read_with(&mut reader, delay).expect("read delay");
            assert!(
                (value - 1.0).abs() < 1.0e-6,
                "{mode:?} delay={delay} value={value}"
            );
        }
    }

    #[test]
    fn thiran_fractional_delays_keep_amplitude_flat() {
        for (mode, delay) in [
            (DelayInterpolationMode::Thiran1, 2.5_f32),
            (DelayInterpolationMode::Thiran1, 3.7_f32),
            (DelayInterpolationMode::Thiran2, 2.5_f32),
            (DelayInterpolationMode::Thiran2, 4.3_f32),
        ] {
            for frequency in [100.0_f32, 1_000.0, 8_000.0, 16_000.0] {
                let mut line = FractionalDelayLine::new(32);
                let mut reader = FractionalDelayReader::new(mode);
                let frames = 4_096;
                let mut input_energy = 0.0;
                let mut output_energy = 0.0;
                for index in 0..frames {
                    #[allow(clippy::cast_precision_loss)]
                    let phase = std::f32::consts::TAU * frequency * index as f32 / 48_000.0;
                    let input = phase.sin();
                    line.write(input).expect("write sine");
                    let output = line.read_with(&mut reader, delay).expect("fractional read");
                    if index >= 2_048 {
                        input_energy += input * input;
                        output_energy += output * output;
                    }
                }
                let deviation_db = 10.0 * (output_energy / input_energy).log10();
                assert!(
                    deviation_db.abs() < 0.05,
                    "{mode:?} delay={delay} frequency={frequency} deviation={deviation_db} dB"
                );
            }
        }
    }

    #[test]
    fn thiran_ranges_reject_unstable_delays() {
        let line = FractionalDelayLine::new(32);
        let mut reader = FractionalDelayReader::new(DelayInterpolationMode::Thiran1);
        assert!(line.read_with(&mut reader, 1.4).is_err());
        let mut reader = FractionalDelayReader::new(DelayInterpolationMode::Thiran2);
        assert!(line.read_with(&mut reader, 2.4).is_err());
    }

    #[test]
    fn reset_clears_the_line_and_reader_history() {
        let mut line = FractionalDelayLine::new(8);
        let mut reader = FractionalDelayReader::new(DelayInterpolationMode::Thiran2);
        line.write(1.0).expect("write impulse");
        line.read_with(&mut reader, 3.5).expect("read impulse");
        line.reset();
        reader.reset();
        assert!(
            line.read_with(&mut reader, 3.5)
                .expect("read reset line")
                .abs()
                < 1.0e-6
        );
    }

    #[test]
    fn integer_tap_reads_the_written_history() {
        let mut line = FractionalDelayLine::new(8);
        line.write(1.0).expect("write first sample");
        line.write(0.5).expect("write second sample");
        assert!((line.read_tap(1).expect("tap one") - 0.5).abs() < 1.0e-6);
        assert!((line.read_tap(2).expect("tap two") - 1.0).abs() < 1.0e-6);
        assert!(line.read_tap(0).is_err());
        assert!(line.read_tap(line.capacity()).is_err());
    }

    #[test]
    fn fractional_reads_wrap_without_exposing_the_buffer_length() {
        let mut line = FractionalDelayLine::new(8);
        let mut reader = FractionalDelayReader::new(DelayInterpolationMode::Cubic);
        for value in 0..line.capacity() {
            #[allow(clippy::cast_precision_loss)]
            let value = value as f32;
            line.write(value).expect("write sample");
        }

        for delay in [f32::EPSILON, 0.0, 0.25, 0.5, 0.75, 1.0, 7.0, 7.25] {
            let value = line.read_with(&mut reader, delay).expect("boundary read");
            assert!(value.is_finite(), "delay {delay} returned {value}");
        }
    }
}
