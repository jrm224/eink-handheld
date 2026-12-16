//! In-memory [`Platform`] for host tests and the screen preview tool.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::app::Platform;

#[derive(Default)]
pub struct MemoryPlatform {
    pub today: u16,
    pub clock_untrusted: bool,
    /// Every `speak` request as (lang, text), for tests.
    pub spoken: Vec<(String, String)>,
    pub store: BTreeMap<String, Vec<u8>>,
    pub writes: usize,
    /// Every media key sent, for tests.
    pub media: Vec<crate::remote::MediaKey>,
    pub now: i64,
    /// Last id from [`Platform::next_request_id`].
    pub last_request_id: u32,
    /// Voice recording calls: ("start"|"stop"|"cancel", id).
    pub voice: Vec<(&'static str, u32)>,
    /// Chat lines sent to the phone; `None` = phone not connected.
    pub chat_out: Option<Vec<String>>,
    /// Length `note_record_stop` reports; `record_error` makes start fail.
    pub record_secs: u32,
    pub record_error: Option<crate::app::RecordError>,
    /// `stop_speech` calls.
    pub speech_stops: usize,
    /// State of `hold_link`.
    pub link_held: bool,
}

impl MemoryPlatform {
    pub fn on_day(today: u16) -> Self {
        Self { today, ..Default::default() }
    }
}

impl Platform for MemoryPlatform {
    fn today(&self) -> u16 {
        self.today
    }

    fn load(&mut self, key: &str, buf: &mut [u8]) -> Option<usize> {
        // Like NVS: a blob larger than the buffer doesn't load at all.
        let v = self.store.get(key).filter(|v| v.len() <= buf.len())?;
        buf[..v.len()].copy_from_slice(v);
        Some(v.len())
    }

    fn save(&mut self, key: &str, data: &[u8]) {
        self.writes += 1;
        self.store.insert(key.into(), data.to_vec());
    }

    fn remove(&mut self, key: &str) {
        self.store.remove(key);
    }

    fn clock_trusted(&self) -> bool {
        !self.clock_untrusted
    }

    fn speak(&mut self, lang: &str, text: &str) {
        self.spoken.push((lang.into(), text.into()));
    }

    fn now_unix(&self) -> i64 {
        self.now
    }

    fn send_chat(&mut self, line: &str) -> bool {
        match self.chat_out.as_mut() {
            Some(v) => {
                v.push(line.into());
                true
            }
            None => false,
        }
    }

    fn next_request_id(&mut self) -> u32 {
        self.last_request_id += 1;
        self.last_request_id
    }

    fn voice_start(&mut self, id: u32, purpose: crate::proto::VoicePurpose) -> bool {
        self.voice.push((if purpose == crate::proto::VoicePurpose::Dictation { "start" } else { "ask" }, id));
        self.chat_out.is_some()
    }

    fn voice_stop(&mut self, cancel: bool) {
        self.voice.push((if cancel { "cancel" } else { "stop" }, 0));
    }

    fn media_key(&mut self, key: crate::remote::MediaKey) {
        self.media.push(key);
    }

    fn note_record_start(&mut self, id: u32, _append_to: u32) -> Result<(), crate::app::RecordError> {
        if let Some(e) = self.record_error {
            return Err(e);
        }
        self.voice.push(("note", id));
        Ok(())
    }

    fn note_record_stop(&mut self, cancel: bool) -> u32 {
        self.voice.push((if cancel { "cancel" } else { "stop" }, 0));
        if cancel { 0 } else { self.record_secs.max(1) }
    }

    fn stop_speech(&mut self) {
        self.speech_stops += 1;
    }

    fn hold_link(&mut self, on: bool) {
        self.link_held = on;
    }
}
