//! Push-to-talk voice recordings streamed to the phone (Bebidon replies,
//! Gemini questions, Rozmowa turns): ids, start / stop and the Recording
//! screen's controls.

use crate::app::{Platform, SystemEvent};
use crate::proto::VoicePurpose;

/// Shown when a recording can't start.
pub const NO_PHONE: &str = "Telefon nie jest połączony.";

#[derive(Debug, Default)]
pub struct Voice {
    /// Id of the latest recording (from [`Platform::next_request_id`]).
    seq: u32,
    /// The microphone is on.
    recording: bool,
}

impl Voice {
    /// Starts a new recording; its id, or `None` if no phone is connected.
    pub fn start(&mut self, purpose: VoicePurpose, ctx: &mut dyn Platform) -> Option<u32> {
        self.seq = ctx.next_request_id();
        self.recording = ctx.voice_start(self.seq, purpose);
        self.recording.then_some(self.seq)
    }

    /// Stops the microphone (`cancel`: the phone drops the recording).
    pub fn finish(&mut self, cancel: bool, ctx: &mut dyn Platform) {
        if core::mem::take(&mut self.recording) {
            ctx.voice_stop(cancel);
        }
    }

    /// True if a reply for recording `id` is for the latest one (late replies
    /// to older recordings are stale).
    pub fn is(&self, id: u32) -> bool {
        id == self.seq
    }

    /// Id of the latest recording (tests).
    pub fn id(&self) -> u32 {
        self.seq
    }

    /// An event on the Recording screen: stops (or drops) the recording as
    /// it asks; the caller only picks the next screen.
    pub fn handle(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> RecordingAction {
        let action = match event {
            SystemEvent::Back => RecordingAction::Cancel,
            SystemEvent::ButtonPress { long_press: true, .. } => RecordingAction::Ignore,
            _ => RecordingAction::Done,
        };
        if action != RecordingAction::Ignore {
            self.finish(action == RecordingAction::Cancel, ctx);
        }
        action
    }
}

/// What an event on a Recording screen means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingAction {
    /// Any press or tap: stop and send.
    Done,
    /// Back: drop the recording.
    Cancel,
    /// Long presses do nothing.
    Ignore,
}
