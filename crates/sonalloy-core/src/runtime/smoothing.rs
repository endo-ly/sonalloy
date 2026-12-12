/// A fixed-rate scalar smoother used for pitch glide and linear parameter ramps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Smoother {
    start: f32,
    current: f32,
    target: f32,
    total: usize,
    elapsed: usize,
    remaining: usize,
}

/// Convergence threshold at which a smoother snaps to its target.
const SNAP_EPSILON: f32 = 1.0e-6;

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn rounded_frame_count(seconds: f64) -> usize {
    seconds.max(0.0).round() as usize
}

impl Smoother {
    pub(crate) fn new(value: f32) -> Self {
        Self {
            start: value,
            current: value,
            target: value,
            total: 0,
            elapsed: 0,
            remaining: 0,
        }
    }

    pub(crate) fn reset(&mut self, value: f32) {
        self.start = value;
        self.current = value;
        self.target = value;
        self.total = 0;
        self.elapsed = 0;
        self.remaining = 0;
    }

    pub(crate) fn set_target(&mut self, target: f32, frames: usize) {
        self.start = self.current;
        self.target = target;
        self.total = frames;
        self.elapsed = 0;
        self.remaining = frames;
        if frames == 0 {
            self.current = target;
        }
    }

    pub(crate) fn current(&self) -> f32 {
        self.current
    }

    pub(crate) fn span(&mut self, frames: usize) -> (f32, f32) {
        let start = self.current;
        if frames == 0 {
            return (start, start);
        }
        let advance = frames.min(self.remaining);
        if advance == 0 {
            return (start, start);
        }
        self.elapsed += advance;
        let end = self.value_at(self.elapsed);
        self.current = if advance == self.remaining {
            self.target
        } else {
            end
        };
        self.remaining -= advance;
        (start, self.current)
    }

    pub(crate) fn frames_until_target(&self) -> Option<usize> {
        (self.remaining != 0).then_some(self.remaining)
    }

    #[allow(clippy::cast_precision_loss)]
    fn value_at(&self, elapsed: usize) -> f32 {
        if self.total == 0 {
            return self.target;
        }
        let ratio = elapsed.min(self.total) as f64 / self.total as f64;
        #[allow(clippy::cast_possible_truncation)]
        let value = (f64::from(self.start) * (1.0 - ratio) + f64::from(self.target) * ratio) as f32;
        value
    }
}

/// A first-order IIR smoother with a sample-rate-independent time constant.
///
/// Advancing `N = N1 + N2` frames in one call yields exactly the same output as
/// advancing `N1` then `N2`, because the remaining distance to the target is
/// multiplied by `alpha^N`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ExponentialSmoother {
    current: f32,
    target: f32,
    alpha: f64,
    active: bool,
}

impl ExponentialSmoother {
    pub(crate) fn new(value: f32) -> Self {
        Self {
            current: value,
            target: value,
            alpha: 0.0,
            active: false,
        }
    }

    pub(crate) fn reset(&mut self, value: f32) {
        *self = Self::new(value);
    }

    pub(crate) fn set_target_tau(&mut self, target: f32, tau_seconds: f64, sample_rate: f64) {
        if tau_seconds <= 0.0 || (target - self.current).abs() <= SNAP_EPSILON {
            self.reset(target);
            return;
        }
        self.target = target;
        self.alpha = (-1.0 / (sample_rate * tau_seconds)).exp();
        self.active = true;
    }

    pub(crate) fn current(&self) -> f32 {
        self.current
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn span(&mut self, frames: usize) -> (f32, f32) {
        let start = self.current;
        if !self.active || frames == 0 {
            return (start, start);
        }
        let decay = self.alpha.powi(i32::try_from(frames).unwrap_or(i32::MAX));
        #[allow(clippy::cast_possible_truncation)]
        let next = (f64::from(self.target)
            + (f64::from(self.current) - f64::from(self.target)) * decay) as f32;
        if (next - self.target).abs() <= SNAP_EPSILON {
            self.current = self.target;
            self.active = false;
        } else {
            self.current = next;
        }
        (start, self.current)
    }
}

/// Frames over which a nonlinear control is rendered as one linear segment.
pub(crate) const CONTROL_SEGMENT_FRAMES: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq)]
enum ParameterSmootherMode {
    Exponential(ExponentialSmoother),
    LinearRamp(Smoother),
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct LinearSegment {
    start: f32,
    end: f32,
    consumed: usize,
}

impl LinearSegment {
    fn current(&self) -> f32 {
        if self.consumed == 0 {
            return self.start;
        }
        #[allow(clippy::cast_precision_loss)]
        let position = self.consumed as f32 / CONTROL_SEGMENT_FRAMES as f32;
        self.start + (self.end - self.start) * position
    }
}

/// Renders a nonlinear control as a chain of fixed-length linear segments.
///
/// Segments are created only after the previous one is fully consumed, so a
/// block boundary that cuts a segment does not create a new knot.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct SpanSegmenter {
    segment: Option<LinearSegment>,
}

impl SpanSegmenter {
    pub(crate) fn reset(&mut self) {
        self.segment = None;
    }

    pub(crate) fn current(&self) -> Option<f32> {
        self.segment.map(|segment| segment.current())
    }

