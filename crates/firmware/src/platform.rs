//! Firmware implementation of the app [`Platform`]: study-day clock + NVS.

use esp_idf_svc::nvs::{EspNvs, NvsCustom};
use handheld_ui::app::RecordError;
use handheld_ui::proto::{ToPhone, VoicePurpose};
use handheld_ui::{time, Platform};

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use crate::audio::AudioCmd;
use crate::wallclock;

struct Voice {
    id: u32,
    stop: Arc<AtomicBool>,
    /// Set before `stop` on a cancel: the phone already got `V cancel`, so no `V end`.
    cancelled: Arc<AtomicBool>,
}

pub struct DevicePlatform {
    nvs: Option<EspNvs<NvsCustom>>,
    /// Notatki keys (`nt*`, `nb*`) live in their own partition.
    notes_nvs: Option<EspNvs<NvsCustom>>,
    audio: Option<Sender<AudioCmd>>,
    /// Running voice recording.
    voice: Option<Voice>,
}

impl DevicePlatform {
    pub fn new(nvs: Option<EspNvs<NvsCustom>>, notes_nvs: Option<EspNvs<NvsCustom>>, audio: Option<Sender<AudioCmd>>) -> Self {
        if nvs.is_none() {
            log::error!("tutor NVS unavailable; progress won't be saved");
        }
        Self { nvs, notes_nvs, audio, voice: None }
    }

    fn nvs_for(&self, key: &str) -> Option<&EspNvs<NvsCustom>> {
        if key.starts_with("nt") || key.starts_with("nb") {
            self.notes_nvs.as_ref()
        } else {
            self.nvs.as_ref()
        }
    }

    pub fn unix_now(&self) -> i64 {
        wallclock::now()
    }
}

impl Platform for DevicePlatform {
    fn today(&self) -> u16 {
        // The phone's real UTC offset (CET/CEST), so the day rolls over at 04:00 all year.
        time::study_day(self.unix_now(), time::utc_offset_s())
    }

    fn load(&mut self, key: &str, buf: &mut [u8]) -> Option<usize> {
        let nvs = self.nvs_for(key)?;
        match nvs.get_blob(key, buf) {
            Ok(Some(b)) => Some(b.len()),
            Ok(None) => None,
            Err(e) => {
                log::warn!("NVS load {key}: {e}");
                None
            }
        }
    }

    fn clock_trusted(&self) -> bool {
        wallclock::trusted()
    }

    fn speak(&mut self, lang: &str, text: &str) {
        // The phone synthesizes it and streams the audio back; without a phone
        // a chime confirms the press.
        log::info!("speak [{lang}]: {text}");
        crate::audio::stop_playback();
        if crate::ble::send_msg(ToPhone::Speak { lang, text }) {
            return;
        }
        if let Some(tx) = self.audio.as_ref() {
            let _ = tx.send(AudioCmd::Chime);
        }
    }

    /// Seeded from the clock (in 1/16 s) at the first request, then counted up,
    /// so ids stay increasing across restarts too: a reply the phone was still
    /// working on before a reboot can't match a new request.
    fn next_request_id(&mut self) -> u32 {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        if NEXT.load(Ordering::Relaxed) == 0 {
            let seed = (wallclock::now().max(1) as u32).wrapping_mul(16);
            let _ = NEXT.compare_exchange(0, seed.max(1), Ordering::Relaxed, Ordering::Relaxed);
        }
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    fn now_unix(&self) -> i64 {
        self.unix_now()
    }

    fn send_chat(&mut self, line: &str) -> bool {
        crate::ble::send_line(line)
    }

    fn voice_start(&mut self, id: u32, purpose: VoicePurpose) -> bool {
        self.voice_stop(true);
        let Some(audio) = self.audio.clone() else { return false };
        if !crate::ble::send_msg(ToPhone::VoiceBegin { id, purpose }) {
            return false;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let was_cancelled = cancelled.clone();
        let stop = crate::audio::record_adpcm(
            &audio,
            30_000,
            |seq, block| crate::ble::send_audio(seq as u16, block),
            move |n| {
                if was_cancelled.load(Ordering::Relaxed) {
                    log::info!("voice {id}: cancelled after {n} blocks");
                    return;
                }
                crate::ble::send_msg(ToPhone::VoiceEnd { id, blocks: n });
                log::info!("voice {id}: {n} blocks ({:.1} s) sent", n as f32 / 50.0);
                crate::health("voice");
            },
        );
        self.voice = stop.map(|stop| Voice { id, stop, cancelled });
        self.voice.is_some()
    }

    fn voice_stop(&mut self, cancel: bool) {
        if let Some(v) = self.voice.take() {
            if cancel {
                v.cancelled.store(true, Ordering::Relaxed);
                crate::ble::send_msg(ToPhone::VoiceCancel { id: v.id });
            }
            v.stop.store(true, Ordering::Relaxed);
        }
    }

    fn media_key(&mut self, key: handheld_ui::remote::MediaKey) {
        crate::ble::send(key);
    }

    fn note_record_start(&mut self, id: u32, append_to: u32) -> Result<(), RecordError> {
        self.voice_stop(true);
        let audio = self.audio.clone().ok_or(RecordError::NoMicrophone)?;
        crate::notes_audio::start(id, append_to, &audio)
    }

    fn note_record_stop(&mut self, cancel: bool) -> u32 {
        crate::notes_audio::stop(cancel)
    }

    fn stop_speech(&mut self) {
        if crate::audio::is_playing() {
            crate::audio::stop_playback();
            crate::ble::send_msg(ToPhone::StopPlayback);
        }
    }

    fn remove(&mut self, key: &str) {
        if let Some(nvs) = self.nvs_for(key) {
            if let Err(e) = nvs.remove(key) {
                log::error!("NVS remove {key}: {e}");
            }
        }
    }

    fn save(&mut self, key: &str, data: &[u8]) {
        if let Some(nvs) = self.nvs_for(key) {
            if let Err(e) = nvs.set_blob(key, data) {
                log::error!("NVS save {key}: {e}");
            }
        }
    }

    fn firmware_label(&self) -> Option<String> {
        let sha = env!("BUILD_GIT_SHA");
        let slot = crate::ota::running_slot();
        Some(if sha.is_empty() { slot } else { format!("{sha} ({slot})") })
    }
}
