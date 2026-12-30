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

/// Exponential time constant that settles within 5 % of a step after `seconds`.
pub(crate) fn settling_tau(seconds: f64) -> f64 {
    seconds / 3.0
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

    /// Reset the smoother to one value.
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

    /// Return the current smoothed value.
    #[must_use]
    pub(crate) fn current(&self) -> f32 {
        self.current
    }

    /// Advance the smoother and return the start and end values of the span.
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
        {
            (f64::from(self.start) * (1.0 - ratio) + f64::from(self.target) * ratio) as f32
        }
    }
}

/// A first-order IIR smoother with a sample-rate-independent time constant.
///
/// Advancing `N = N1 + N2` frames in one call yields exactly the same output as
/// advancing `N1` then `N2`, because the remaining distance to the target is
/// multiplied by `alpha^N`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExponentialSmoother {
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

    /// Reset the smoother to one value.
    pub fn reset(&mut self, value: f32) {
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

    /// Return the current smoothed value.
    #[must_use]
    pub fn current(&self) -> f32 {
        self.current
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    /// Advance the smoother and return the start and end values of the span.
    pub fn span(&mut self, frames: usize) -> (f32, f32) {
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
const CONTROL_SEGMENT_FRAMES: usize = 4;

/// Frames from an absolute position to the next multiple of the control quantum.
pub(crate) fn frames_to_grid(absolute_frame: u64, quantum_frames: usize) -> usize {
    debug_assert!(quantum_frames > 0);
    let quantum = quantum_frames as u64;
    #[allow(clippy::cast_possible_truncation)]
    let to_grid = (quantum - absolute_frame % quantum) as usize;
    to_grid
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct LinearSegment {
    start: f32,
    end: f32,
    consumed: usize,
}

impl LinearSegment {
    fn new((start, end): (f32, f32)) -> Self {
        Self {
            start,
            end,
            consumed: 0,
        }
    }

    fn current(&self) -> f32 {
        if self.consumed == 0 {
            return self.start;
        }
        if self.consumed == CONTROL_SEGMENT_FRAMES {
            return self.end;
        }
        #[allow(clippy::cast_precision_loss)]
        let position = self.consumed as f32 / CONTROL_SEGMENT_FRAMES as f32;
        self.start + (self.end - self.start) * position
    }
}

/// Renders a nonlinear control as a chain of fixed-length linear segments.
///
/// Each [`Self::span`] call consumes frames within a single open segment so
/// callers must bound `frames` by [`Self::remaining`] (or
/// [`CONTROL_SEGMENT_FRAMES`] when no segment is open) and never cross a
/// segment knot.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct SpanSegmenter {
    segment: Option<LinearSegment>,
}

impl SpanSegmenter {
    fn reset(&mut self) {
        self.segment = None;
    }

    fn current(&self) -> Option<f32> {
        self.segment.map(|segment| segment.current())
    }

    fn remaining(&self) -> Option<usize> {
        self.segment
            .map(|segment| CONTROL_SEGMENT_FRAMES - segment.consumed)
    }

    fn span(&mut self, frames: usize, next_segment: impl FnOnce() -> (f32, f32)) -> (f32, f32) {
        debug_assert!(frames > 0);
        let segment = self
            .segment
            .get_or_insert_with(|| LinearSegment::new(next_segment()));
        debug_assert!(frames <= CONTROL_SEGMENT_FRAMES - segment.consumed);
        let start = segment.current();
        segment.consumed += frames;
        let end = segment.current();
        if segment.consumed == CONTROL_SEGMENT_FRAMES {
            self.segment = None;
        }
        (start, end)
    }
}

/// Parameter base-value smoother.
///
/// The value is a straight line plus the distance to it at the last event,
/// which decays exponentially. A parameter change is a flat line, so changes
/// and ramps both continue from the current value without a jump. While the
/// distance decays, the bounded sum is rendered as fixed-length segments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParameterSmoother {
    line: Smoother,
    offset: ExponentialSmoother,
    segment: SpanSegmenter,
    min: f32,
    max: f32,
}

impl ParameterSmoother {
    pub(crate) fn new(value: f32) -> Self {
        Self {
            line: Smoother::new(value),
            offset: ExponentialSmoother::new(0.0),
            segment: SpanSegmenter::default(),
            min: value,
            max: value,
        }
    }

    /// Reset the smoother to one value.
    pub fn reset(&mut self, value: f32) {
        *self = Self::new(value);
    }

    /// Return the current smoothed value.
    #[must_use]
    pub fn current(&self) -> f32 {
        self.segment.current().unwrap_or_else(|| {
            (self.line.current() + self.offset.current()).clamp(self.min, self.max)
        })
    }

    pub(crate) fn set_target_tau(&mut self, target: f32, tau_seconds: f64, sample_rate: f64) {
        self.start_ramp(target, target, 0, tau_seconds, sample_rate);
    }

    pub(crate) fn start_ramp(
        &mut self,
        from: f32,
        to: f32,
        duration_frames: usize,
        tau_seconds: f64,
        sample_rate: f64,
    ) {
        let current = self.current();
        self.line.reset(from);
        self.line.set_target(to, duration_frames);
        self.offset.reset(current - from);
        self.offset.set_target_tau(0.0, tau_seconds, sample_rate);
        self.segment.reset();
        self.min = current.min(from).min(to);
        self.max = current.max(from).max(to);
    }

    /// Frames for which the value moves in one straight segment.
    pub(crate) fn frames_until_bend(&self) -> Option<usize> {
        self.segment_frames()
            .or_else(|| self.line.frames_until_target())
    }

    /// Frames left in the current segment while the distance to the line decays.
    fn segment_frames(&self) -> Option<usize> {
        self.segment
            .remaining()
            .or_else(|| self.offset.is_active().then_some(CONTROL_SEGMENT_FRAMES))
    }

    pub(crate) fn needs_sub_quantum(&self) -> bool {
        self.offset.is_active()
    }

    /// Advance the smoother and return the start and end values of the span.
    pub fn span(&mut self, frames: usize) -> (f32, f32) {
        let start = self.current();
        let mut remaining = frames;
        while remaining > 0
            && let Some(bend) = self.segment_frames()
        {
            let advance = bend.min(remaining);
            let Self {
                line,
                offset,
                min,
                max,
                ..
            } = self;
            self.segment.span(advance, || {
                let (line_start, line_end) = line.span(CONTROL_SEGMENT_FRAMES);
                let (offset_start, offset_end) = offset.span(CONTROL_SEGMENT_FRAMES);
                (
                    (line_start + offset_start).clamp(*min, *max),
                    (line_end + offset_end).clamp(*min, *max),
                )
            });
            remaining -= advance;
        }
        self.line.span(remaining);
        (start, self.current())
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
    fn parameter_ramp_follows_its_line_and_absorbs_the_distance_to_it() {
        let ramp_to_one = || {
            let mut smoother = ParameterSmoother::new(0.8);
            smoother.start_ramp(0.2, 1.0, 1_000, 0.001, 48_000.0);
            smoother
        };
        let mut whole = ramp_to_one();
        let mut split = ramp_to_one();

        let (start, middle) = whole.span(800);
        for _ in 0..800 {
            split.span(1);
        }

        assert!((start - 0.8).abs() < 1.0e-6);
        assert!((middle - 0.84).abs() < 1.0e-5);
        assert!((split.current() - middle).abs() < 1.0e-6);
        assert!((whole.span(200).1 - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn parameter_ramp_reaching_its_bound_is_independent_of_the_block_size() {
        let render = |block: usize| {
            let mut smoother = ParameterSmoother::new(1.0);
            smoother.start_ramp(0.0, 1.0, 200, 0.005 / 3.0, 48_000.0);
            let mut values = Vec::new();
            while values.len() < 1_000 {
                let left = block - values.len() % block;
                let frames = smoother
                    .frames_until_bend()
                    .map_or(left, |bend| bend.min(left));
                let (start, end) = smoother.span(frames);
                #[allow(clippy::cast_precision_loss)]
                values.extend(
                    (1..=frames).map(|frame| start + (end - start) * frame as f32 / frames as f32),
                );
            }
            values
        };
        let single_frames = render(1);

        for block in [3, 7, 64, 512] {
            for (frame, (single, value)) in single_frames.iter().zip(render(block)).enumerate() {
                assert!(
                    (single - value).abs() < 1.0e-6,
                    "block {block}, frame {frame}: {single} and {value}"
                );
            }
        }
    }

    #[test]
    fn parameter_ramp_shorter_than_the_smoothing_stays_between_its_values() {
        let mut smoother = ParameterSmoother::new(1.0);
        smoother.start_ramp(0.0, 1.0, 10, 0.01, 48_000.0);

        for _ in 0..100 {
            let (_, end) = smoother.span(1);
            assert!((0.0..=1.0).contains(&end));
        }
    }
}