    pub(crate) fn span(
        &mut self,
        frames: usize,
        mut next_segment: impl FnMut() -> (f32, f32),
    ) -> (f32, f32) {
        debug_assert!(frames > 0);
        let start = if let Some(segment) = self.segment {
            segment.current()
        } else {
            let (start, end) = next_segment();
            self.segment = Some(LinearSegment {
                start,
                end,
                consumed: 0,
            });
            start
        };
        let mut value = start;
        let mut remaining = frames;
        while remaining > 0 {
            if self.segment.is_none() {
                let (start, end) = next_segment();
                self.segment = Some(LinearSegment {
                    start,
                    end,
                    consumed: 0,
                });
            }
            let segment = self.segment.as_mut().expect("segment is initialized");
            let consume = (CONTROL_SEGMENT_FRAMES - segment.consumed).min(remaining);
            segment.consumed += consume;
            remaining -= consume;
            value = segment.current();
            if segment.consumed == CONTROL_SEGMENT_FRAMES {
                self.segment = None;
            }
        }
        (start, value)
    }
}

/// Parameter base-value smoother that always reconnects from the current value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ParameterSmoother {
    mode: ParameterSmootherMode,
    segment: SpanSegmenter,
}

impl ParameterSmoother {
    pub(crate) fn new(value: f32) -> Self {
        Self {
            mode: ParameterSmootherMode::Exponential(ExponentialSmoother::new(value)),
            segment: SpanSegmenter::default(),
        }
    }

    pub(crate) fn reset(&mut self, value: f32) {
        self.mode = ParameterSmootherMode::Exponential(ExponentialSmoother::new(value));
        self.segment.reset();
    }

    pub(crate) fn current(&self) -> f32 {
        self.segment.current().unwrap_or(match self.mode {
            ParameterSmootherMode::Exponential(state) => state.current(),
            ParameterSmootherMode::LinearRamp(state) => state.current(),
        })
    }

    pub(crate) fn set_target_tau(&mut self, target: f32, tau_seconds: f64, sample_rate: f64) {
        let mut state = ExponentialSmoother::new(self.current());
        state.set_target_tau(target, tau_seconds, sample_rate);
        self.mode = ParameterSmootherMode::Exponential(state);
        self.segment.reset();
    }

    pub(crate) fn start_ramp_from_current(&mut self, to_normalized: f32, duration_frames: usize) {
        if duration_frames == 0 {
            self.mode = ParameterSmootherMode::Exponential(ExponentialSmoother::new(to_normalized));
            self.segment.reset();
            return;
        }
        let mut state = Smoother::new(self.current());
        state.set_target(to_normalized, duration_frames);
        self.mode = ParameterSmootherMode::LinearRamp(state);
        self.segment.reset();
    }

    pub(crate) fn frames_until_target(&self) -> Option<usize> {
        match self.mode {
            ParameterSmootherMode::Exponential(_) => None,
            ParameterSmootherMode::LinearRamp(state) => state.frames_until_target(),
        }
    }

    pub(crate) fn needs_sub_quantum(&self) -> bool {
        match self.mode {
            ParameterSmootherMode::Exponential(state) => state.is_active(),
            ParameterSmootherMode::LinearRamp(_) => false,
        }
    }

    pub(crate) fn span(&mut self, frames: usize) -> (f32, f32) {
        if frames == 0 {
            let current = self.current();
            return (current, current);
        }
        let Self { mode, segment } = self;
        match mode {
            ParameterSmootherMode::LinearRamp(state) => state.span(frames),
            ParameterSmootherMode::Exponential(state) => {
                segment.span(frames, || state.span(CONTROL_SEGMENT_FRAMES))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ExponentialSmoother, ParameterSmoother, Smoother};

    #[test]
    fn smoother_span_is_independent_of_partitioning() {
        let mut whole = Smoother::new(0.0);
        whole.set_target(1.0, 10);
        let whole_span = whole.span(10);

        let mut split = Smoother::new(0.0);
        split.set_target(1.0, 10);
        let first = split.span(3);
        let second = split.span(7);

        assert!((whole_span.0 - first.0).abs() < f32::EPSILON);
        assert!((whole_span.1 - second.1).abs() < f32::EPSILON);
        assert_eq!(split.remaining, 0);
    }

    #[test]
    fn exponential_smoother_matches_analytic_decay_across_splits() {
        let sample_rate = 1_000.0;
        let tau = 0.01;
        let mut whole = ExponentialSmoother::new(0.0);
        whole.set_target_tau(1.0, tau, sample_rate);
        let (_, whole_end) = whole.span(128);

        let mut split = ExponentialSmoother::new(0.0);
        split.set_target_tau(1.0, tau, sample_rate);
        for _ in 0..128 {
            split.span(1);
        }
        let split_end = split.current();

        let decay = (-(128.0_f64) / (sample_rate * tau)).exp();
        #[allow(clippy::cast_possible_truncation)]
        let analytic = (1.0 - decay) as f32;
        assert!((whole_end - analytic).abs() < 1.0e-5);
        assert!((whole_end - split_end).abs() < 1.0e-5);
    }

    #[test]
    fn parameter_smoother_reconnects_from_its_current_value() {
        let mut smoother = ParameterSmoother::new(0.0);
        smoother.start_ramp_from_current(1.0, 100);
        smoother.span(40);
        let current = smoother.current();
        assert!((current - 0.4).abs() < 1.0e-6);

        smoother.start_ramp_from_current(0.0, 100);
        let (start, _) = smoother.span(1);
        assert!((start - current).abs() < 1.0e-6);
    }
}
