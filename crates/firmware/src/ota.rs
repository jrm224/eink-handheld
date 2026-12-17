//! BLE Over-The-Air (OTA) firmware updates into the inactive ESP-IDF A/B slot
//! (`ota_0` / `ota_1`) with SHA-256 verification and automatic rollback safety.
//!
//! Protocol:
//! - Control lines over `LINK_RX` / `LINK_TX`:
//!   - Phone -> Handheld: `OB\t<size>\t<sha256_hex>\t<label>` | `OE` | `OC`
//!   - Handheld -> Phone: `OV\t<build_unix>\t<slot>` | `OA\t<offset>` | `OD\tok` | `OF\t<reason>`
//! - Binary chunks over `LINK_OTA` (`5b1e0007-...`, `WRITE_NO_RSP`):
//!   - `[offset: u32 LE][payload...]`
//!
//! Every 16 KB (and on any out-of-order gap or 1.5 s stall), the worker sends
//! `OA\t<expected_offset>` so the phone can stream at full BLE 2M PHY speed
//! while recovering cleanly from any dropped packet.

use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender, SyncSender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use esp_idf_svc::hal::delay::FreeRtos;
use esp_idf_svc::sys::{
    self, esp_ota_abort, esp_ota_begin, esp_ota_end, esp_ota_get_next_update_partition,
    esp_ota_get_running_partition, esp_ota_handle_t, esp_ota_mark_app_valid_cancel_rollback,
    esp_ota_set_boot_partition, esp_ota_write, esp_partition_t, esp_restart,
    mbedtls_sha256_context, mbedtls_sha256_finish, mbedtls_sha256_free, mbedtls_sha256_init,
    mbedtls_sha256_starts, mbedtls_sha256_update, ESP_OK, OTA_WITH_SEQUENTIAL_WRITES,
};

const WINDOW_BYTES: u32 = 16 * 1024;
const WRITE_BUF_CAP: usize = 4096;

/// Progress state rendered on the e-ink screen while an OTA is active.
#[derive(Debug, Clone)]
pub enum OtaScreen {
    Progress { label: String, percent: u8, kb_done: u32, kb_total: u32 },
    Rebooting { label: String },
    /// Short manual-check status from the phone (`OS\t<msg>`), dismissed on next press/tap.
    Status { msg: String },
    Done,
}

enum Cmd {
    Begin { size: u32, sha256: [u8; 32], label: String },
    Chunk { offset: u32, data: Vec<u8> },
    End,
    Cancel(String),
}

static BUSY: AtomicBool = AtomicBool::new(false);
static TX: OnceLock<SyncSender<Cmd>> = OnceLock::new();
static UI_TX: OnceLock<Sender<crate::MainMsg>> = OnceLock::new();

pub fn busy() -> bool {
    BUSY.load(Ordering::Relaxed)
}

/// Confirms the currently booted OTA image as valid so the bootloader cancels
/// automatic rollback. Safe no-op on factory / already-valid images.
pub fn confirm_boot() {
    // SAFETY: ESP-IDF OTA API; safe to call once after system init completes.
    let rc = unsafe { esp_ota_mark_app_valid_cancel_rollback() };
    let slot = running_slot();
    log::info!("ota: running slot={slot}, confirm_boot rc={rc}");
}

/// Label of the currently executing app partition (`ota_0`, `ota_1`, `factory`).
pub fn running_slot() -> String {
    // SAFETY: returns a static pointer to the running partition descriptor (or null).
    let part = unsafe { esp_ota_get_running_partition() };
    if part.is_null() {
        return String::from("unknown");
    }
    // SAFETY: `label` is a NUL-terminated fixed C string inside `esp_partition_t`.
    let cstr = unsafe { CStr::from_ptr((*part).label.as_ptr()) };
    cstr.to_string_lossy().into_owned()
}

/// Protocol line sent to the phone on connect and whenever charging starts:
/// `OV\t<build_unix>\t<slot>\t<charging 0|1>\t<git_sha>`.
pub fn version_line(charging: bool) -> String {
    format!(
        "OV\t{}\t{}\t{}\t{}",
        env!("BUILD_UNIX_TIME"),
        running_slot(),
        charging as u8,
        env!("BUILD_GIT_SHA")
    )
}

