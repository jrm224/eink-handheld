//! Bluetooth LE:
//! - HID "keyboard" with media keys only, so the phone needs no app for the
//!   Media Remote.
//! - Chat link service for the phone companion app (WhatsApp bridge, see
//!   `handheld_ui::chat` for the line protocol). Both characteristics
//!   require an encrypted (bonded) link.
//!
//! Bonding keys persist in NVS (`CONFIG_BT_NIMBLE_NVS_PERSIST`), so a paired
//! phone reconnects by itself.

use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use esp32_nimble::utilities::mutex::Mutex;
use esp32_nimble::{
    enums::*, hid::*, uuid128, BLEAdvertisementData, BLECharacteristic, BLEDevice, BLEHIDDevice, NimbleProperties,
};
use handheld_ui::remote::{self, LinkStatus, MediaKey};

pub const DEVICE_NAME: &str = "E-Ink Remote";
/// Chat link service + characteristics (must match the companion app).
const LINK_SERVICE: &str = "5b1e0001-8d6a-4c7e-9f3b-2a6d4e1c7b90";
const LINK_RX: &str = "5b1e0002-8d6a-4c7e-9f3b-2a6d4e1c7b90"; // phone writes
const LINK_TX: &str = "5b1e0003-8d6a-4c7e-9f3b-2a6d4e1c7b90"; // we notify
const LINK_AUDIO: &str = "5b1e0004-8d6a-4c7e-9f3b-2a6d4e1c7b90"; // voice, we notify
const LINK_SPEECH: &str = "5b1e0005-8d6a-4c7e-9f3b-2a6d4e1c7b90"; // speech to play, phone writes
const LINK_NOTES: &str = "5b1e0006-8d6a-4c7e-9f3b-2a6d4e1c7b90"; // note audio, we notify
const LINK_OTA: &str = "5b1e0007-8d6a-4c7e-9f3b-2a6d4e1c7b90"; // OTA chunks, phone writes
/// Most line bytes per BLE packet (after the flags byte; bit 0 = more
/// follows); fewer if the negotiated MTU is smaller.
const MAX_CHUNK: usize = 508;
/// One 20 ms IMA-ADPCM block (`handheld_ui::adpcm`).
const ADPCM_BLOCK: usize = 164;

/// What the BLE stack hands to the main loop.
pub enum LinkMsg {
    /// The phone subscribed to our notifications: send the hello.
    Ready,
    /// One complete protocol line from the phone.
    Line(String),
}
const MEDIA_REPORT_ID: u8 = 0x01;

/// Consumer Control collection: 16 one-bit keys (bit order = `bit()` below).
const REPORT_MAP: &[u8] = hid!(
    (USAGE_PAGE, 0x0C),           // Consumer
    (USAGE, 0x01),                // Consumer Control
    (COLLECTION, 0x01),           // Application
    (REPORT_ID, MEDIA_REPORT_ID), //
    (USAGE_PAGE, 0x0C),           //
    (LOGICAL_MINIMUM, 0x00),      //
    (LOGICAL_MAXIMUM, 0x01),      //
    (REPORT_SIZE, 0x01),          //
    (REPORT_COUNT, 0x10),         // 16 bits
    (USAGE, 0xB5),                // bit 0: Scan Next Track
    (USAGE, 0xB6),                // bit 1: Scan Previous Track
    (USAGE, 0xB7),                // bit 2: Stop
    (USAGE, 0xCD),                // bit 3: Play/Pause
    (USAGE, 0xE2),                // bit 4: Mute
    (USAGE, 0xE9),                // bit 5: Volume Increment
    (USAGE, 0xEA),                // bit 6: Volume Decrement
    (USAGE, 0x83, 0x01),          // bit 7: AL Consumer Control Config (music app)
    (USAGE, 0x94, 0x01),          // bits 8-15: unused here
    (USAGE, 0x92, 0x01),
    (USAGE, 0x2A, 0x02),
    (USAGE, 0x21, 0x02),
    (USAGE, 0x26, 0x02),
    (USAGE, 0x24, 0x02),
    (USAGE, 0x83, 0x01),
    (USAGE, 0x8A, 0x01),
    (HIDINPUT, 0x02), // Data, Var, Abs
    (END_COLLECTION),
);

fn bit(key: MediaKey) -> u16 {
    match key {
        MediaKey::Next => 1 << 0,
        MediaKey::Previous => 1 << 1,
        MediaKey::PlayPause => 1 << 3,
        MediaKey::Mute => 1 << 4,
        MediaKey::VolumeUp => 1 << 5,
        MediaKey::VolumeDown => 1 << 6,
        MediaKey::Music => 1 << 7,
    }
}

