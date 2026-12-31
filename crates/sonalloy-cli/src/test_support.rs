//! Helpers shared by CLI unit tests.

use crate::score::events::{MeterChange, MusicalEvent, PerformanceEvents, TempoChange};

pub(crate) fn default_pattern() -> PerformanceEvents {
    PerformanceEvents {
        name: None,
        ticks_per_beat: 480,
        length_ticks: 1_920,
        tempo_changes: vec![TempoChange {
            tick: 0,
            bpm: 120.0,
        }],
        time_signature_changes: vec![MeterChange {
            tick: 0,
            numerator: 4,
            denominator: 4,
        }],
        events: vec![MusicalEvent::Note {
            tick: 0,
            duration_ticks: 480,
            note: 60,
            velocity: 100,
        }],
    }
}