/// Starts the dedicated OTA worker thread (keeps flash erases/writes off the
/// NimBLE host task).
pub fn spawn(ui_tx: Sender<crate::MainMsg>) -> anyhow::Result<()> {
    let (tx, rx) = mpsc::sync_channel::<Cmd>(48);
    let _ = TX.set(tx);
    let _ = UI_TX.set(ui_tx.clone());
    std::thread::Builder::new()
        .name("ota".into())
        .stack_size(8192)
        .spawn(move || worker(rx, ui_tx))?;
    Ok(())
}

/// Handles `OB`, `OE`, `OC` control lines from the phone. Returns true if the
/// line was an OTA control line.
pub fn on_line(line: &str) -> bool {
    let mut parts = line.split('\t');
    let Some(cmd) = parts.next() else { return false };
    match cmd {
        "OB" => {
            let Some(size) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
                crate::ble::send_line("OF\tbad size");
                return true;
            };
            let Some(sha_hex) = parts.next() else {
                crate::ble::send_line("OF\tmissing sha256");
                return true;
            };
            let Some(sha256) = parse_sha256(sha_hex) else {
                crate::ble::send_line("OF\tbad sha256");
                return true;
            };
            let label = parts.next().unwrap_or("firmware").trim().to_string();
            send_cmd(Cmd::Begin { size, sha256, label });
            true
        }
        "OE" => {
            send_cmd(Cmd::End);
            true
        }
        "OC" => {
            send_cmd(Cmd::Cancel(String::from("anulowano")));
            true
        }
        "OS" => {
            let msg = parts.next().unwrap_or("").trim().to_string();
            if !msg.is_empty() && !busy() {
                if let Some(ui) = UI_TX.get() {
                    let _ = ui.send(crate::MainMsg::OtaUi(OtaScreen::Status { msg }));
                }
            }
            true
        }
        _ => false,
    }
}

/// Called from the NimBLE `LINK_OTA` characteristic write callback.
/// Non-blocking: drops packet silently if the queue is saturated, and the
/// worker's windowed `OA` ACK immediately requests retransmission from the gap.
pub fn on_chunk(data: &[u8]) {
    if data.len() <= 4 || !busy() {
        return;
    }
    let offset = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    let Some(tx) = TX.get() else { return };
    let _ = tx.try_send(Cmd::Chunk { offset, data: data[4..].to_vec() });
}

/// Called when BLE disconnects so any half-written OTA aborts cleanly.
pub fn on_disconnect() {
    if busy() {
        send_cmd(Cmd::Cancel(String::from("rozłączono BLE")));
    }
}

fn send_cmd(cmd: Cmd) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(cmd);
    }
}

struct Session {
    part: *const esp_partition_t,
    handle: Option<esp_ota_handle_t>,
    sha: Option<mbedtls_sha256_context>,
    expected_sha: [u8; 32],
    total_size: u32,
    received: u32,
    last_ack: u32,
    last_ooo_ack: Instant,
    last_rx: Instant,
    last_ui_pct: u8,
    label: String,
    buf: Vec<u8>,
}

impl Session {
    fn flush_buf(&mut self) -> Result<(), i32> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let Some(handle) = self.handle else { return Err(-1) };
        // SAFETY: `handle` is an open OTA handle and `self.buf` is valid for its length.
        let rc = unsafe { esp_ota_write(handle, self.buf.as_ptr().cast(), self.buf.len()) };
        if rc != ESP_OK {
            return Err(rc);
        }
        if let Some(sha) = self.sha.as_mut() {
            // SAFETY: `sha` was initialized in `begin_session` and `self.buf` is valid.
            unsafe { mbedtls_sha256_update(sha, self.buf.as_ptr(), self.buf.len()) };
        }
        self.buf.clear();
        Ok(())
    }

    fn abort(mut self) {
        if let Some(handle) = self.handle.take() {
            // SAFETY: aborts the open OTA handle exactly once.
            unsafe {
                let _ = esp_ota_abort(handle);
            }
        }
        if let Some(mut sha) = self.sha.take() {
            // SAFETY: frees the initialized SHA-256 context exactly once.
            unsafe {
                mbedtls_sha256_free(&mut sha);
            }
        }
    }
}

