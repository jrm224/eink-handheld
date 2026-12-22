//! Notatki audio: recordings go to the raw `rec` flash partition first (works
//! without the phone), stream live to the phone when it is connected, and
//! are uploaded later otherwise. A recording is erased only after the phone
//! confirms it has all of it (`NK`); `NQ` (blocks missing) uploads it again.
//!
//! Lines to the phone: `N\tbegin\t<id>\t<append_to>`, `N\tend\t<id>\t<blocks>`,
//! `N\tcancel\t<id>`. Audio blocks (u16 LE seq + 164-byte IMA-ADPCM block =
//! 20 ms) go on their own characteristic.
//!
//! Storage is a log: recordings are appended at `write_ptr`, which returns to
//! 0 once every recording has been delivered.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use esp_idf_svc::nvs::{EspNvs, NvsCustom};
use esp_idf_svc::sys::{self, esp, EspError};
use handheld_ui::app::RecordError;
use handheld_ui::blob::{Reader, Writer};
use handheld_ui::proto::ToPhone;
use handheld_ui::remote::{self, LinkStatus};

use crate::audio::AudioCmd;
use crate::ble;

const BLOCK: u32 = 164;
const BLOCKS_PER_S: u32 = 50;
const MAX_BLOCKS: u32 = 5 * 60 * BLOCKS_PER_S;
const SECTOR: u32 = 4096;
/// Recordings waiting for the phone (bounds the saved queue).
const MAX_QUEUE: usize = 256;

#[derive(Clone, Copy)]
struct Rec {
    id: u32,
    append_to: u32,
    offset: u32,
    blocks: u32,
}

#[derive(Clone, Copy)]
struct Part(*const sys::esp_partition_t);
// SAFETY: a pointer into ESP-IDF's static partition table.
unsafe impl Send for Part {}

// SAFETY (all methods): `self.0` points to a valid, static partition entry,
// and ESP-IDF bounds-checks offsets against the partition.
impl Part {
    fn size(self) -> u32 {
        unsafe { (*self.0).size }
    }
    fn erase(self, offset: u32) -> Result<(), EspError> {
        esp!(unsafe { sys::esp_partition_erase_range(self.0, offset as usize, SECTOR as usize) })
    }
    fn write(self, offset: u32, data: &[u8]) -> Result<(), EspError> {
        esp!(unsafe { sys::esp_partition_write(self.0, offset as usize, data.as_ptr().cast(), data.len()) })
    }
    fn read(self, offset: u32, buf: &mut [u8]) -> Result<(), EspError> {
        esp!(unsafe { sys::esp_partition_read(self.0, offset as usize, buf.as_mut_ptr().cast(), buf.len()) })
    }
}

struct Store {
    part: Part,
    nvs: EspNvs<NvsCustom>,
    /// Recordings the phone hasn't confirmed yet.
    queue: Vec<Rec>,
    write_ptr: u32,
}

impl Store {
    fn persist(&mut self) {
        if self.queue.is_empty() {
            self.write_ptr = 0;
        }
        let mut w = Writer::new();
        w.u32(self.write_ptr);
        for r in &self.queue {
            w.u32(r.id).u32(r.append_to).u32(r.offset).u32(r.blocks);
        }
        if let Err(e) = self.nvs.set_blob("q", &w.finish()) {
            log::error!("notes: saving queue failed: {e}");
        }
    }
}