struct Remote {
    media: Arc<Mutex<BLECharacteristic>>,
    link_tx: Arc<Mutex<BLECharacteristic>>,
    link_audio: Arc<Mutex<BLECharacteristic>>,
    link_notes: Arc<Mutex<BLECharacteristic>>,
    hid: StdMutex<BLEHIDDevice>,
}

/// Connection handle of the phone (for flow-controlled notifications).
static CONN: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(u16::MAX);

/// The connection interval in µs (0 without a connection).
pub fn interval_us() -> u32 {
    let conn = CONN.load(Ordering::Relaxed);
    // No connection (also before the stack is up, when NimBLE can't be asked).
    if conn == u16::MAX {
        return 0;
    }
    let mut desc = esp_idf_svc::sys::ble_gap_conn_desc::default();
    // SAFETY: the stack is running (a connection exists); fills `desc` for it.
    let rc = unsafe { esp_idf_svc::sys::ble_gap_conn_find(conn, &mut desc) };
    if rc == 0 { u32::from(desc.conn_itvl) * 1250 } else { 0 }
}

/// Live voice blocks dropped since boot because the link was busy.
pub static DROPPED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Lines from the phone being reassembled (cleared on disconnect).
static RX: StdMutex<handheld_ui::proto::Reassembler> = StdMutex::new(handheld_ui::proto::Reassembler::new());

// SAFETY: the NimBLE objects are only touched behind their mutexes; the
// wrapper types are plain handles into the NimBLE host.
unsafe impl Send for Remote {}
unsafe impl Sync for Remote {}

static REMOTE: OnceLock<Remote> = OnceLock::new();

