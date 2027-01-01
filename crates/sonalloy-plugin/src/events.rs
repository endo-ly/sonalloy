use nice_plug::midi::{Channel, Key, VoiceID};
use nice_plug::prelude::{NoteEvent, control_change};
use sonalloy_runtime::process::{NoteId, ProcessEventKind};

/// Number of simultaneously held keys. Held keys are tracked without allocating on the audio
/// thread, so further note-ons are ignored until a key is released.
const HELD_NOTE_CAPACITY: usize = 128;

/// Translates host note events into runtime events.
///
/// The runtime identifies each note by a unique ID, while hosts address notes by voice ID, channel,
/// and key, any of which may be a wildcard.
pub(crate) struct EventTranslator {
    held: Vec<HeldNote>,
    next_note_id: NoteId,
}

#[derive(Clone, Copy)]
struct HeldNote {
    note_id: NoteId,
    address: NoteAddress,
}

#[derive(Clone, Copy)]
struct NoteAddress {
    voice: VoiceID,
    channel: Channel,
    key: Key,
}

impl NoteAddress {
    fn matches(&self, other: &Self) -> bool {
        (self.voice.is_wildcard() || other.voice.is_wildcard() || self.voice == other.voice)
            && (self.channel.is_wildcard()
                || other.channel.is_wildcard()
                || self.channel == other.channel)
            && (self.key.is_wildcard() || other.key.is_wildcard() || self.key == other.key)
    }
}

impl EventTranslator {
    pub(crate) fn new() -> Self {
        Self {
            held: Vec::with_capacity(HELD_NOTE_CAPACITY),
            next_note_id: 0,
        }
    }

    /// Forget every held note after the runtime has been reset or replaced.
    pub(crate) fn clear(&mut self) {
        self.held.clear();
    }

    /// Pass the runtime events equivalent to `event` to `emit`.
    pub(crate) fn translate(
        &mut self,
        event: &NoteEvent<()>,
        mut emit: impl FnMut(ProcessEventKind),
    ) {
        match *event {
            NoteEvent::NoteOn {
                voice_id,
                channel,
                key: key @ Key::Number(note_number),
                velocity,
                ..
            } if self.held.len() < HELD_NOTE_CAPACITY => {
                let note_id = self.next_note_id;
                self.next_note_id += 1;
                self.held.push(HeldNote {
                    note_id,
                    address: NoteAddress {
                        voice: voice_id,
                        channel,
                        key,
                    },
                });
                emit(ProcessEventKind::NoteOn {
                    note_id,
                    note_number,
                    velocity: midi_velocity(velocity),
                });
            }
            NoteEvent::NoteOff {
                voice_id,
                channel,
                key,
                ..
            } => {
                let address = NoteAddress {
                    voice: voice_id,
                    channel,
                    key,
                };
                if key.is_wildcard() {
                    self.release_all(&address, emit);
                } else {
                    self.release_oldest(&address, emit);
                }
            }
            NoteEvent::Choke {
                voice_id,
                channel,
                key,
                ..
            } => self.release_all(
                &NoteAddress {
                    voice: voice_id,
                    channel,
                    key,
                },
                emit,
            ),
            NoteEvent::MidiPitchBend { value, .. } => emit(ProcessEventKind::PitchBend {
                value: (value * 2.0 - 1.0).clamp(-1.0, 1.0),
            }),
            NoteEvent::MidiChannelPressure { pressure, .. } => emit(ProcessEventKind::Aftertouch {
                value: pressure.clamp(0.0, 1.0),
            }),
            NoteEvent::MidiCC {
                channel, cc, value, ..
            } => match cc {
                control_change::MODULATION_MSB => emit(ProcessEventKind::ModWheel {
                    value: value.clamp(0.0, 1.0),
                }),
                control_change::DAMPER_PEDAL => {
                    emit(ProcessEventKind::SustainPedal { down: value >= 0.5 });
                }
                control_change::ALL_SOUND_OFF | control_change::ALL_NOTES_OFF => self.release_all(
                    &NoteAddress {
                        voice: VoiceID::Wildcard,
                        channel: Channel::Number(channel),
                        key: Key::Wildcard,
                    },
                    emit,
                ),
                _ => {}
            },
            _ => {}
        }
    }