fn worker(rx: mpsc::Receiver<Cmd>, ui_tx: Sender<crate::MainMsg>) {
    let mut active: Option<Session> = None;

    loop {
        let timeout = if active.is_some() { Duration::from_millis(400) } else { Duration::from_secs(60) };
        match rx.recv_timeout(timeout) {
            Ok(Cmd::Begin { size, sha256, label }) => {
                if let Some(old) = active.take() {
                    old.abort();
                }
                match begin_session(size, sha256, label) {
                    Ok(sess) => {
                        BUSY.store(true, Ordering::Relaxed);
                        let _ = ui_tx.send(crate::MainMsg::OtaUi(OtaScreen::Progress {
                            label: sess.label.clone(),
                            percent: 0,
                            kb_done: 0,
                            kb_total: size.div_ceil(1024),
                        }));
                        crate::ble::send_line("OA\t0");
                        active = Some(sess);
                    }
                    Err(msg) => {
                        BUSY.store(false, Ordering::Relaxed);
                        log::error!("ota: begin failed: {msg}");
                        crate::ble::send_line(&format!("OF\t{msg}"));
                    }
                }
            }
            Ok(Cmd::Chunk { offset, data }) => {
                let Some(sess) = active.as_mut() else { continue };
                if offset != sess.received {
                    // Out-of-order / dropped packet: ask phone to rewind to `sess.received`
                    // (rate-limited so an entire in-flight window doesn't trigger N ACKs).
                    if sess.last_ooo_ack.elapsed() >= Duration::from_millis(150) {
                        sess.last_ooo_ack = Instant::now();
                        crate::ble::send_line(&format!("OA\t{}", sess.received));
                    }
                    continue;
                }
                let remaining = (sess.total_size - sess.received) as usize;
                let take = data.len().min(remaining);
                if take == 0 {
                    continue;
                }
                sess.buf.extend_from_slice(&data[..take]);
                sess.received += take as u32;
                sess.last_rx = Instant::now();

                if sess.buf.len() >= WRITE_BUF_CAP || sess.received == sess.total_size {
                    if let Err(rc) = sess.flush_buf() {
                        log::error!("ota: esp_ota_write failed rc={rc}");
                        if let Some(s) = active.take() {
                            s.abort();
                        }
                        BUSY.store(false, Ordering::Relaxed);
                        crate::ble::send_line(&format!("OF\tflash write {rc}"));
                        let _ = ui_tx.send(crate::MainMsg::OtaUi(OtaScreen::Done));
                        continue;
                    }
                }

                // Acknowledge every 16 KB window (and immediately on completion).
                if sess.received - sess.last_ack >= WINDOW_BYTES || sess.received == sess.total_size {
                    sess.last_ack = sess.received;
                    crate::ble::send_line(&format!("OA\t{}", sess.received));
                }

                let pct = ((sess.received as u64 * 100) / sess.total_size.max(1) as u64).min(100) as u8;
                if pct >= sess.last_ui_pct + 10 || pct == 100 && sess.last_ui_pct < 100 {
                    sess.last_ui_pct = pct;
                    let _ = ui_tx.send(crate::MainMsg::OtaUi(OtaScreen::Progress {
                        label: sess.label.clone(),
                        percent: pct,
                        kb_done: sess.received / 1024,
                        kb_total: sess.total_size.div_ceil(1024),
                    }));
                }
            }
            Ok(Cmd::End) => {
                let Some(mut sess) = active.take() else {
                    crate::ble::send_line("OF\tno active ota");
                    continue;
                };
                match finish_session(&mut sess) {
                    Ok(()) => {
                        log::info!("ota: verified {} bytes, switching boot slot & restarting", sess.received);
                        let _ = ui_tx.send(crate::MainMsg::OtaUi(OtaScreen::Rebooting { label: sess.label.clone() }));
                        crate::ble::send_line("OD\tok");
                        // Give the e-ink redraw and BLE notification time to complete.
                        FreeRtos::delay_ms(900);
                        // SAFETY: triggers a clean ESP32-S3 software reset into the new OTA slot.
                        unsafe { esp_restart() };
                    }
                    Err(msg) => {
                        log::error!("ota: finish failed: {msg}");
                        sess.abort();
                        BUSY.store(false, Ordering::Relaxed);
                        crate::ble::send_line(&format!("OF\t{msg}"));
                        let _ = ui_tx.send(crate::MainMsg::OtaUi(OtaScreen::Done));
                    }
                }
            }
            Ok(Cmd::Cancel(reason)) => {
                if let Some(sess) = active.take() {
                    log::warn!("ota: cancelled ({reason}) at {}/{}", sess.received, sess.total_size);
                    sess.abort();
                    BUSY.store(false, Ordering::Relaxed);
                    crate::ble::send_line(&format!("OF\t{reason}"));
                    let _ = ui_tx.send(crate::MainMsg::OtaUi(OtaScreen::Done));
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(sess) = active.as_mut() {
                    let idle = sess.last_rx.elapsed();
                    if idle >= Duration::from_secs(20) {
                        log::warn!("ota: timed out at {}/{}", sess.received, sess.total_size);
                        if let Some(s) = active.take() {
                            s.abort();
                        }
                        BUSY.store(false, Ordering::Relaxed);
                        crate::ble::send_line("OF\ttimeout");
                        let _ = ui_tx.send(crate::MainMsg::OtaUi(OtaScreen::Done));
                    } else if idle >= Duration::from_millis(1200) && sess.received < sess.total_size {
                        // Gentle stall recovery: re-send our expected offset.
                        crate::ble::send_line(&format!("OA\t{}", sess.received));
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn begin_session(size: u32, sha256: [u8; 32], label: String) -> Result<Session, String> {
    if size < 64 * 1024 {
        return Err(format!("image too small ({size})"));
    }
    // SAFETY: ESP-IDF returns a static pointer to the next inactive OTA partition (or null).
    let part = unsafe { esp_ota_get_next_update_partition(core::ptr::null()) };
    if part.is_null() {
        return Err(String::from("brak partycji OTA (wymagany jednorazowy flash USB)"));
    }
    // SAFETY: `part` is non-null and valid for the lifetime of the app.
    let part_size = unsafe { (*part).size };
    if size > part_size {
        return Err(format!("obraz za duży ({} > {} B)", size, part_size));
    }
    let mut handle: esp_ota_handle_t = 0;
    // Use OTA_WITH_SEQUENTIAL_WRITES so sectors erase lazily per 4 KB write instead of
    // blocking BLE for several seconds up front.
    // SAFETY: `part` is valid and `handle` is an out-pointer.
    let rc = unsafe { esp_ota_begin(part, OTA_WITH_SEQUENTIAL_WRITES as usize, &mut handle) };
    if rc != ESP_OK {
        return Err(format!("esp_ota_begin err {rc}"));
    }

    let mut sha = mbedtls_sha256_context::default();
    // SAFETY: initializes an mbedTLS SHA-256 context in standard 256-bit mode (`is224 = 0`).
    unsafe {
        mbedtls_sha256_init(&mut sha);
        mbedtls_sha256_starts(&mut sha, 0);
    }

    // SAFETY: `label` inside `esp_partition_t` is a NUL-terminated C string.
    let dst_label = unsafe { CStr::from_ptr((*part).label.as_ptr()) }.to_string_lossy();
    log::info!("ota: writing {size} B ({label}) -> {dst_label}");

    let now = Instant::now();
    Ok(Session {
        part,
        handle: Some(handle),
        sha: Some(sha),
        expected_sha: sha256,
        total_size: size,
        received: 0,
        last_ack: 0,
        last_ooo_ack: now - Duration::from_secs(1),
        last_rx: now,
        last_ui_pct: 0,
        label,
        buf: Vec::with_capacity(WRITE_BUF_CAP),
    })
}

fn finish_session(sess: &mut Session) -> Result<(), String> {
    if sess.received != sess.total_size {
        return Err(format!("niekompletny obraz ({}/{})", sess.received, sess.total_size));
    }
    sess.flush_buf().map_err(|rc| format!("flash write {rc}"))?;

    let mut actual = [0u8; 32];
    let mut sha = sess.sha.take().ok_or_else(|| String::from("sha ctx missing"))?;
    // SAFETY: finishes SHA-256 into 32-byte buffer and frees context exactly once.
    unsafe {
        mbedtls_sha256_finish(&mut sha, actual.as_mut_ptr());
        mbedtls_sha256_free(&mut sha);
    }
    if actual != sess.expected_sha {
        return Err(String::from("błąd sumy SHA-256"));
    }

    let handle = sess.handle.take().ok_or_else(|| String::from("ota handle missing"))?;
    // SAFETY: validates ESP32 image header/checksum and closes the OTA handle exactly once.
    let rc = unsafe { esp_ota_end(handle) };
    if rc != ESP_OK {
        return Err(format!("esp_ota_end err {rc}"));
    }
    // SAFETY: marks the newly written inactive slot as the next boot partition.
    let rc = unsafe { esp_ota_set_boot_partition(sess.part) };
    if rc != ESP_OK {
        return Err(format!("set_boot_partition err {rc}"));
    }
    let _ = sys::ESP_OK;
    Ok(())
}

fn parse_sha256(hex: &str) -> Option<[u8; 32]> {
    let h = hex.trim().as_bytes();
    if h.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(h[i * 2])?;
        let lo = hex_nibble(h[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