struct Active {
    rec: Rec,
    live: bool,
    stop: Arc<AtomicBool>,
    done: Receiver<u32>,
    /// Blocks safely in flash (writing stops at the first flash error).
    stored: Arc<AtomicU32>,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
static RECORDING: AtomicBool = AtomicBool::new(false);
static UPLOADING: AtomicBool = AtomicBool::new(false);
/// Set by `NQ`: the uploader sends that recording again.
static RETRY: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Recording or uploading: keep the device awake.
pub fn busy() -> bool {
    RECORDING.load(Ordering::Relaxed) || UPLOADING.load(Ordering::Relaxed)
}

pub fn init(nvs: Option<EspNvs<NvsCustom>>) {
    // SAFETY: looks up ESP-IDF's static partition table.
    let part = unsafe {
        sys::esp_partition_find_first(sys::esp_partition_type_t_ESP_PARTITION_TYPE_DATA, sys::esp_partition_subtype_t_ESP_PARTITION_SUBTYPE_ANY, c"rec".as_ptr())
    };
    let (Some(nvs), false) = (nvs, part.is_null()) else {
        log::error!("notes: no 'notes' NVS / 'rec' partition (flash with --partition-table)");
        return;
    };
    let mut buf = vec![0u8; 4 + 16 * MAX_QUEUE];
    let mut r = Reader::new(nvs.get_blob("q", &mut buf).ok().flatten().unwrap_or(&[]));
    let write_ptr = r.u32().unwrap_or(0);
    let queue: Vec<Rec> = std::iter::from_fn(|| Some(Rec { id: r.u32()?, append_to: r.u32()?, offset: r.u32()?, blocks: r.u32()? })).collect();
    log::info!("notes: {} recording(s) waiting, {} KB used", queue.len(), write_ptr / 1024);
    *STORE.lock().unwrap() = Some(Store { part: Part(part), nvs, queue, write_ptr });
}

/// Starts recording `id` (see `Platform::note_record_start`).
pub fn start(id: u32, append_to: u32, audio: &Sender<AudioCmd>) -> Result<(), RecordError> {
    stop(true);
    let (part, offset, queued) = STORE.lock().unwrap().as_ref().map(|s| (s.part, s.write_ptr, s.queue.len())).ok_or(RecordError::NoStorage)?;
    let max_blocks = ((part.size() - offset) / BLOCK).min(MAX_BLOCKS);
    if max_blocks < 10 * BLOCKS_PER_S || queued >= MAX_QUEUE {
        return Err(RecordError::Full);
    }
    RECORDING.store(true, Ordering::Relaxed); // pauses any upload
    let mut live = ble::send_msg(ToPhone::NoteBegin { id, append_to });
    // The rest of a partly used sector was erased when the previous recording reached it.
    let mut erased_to = offset.next_multiple_of(SECTOR);
    let (done_tx, done) = mpsc::channel();
    let stored = Arc::new(AtomicU32::new(0));
    let stored_by_writer = stored.clone();
    let mut flash_ok = true;
    let on_block = move |seq: u32, block: &[u8]| {
        let at = offset + seq * BLOCK;
        while flash_ok && at + BLOCK > erased_to {
            flash_ok = part.erase(erased_to).inspect_err(|e| log::error!("notes: flash erase at {erased_to} failed: {e}")).is_ok();
            erased_to += SECTOR;
        }
        flash_ok = flash_ok && part.write(at, block).inspect_err(|e| log::error!("notes: flash write at {at} failed: {e}")).is_ok();
        if flash_ok {
            stored_by_writer.store(seq + 1, Ordering::Relaxed);
        }
        // Live copy only while the link keeps up; the upload sends the rest from flash.
        live = live && ble::send_note_audio(seq as u16, block, false);
    };
    let stop = crate::audio::record_adpcm(audio, max_blocks * 20, on_block, move |n| { let _ = done_tx.send(n); });
    let Some(stop) = stop else {
        RECORDING.store(false, Ordering::Relaxed);
        return Err(RecordError::NoMicrophone);
    };
    log::info!("notes: recording {id} (append to {append_to}, live={live})");
    *ACTIVE.lock().unwrap() = Some(Active { rec: Rec { id, append_to, offset, blocks: 0 }, live, stop, done, stored });
    Ok(())
}

/// Stops the recording; returns its length in seconds (0 = discarded).
pub fn stop(cancel: bool) -> u32 {
    let Some(a) = ACTIVE.lock().unwrap().take() else { return 0 };
    a.stop.store(true, Ordering::Relaxed);
    // The record thread finishes its last block (and any upload retries)
    // first. If it is very late, keep what is already in flash rather than
    // treating the recording as cancelled.
    let done = a.done.recv_timeout(Duration::from_secs(10));
    RECORDING.store(false, Ordering::Relaxed);
    let (id, written) = (a.rec.id, a.stored.load(Ordering::Relaxed));
    let sent = done.unwrap_or_else(|_| {
        log::warn!("notes: recording {id} did not stop in time, keeping {written} stored blocks");
        written
    });
    // After a flash error only the part before it is kept.
    let blocks = sent.min(written);
    if blocks < sent {
        log::error!("notes: recording {id} cut to {blocks} of {sent} blocks (flash error)");
    }
    if cancel || blocks < BLOCKS_PER_S {
        if a.live {
            ble::send_msg(ToPhone::NoteCancel { id });
        }
        // The discarded audio dirtied the rest of the first (partly used)
        // sector, which the next recording would assume is erased: skip it.
        if written > 0 && a.rec.offset % SECTOR != 0 {
            if let Some(s) = STORE.lock().unwrap().as_mut() {
                s.write_ptr = a.rec.offset.next_multiple_of(SECTOR);
                s.persist();
            }
        }
        return 0;
    }
    if let Some(s) = STORE.lock().unwrap().as_mut() {
        s.queue.push(Rec { blocks, ..a.rec });
        s.write_ptr = a.rec.offset + blocks * BLOCK;
        s.persist();
    }
    log::info!("notes: recording {id} saved, {:.1} s", blocks as f32 / BLOCKS_PER_S as f32);
    if !(a.live && ble::send_msg(ToPhone::NoteEnd { id, blocks })) {
        upload_pending();
    }
    crate::health("note");
    blocks.div_ceil(BLOCKS_PER_S)
}

/// `NK` (`ok`: the phone has recording `id`) / `NQ` (parts are missing).
pub fn on_ack(id: u32, ok: bool) {
    if ok {
        if let Some(s) = STORE.lock().unwrap().as_mut() {
            s.queue.retain(|r| r.id != id);
            s.persist();
            log::info!("notes: {id} delivered, {} waiting", s.queue.len());
        }
    } else {
        log::info!("notes: phone is missing parts of {id}, sending it again");
        RETRY.lock().unwrap().push(id);
    }
    upload_pending();
}

/// Uploads waiting recordings one at a time (each must be confirmed before
/// the next). Runs after the phone's hello, after a recording made without
/// the phone, and after `NQ`.
pub fn upload_pending() {
    if UPLOADING.swap(true, Ordering::Relaxed) {
        return;
    }
    let spawned = crate::spawn_named("note-upload", 5, || {
        let mut sent: Vec<u32> = Vec::new();
        let connected = || remote::status() == LinkStatus::Connected && !RECORDING.load(Ordering::Relaxed);
        while connected() {
            let retry = std::mem::take(&mut *RETRY.lock().unwrap());
            sent.retain(|id| !retry.contains(id));
            let next = STORE.lock().unwrap().as_ref().and_then(|s| s.queue.iter().find(|r| !sent.contains(&r.id)).map(|r| (*r, s.part)));
            let Some((r, part)) = next else { break };
            sent.push(r.id);
            let t0 = Instant::now();
            let batch = ble::max_audio_blocks();
            let mut buf = vec![0u8; batch * BLOCK as usize];
            let mut ok = ble::send_msg(ToPhone::NoteBegin { id: r.id, append_to: r.append_to });
            let mut b = 0;
            while ok && b < r.blocks {
                let n = (r.blocks - b).min(batch as u32) as usize;
                let slice = &mut buf[..n * BLOCK as usize];
                ok = connected()
                    && part.read(r.offset + b * BLOCK, slice).is_ok()
                    && ble::send_note_audio(b as u16, slice, true);
                b += n as u32;
            }
            ok = ok && ble::send_msg(ToPhone::NoteEnd { id: r.id, blocks: r.blocks });
            log::info!("notes: upload of {} ({batch} blk/pkt) {} after {} ms", r.id, if ok { "done" } else { "interrupted" }, t0.elapsed().as_millis());
            // Wait for NK / NQ.
            let deadline = Instant::now() + Duration::from_secs(60);
            while ok && connected() && Instant::now() < deadline && RETRY.lock().unwrap().is_empty() {
                if !STORE.lock().unwrap().as_ref().is_some_and(|s| s.queue.iter().any(|q| q.id == r.id)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        UPLOADING.store(false, Ordering::Relaxed);
        // An `NQ` or a new recording that came in while this thread was finishing found it busy.
        let new = STORE.lock().unwrap().as_ref().is_some_and(|s| s.queue.iter().any(|r| !sent.contains(&r.id)));
        if (new || !RETRY.lock().unwrap().is_empty()) && connected() {
            upload_pending();
        }
    });
    if spawned.is_err() {
        UPLOADING.store(false, Ordering::Relaxed);
    }
}