/// Starts the BLE stack, the HID + chat services and advertising. Chat
/// lines from the phone go to `link` (waking the main loop immediately).
pub fn init(battery_percent: u8, link: Sender<crate::MainMsg>) -> anyhow::Result<()> {
    let device = BLEDevice::take();
    // 517-byte ATT MTU: 2x text per chunk and up to 3x 20 ms ADPCM blocks per GATT op.
    let _ = device.set_preferred_mtu(517);
    BLEDevice::set_device_name(DEVICE_NAME)?;
    device
        .security()
        .set_auth(AuthReq::Bond | AuthReq::Sc)
        .set_io_cap(SecurityIOCap::NoInputNoOutput)
        .resolve_rpa();

    let server = device.get_server();
    // Advertising is managed explicitly (`set_paused` / `poll`) so locking the
    // screen drops BLE cleanly instead of immediately re-advertising.
    server.advertise_on_disconnect(false);
    server.on_connect(|server, desc| {
        log::info!("ble: connected {:?}", desc.address());
        remote::set_status(LinkStatus::Connected);
        let conn = desc.conn_handle();
        CONN.store(conn, Ordering::Relaxed);
        link::ADVERTISING.store(false, Ordering::Relaxed);
        let _ = server; // link setup is in `poll` (no server handle needed)
        // Link setup waits for `poll` (blocking HCI calls time out when made
        // from this host-task callback).
        link::TUNED.store(false, Ordering::Relaxed);
    });
    server.on_disconnect(|_desc, reason| {
        link::SUBSCRIBED.store(false, Ordering::Relaxed);
        link::ADVERTISING.store(false, Ordering::Relaxed);
        CONN.store(u16::MAX, Ordering::Relaxed);
        RX.lock().unwrap().reset();
        crate::ota::on_disconnect();
        let paused = link::PAUSED.load(Ordering::Relaxed);
        log::info!("ble: disconnected ({reason:?}), {}", if paused { "paused" } else { "will advertise" });
        remote::set_status(LinkStatus::Waiting);
    });
    server.on_authentication_complete(|_server, _desc, result| {
        log::info!("ble: pairing {result:?}");
    });

    let mut hid = BLEHIDDevice::new(server);
    let media = hid.input_report(MEDIA_REPORT_ID);
    hid.manufacturer("E-Ink Handheld");
    hid.pnp(0x02, 0x303a, 0x4001, 0x0100);
    hid.hid_info(0x00, 0x01);
    hid.report_map(REPORT_MAP);
    hid.set_battery_level(battery_percent);

    // --- Chat link ---------------------------------------------------------
    let service = server.create_service(uuid128!(LINK_SERVICE));
    let rx = service.lock().create_characteristic(
        uuid128!(LINK_RX),
        NimbleProperties::WRITE | NimbleProperties::WRITE_NO_RSP | NimbleProperties::WRITE_ENC,
    );
    let tx_link = link.clone();
    rx.lock().on_write(move |args| {
        if let Some(line) = RX.lock().unwrap().push(args.recv_data()) {
            let _ = tx_link.send(crate::MainMsg::Link(LinkMsg::Line(line)));
        }
    });
    let link_tx = service.lock().create_characteristic(
        uuid128!(LINK_TX),
        NimbleProperties::NOTIFY | NimbleProperties::READ | NimbleProperties::READ_ENC,
    );
    let link_audio = service.lock().create_characteristic(
        uuid128!(LINK_AUDIO),
        NimbleProperties::NOTIFY | NimbleProperties::READ | NimbleProperties::READ_ENC,
    );
    let link_notes = service.lock().create_characteristic(
        uuid128!(LINK_NOTES),
        NimbleProperties::NOTIFY | NimbleProperties::READ | NimbleProperties::READ_ENC,
    );
    // Speech from the phone: u16 LE starting sequence number + 1..N IMA-ADPCM blocks.
    let speech = service.lock().create_characteristic(
        uuid128!(LINK_SPEECH),
        NimbleProperties::WRITE | NimbleProperties::WRITE_NO_RSP | NimbleProperties::WRITE_ENC,
    );
    // Straight to the player, on the NimBLE host task (its stack is raised
    // in sdkconfig.defaults for this). A separate forwarding thread was tried
    // for Live and was part of every crash since, so it is gone.
    speech.lock().on_write(|args| {
        let data = args.recv_data();
        if data.len() > 6 {
            let mut seq = u16::from_le_bytes([data[0], data[1]]);
            for chunk in data[2..].chunks(ADPCM_BLOCK) {
                if chunk.len() > 4 {
                    crate::audio::stream_chunk(seq, chunk.to_vec());
                    seq = seq.wrapping_add(1);
                }
            }
        }
    });
    // OTA firmware chunks from the phone: [offset: u32 LE | payload...].
    let ota_chr = service.lock().create_characteristic(
        uuid128!(LINK_OTA),
        NimbleProperties::WRITE | NimbleProperties::WRITE_NO_RSP | NimbleProperties::WRITE_ENC,
    );
    ota_chr.lock().on_write(|args| {
        crate::ota::on_chunk(args.recv_data());
    });
    // NOTES is the last characteristic the companion app subscribes to
    // (TX -> AUDIO -> NOTES); waiting for it ensures all subscriptions are
    // ready before we send the hello and start note uploads.
    link_notes.lock().on_subscribe(move |_chr, desc, sub| {
        if !sub.is_empty() {
            log::info!("ble: chat link ready (MTU {})", desc.mtu());
            link::SUBSCRIBED.store(true, Ordering::Relaxed);
            let _ = link.send(crate::MainMsg::Link(LinkMsg::Ready));
        }
    });

    let adv = device.get_advertising();
    // 20-30 ms advertising interval (in 0.625 ms units) for fast reconnect on unlock.
    adv.lock()
        .scan_response(false)
        .min_interval(32)
        .max_interval(48)
        .set_data(
            BLEAdvertisementData::new()
                .name(DEVICE_NAME)
                .appearance(0x03C1) // HID keyboard
                .add_service_uuid(hid.hid_service().lock().uuid()),
        )?;
    adv.lock().start()?;
    link::ADVERTISING.store(true, Ordering::Relaxed);
    remote::set_status(LinkStatus::Waiting);
    log::info!("ble: advertising as {DEVICE_NAME:?}");

    let _ = REMOTE.set(Remote { media, link_tx, link_audio, link_notes, hid: StdMutex::new(hid) });
    Ok(())
}

/// Press + release one media key (no-op when no phone is connected).
pub fn send(key: MediaKey) {
    let Some(r) = REMOTE.get() else { return };
    if remote::status() != LinkStatus::Connected {
        log::info!("ble: {key:?} ignored, no phone connected");
        return;
    }
    let press = bit(key).to_le_bytes();
    r.media.lock().set_value(&press).notify();
    esp_idf_svc::hal::delay::FreeRtos::delay_ms(15);
    r.media.lock().set_value(&[0, 0]).notify();
    log::info!("ble: sent {key:?}");
}