    fn release_oldest(&mut self, address: &NoteAddress, mut emit: impl FnMut(ProcessEventKind)) {
        if let Some(index) = self
            .held
            .iter()
            .position(|note| note.address.matches(address))
        {
            let note_id = self.held.remove(index).note_id;
            emit(ProcessEventKind::NoteOff { note_id });
        }
    }

    fn release_all(&mut self, address: &NoteAddress, mut emit: impl FnMut(ProcessEventKind)) {
        self.held.retain(|note| {
            let released = note.address.matches(address);
            if released {
                emit(ProcessEventKind::NoteOff {
                    note_id: note.note_id,
                });
            }
            !released
        });
    }
}

/// Convert a normalized velocity to the MIDI range. Zero is reserved for note-off.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn midi_velocity(velocity: f32) -> u8 {
    (velocity * 127.0).round().clamp(1.0, 127.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note_on(voice_id: VoiceID, key: u8) -> NoteEvent<()> {
        NoteEvent::NoteOn {
            timing: 0,
            voice_id,
            channel: Channel::Number(0),
            key: Key::Number(key),
            velocity: 1.0,
        }
    }

    fn note_off(voice_id: VoiceID, key: u8) -> NoteEvent<()> {
        NoteEvent::NoteOff {
            timing: 0,
            voice_id,
            channel: Channel::Number(0),
            key: Key::Number(key),
            velocity: 0.0,
        }
    }

    fn released_notes(events: &[NoteEvent<()>]) -> Vec<NoteId> {
        let mut translator = EventTranslator::new();
        let mut released = Vec::new();
        for event in events {
            translator.translate(event, |kind| {
                if let ProcessEventKind::NoteOff { note_id } = kind {
                    released.push(note_id);
                }
            });
        }
        released
    }

    #[test]
    fn note_off_releases_the_addressed_voice_and_falls_back_to_the_oldest() {
        let released = released_notes(&[
            note_on(VoiceID::ID(10), 60),
            note_on(VoiceID::ID(11), 60),
            note_on(VoiceID::ID(12), 60),
            note_off(VoiceID::ID(11), 60),
            note_off(VoiceID::Wildcard, 60),
            note_off(VoiceID::Wildcard, 61),
        ]);

        assert_eq!(released, [1, 0]);
    }

    #[test]
    fn all_notes_off_releases_every_held_note() {
        let released = released_notes(&[
            note_on(VoiceID::Wildcard, 60),
            note_on(VoiceID::Wildcard, 64),
            NoteEvent::MidiCC {
                timing: 0,
                channel: 0,
                cc: control_change::ALL_NOTES_OFF,
                value: 0.0,
            },
        ]);

        assert_eq!(released, [0, 1]);
    }

    #[test]
    fn controllers_map_to_normalized_performance_controls() {
        let mut translator = EventTranslator::new();
        let mut events = Vec::new();

        for event in [
            NoteEvent::MidiPitchBend {
                timing: 0,
                channel: 0,
                value: 0.5,
            },
            NoteEvent::MidiCC {
                timing: 0,
                channel: 0,
                cc: control_change::MODULATION_MSB,
                value: 0.25,
            },
            NoteEvent::MidiCC {
                timing: 0,
                channel: 0,
                cc: control_change::DAMPER_PEDAL,
                value: 1.0,
            },
        ] {
            translator.translate(&event, |kind| events.push(kind));
        }

        assert_eq!(
            events,
            [
                ProcessEventKind::PitchBend { value: 0.0 },
                ProcessEventKind::ModWheel { value: 0.25 },
                ProcessEventKind::SustainPedal { down: true },
            ]
        );
    }
}