/// Sends one chat protocol line to the phone (split into frames). False if
/// no phone is connected / subscribed.
/// Sends one protocol line ([`send_line`]).
pub fn send_msg(msg: handheld_ui::proto::ToPhone) -> bool {
    send_line(&msg.to_string())
}

/// `seq` (u16 LE) followed by an IMA-ADPCM block.
fn seq_frame(seq: u16, block: &[u8]) -> Vec<u8> {
    [&seq.to_le_bytes()[..], block].concat()
}

pub fn send_line(line: &str) -> bool {
    let Some(r) = REMOTE.get() else { return false };
    let tx = r.link_tx.lock();
    if remote::status() != LinkStatus::Connected || tx.subscribed_count() == 0 {
        return false;
    }
    let bytes = line.as_bytes();
    // SAFETY: reads the negotiated MTU of the live connection.
    let mtu = unsafe { esp_idf_svc::sys::ble_att_mtu(CONN.load(Ordering::Relaxed)) } as usize;
    // A notification carries MTU - 3 bytes: the flags byte and the chunk.
    let chunk = mtu.saturating_sub(4).min(MAX_CHUNK);
    if bytes.is_empty() || chunk == 0 {
        return false;
    }
    // The characteristic stays locked, so lines from two threads can't interleave.
    let mut chunks = bytes.chunks(chunk).peekable();
    while let Some(c) = chunks.next() {
        let frame = [&[chunks.peek().is_some() as u8][..], c].concat();
        if !notify(&tx, &frame, 500) {
            log::warn!("ble: line cut off after the phone went away");
            return false;
        }
    }
    log::info!("ble: chat -> {:?}", line.chars().take(40).collect::<String>());
    true
}

/// How many 164-byte ADPCM blocks fit in one notification at the current MTU.
pub fn max_audio_blocks() -> usize {
    let conn = CONN.load(Ordering::Relaxed);
    if conn == u16::MAX {
        return 1;
    }
    // SAFETY: reads the negotiated MTU of the live connection.
    let mtu = unsafe { esp_idf_svc::sys::ble_att_mtu(conn) } as usize;
    // ATT notification overhead (3 B) + sequence number (2 B).
    (mtu.saturating_sub(5) / ADPCM_BLOCK).clamp(1, 3)
}

/// Sends one voice block (`seq` = u16 LE, then IMA-ADPCM, see
/// `handheld_ui::adpcm`).
pub fn send_audio(seq: u16, block: &[u8]) {
    let Some(r) = REMOTE.get() else { return };
    // Live: retry briefly (up to 4 ms) for transient congestion, else drop.
    if !notify(&r.link_audio.lock(), &seq_frame(seq, block), 3) {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Sends 1..N contiguous blocks of note audio (`seq` u16 LE + IMA-ADPCM).
/// Waits while the BLE stack's buffers are full, so uploads can go as fast as
/// the link allows. False if the phone is gone (or not subscribed).
pub fn send_note_audio(seq: u16, blocks: &[u8], wait: bool) -> bool {
    let Some(r) = REMOTE.get() else { return false };
    notify(&r.link_notes.lock(), &seq_frame(seq, blocks), if wait { 500 } else { 1 })
}

/// Notifies `frame` to the phone, trying `tries` times 2 ms apart while the
/// BLE stack's buffers are full. False if it didn't go out.
fn notify(ch: &BLECharacteristic, frame: &[u8], tries: u32) -> bool {
    for i in 0..tries {
        if i > 0 {
            esp_idf_svc::hal::delay::FreeRtos::delay_ms(2);
        }
        if remote::status() != LinkStatus::Connected || ch.subscribed_count() == 0 {
            return false;
        }
        if ch.notify_with(frame, CONN.load(Ordering::Relaxed)).is_ok() {
            return true;
        }
    }
    false
}

/// Battery level shown on the phone.
pub fn set_battery(percent: u8) {
    if let Some(r) = REMOTE.get() {
        r.hid.lock().unwrap().set_battery_level(percent);
    }
}

// --- Link parameters -----------------------------------------------------------

/// Call from the main loop: once per connection (after pairing), asks for
/// 2M PHY, 251-byte link-layer packets and fixed connection parameters.
///
/// The parameters are set once and never switched: changing them back and
/// forth during Live speech (audio streaming both ways while the phone also
/// requested its own) corrupted NimBLE's buffers and crashed the device.
/// 15–30 ms with 4 skippable events: fast enough for audio both ways and
/// note uploads, and up to ~150 ms between radio events when idle.
/// Connection interval 7.5–15 ms (in 1.25 ms units): speech needs a 20 ms
/// block 50 times a second, and the phone sends about one per event, so
/// 30 ms intervals (33 events/s) made read-aloud speech stutter.
const CONN_ITVL_MIN: u16 = 6;
const CONN_ITVL_MAX: u16 = 12;
/// The link counts as lost after 6 s of silence (in 10 ms units).
const SUPERVISION_TIMEOUT: u16 = 6000 / 10;
/// Data length extension: the largest link-layer payload and its air time (µs).
const LL_OCTETS: u16 = 251;
const LL_TIME_US: u16 = 2120;

/// True while a phone BLE connection is active.
pub fn is_connected() -> bool {
    CONN.load(Ordering::Relaxed) != u16::MAX
}

/// Pauses BLE when the screen is locked (clean disconnect + stop advertising)
/// and resumes fast advertising on unlock. Idempotent.
pub fn set_paused(paused: bool) {
    if link::PAUSED.swap(paused, Ordering::Relaxed) == paused || REMOTE.get().is_none() {
        return;
    }
    let device = BLEDevice::take();
    if paused {
        let _ = device.get_advertising().lock().stop();
        link::ADVERTISING.store(false, Ordering::Relaxed);
        let conn = CONN.load(Ordering::Relaxed);
        if conn != u16::MAX {
            log::info!("ble: paused (locked), disconnecting");
            let _ = device.get_server().disconnect(conn);
        } else {
            log::info!("ble: paused (locked), advertising stopped");
        }
    } else if CONN.load(Ordering::Relaxed) == u16::MAX {
        start_advertising();
        log::info!("ble: resumed (unlocked), advertising");
    }
}

fn start_advertising() {
    if REMOTE.get().is_none() {
        return;
    }
    if BLEDevice::take().get_advertising().lock().start().is_ok() {
        link::ADVERTISING.store(true, Ordering::Relaxed);
    }
}

pub fn poll() {
    if !link::PAUSED.load(Ordering::Relaxed)
        && CONN.load(Ordering::Relaxed) == u16::MAX
        && !link::ADVERTISING.load(Ordering::Relaxed)
    {
        start_advertising();
        return;
    }
    if !link::SUBSCRIBED.load(Ordering::Relaxed) || link::TUNED.swap(true, Ordering::Relaxed) {
        return;
    }
    let conn = CONN.load(Ordering::Relaxed);
    let m = esp_idf_svc::sys::BLE_GAP_LE_PHY_2M_MASK as u8;
    let params = esp_idf_svc::sys::ble_gap_upd_params {
        itvl_min: CONN_ITVL_MIN,
        itvl_max: CONN_ITVL_MAX,
        // Never skip events: a skipping handheld doesn't listen, so the
        // phone's speech packets would wait for the next event it does.
        latency: 0,
        supervision_timeout: SUPERVISION_TIMEOUT,
        min_ce_len: 0,
        max_ce_len: 0,
    };
    // SAFETY: NimBLE host calls from the main task with a live connection
    // handle; `params` outlives the call.
    let cur_us = interval_us();
    let (phy, len, upd) = unsafe {
        let phy = esp_idf_svc::sys::ble_gap_set_prefered_le_phy(conn, m, m, 0);
        let len = esp_idf_svc::sys::ble_gap_set_data_len(conn, LL_OCTETS, LL_TIME_US);
        // If Android already negotiated <= 15 ms (CONNECTION_PRIORITY_HIGH),
        // don't send a competing parameter update.
        let upd = if cur_us == 0 || cur_us > 15_000 {
            esp_idf_svc::sys::ble_gap_update_params(conn, &params)
        } else {
            0
        };
        (phy, len, upd)
    };
    log::info!(
        "ble: requested 2M PHY (rc {phy}), {LL_OCTETS}-byte packets (rc {len}), interval now {cur_us} us (upd rc {upd})"
    );
}

mod link {
    use std::sync::atomic::AtomicBool;

    /// Paired and subscribed (safe to run link procedures).
    pub static SUBSCRIBED: AtomicBool = AtomicBool::new(false);
    /// [`super::poll`] has set this connection up.
    pub static TUNED: AtomicBool = AtomicBool::new(false);
    /// BLE paused while the screen is locked.
    pub static PAUSED: AtomicBool = AtomicBool::new(false);
    /// Advertising is currently active.
    pub static ADVERTISING: AtomicBool = AtomicBool::new(false);
}
