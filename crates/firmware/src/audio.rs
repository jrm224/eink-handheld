//! Speaker + microphone: ES8311 codec (I2C 0x18) + I2S0 (full duplex) +
//! speaker amplifier.
//!
//! Pins (Waveshare board_cfg `S3_ePaper_1_54`): MCLK 14, BCLK 15, WS 38,
//! DOUT 45 (to the codec's DAC), DIN 16 (from its ADC), PA enable 46.
//! Format: I2S Philips, 16 kHz, 16-bit stereo frames (the codec plays the
//! left slot; the mic arrives in the left slot), MCLK = 256 × fs.
//!
//! The codec registers are set once at boot (the I2C bus is then handed to
//! the touch/input thread); afterwards only I2S and the PA pin are used.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Result;
use esp_idf_svc::hal::delay::{FreeRtos, BLOCK};
use esp_idf_svc::hal::gpio::{Output, PinDriver};
use esp_idf_svc::hal::i2c::I2cDriver;
use esp_idf_svc::hal::i2s::config::{DataBitWidth, StdConfig};
use esp_idf_svc::hal::i2s::{I2sBiDir, I2sDriver};

pub const SAMPLE_RATE: u32 = 16_000;
const ES8311_ADDR: u8 = 0x18;
/// DAC volume register 0x32: 0xBF = 0 dB, 0.5 dB per step. 0x9F = -16 dB
/// (testing level; the first chimes at -5.5 dB were too loud).
const DAC_VOLUME: u8 = 0x9F;
/// Mic PGA gain, register 0x16 bits 2:0 in 6 dB steps (6 = +36 dB; at +24 dB
/// normal speech at 30 cm peaked at only -29 dBFS).
const MIC_GAIN: u8 = 6;
/// A capture chunk and a speech block: 20 ms.
const CHUNK_MS: usize = 20;
pub const CHUNK_SAMPLES: usize = SAMPLE_RATE as usize * CHUNK_MS / 1000;
/// At least the I2S DMA ring (esp-idf-hal's default 6 × 240 frames = 90 ms):
/// this much silence pushes out everything queued before it.
const DMA_RING_SAMPLES: usize = 5 * CHUNK_SAMPLES;
/// Microphone chunks waiting for the encoder: 0.5 s (16 KB).
const CAPTURE_QUEUE: usize = 25;
/// No speech data for this long: the utterance has ended, play what is queued.
const QUIET: Duration = Duration::from_millis(300);

pub enum AudioCmd {
    /// Short two-tone confirmation sound.
    Chime,
    /// Play mono 16 kHz PCM.
    Pcm(Vec<i16>),
    /// Record mono 16 kHz PCM in [`CHUNK_SAMPLES`] chunks into `sink` until
    /// `stop` is set or `max_ms` passes. An empty chunk marks the end.
    Capture { sink: SyncSender<Vec<i16>>, stop: Arc<AtomicBool>, max_ms: u32 },
    /// Play IMA-ADPCM blocks as they arrive (speech streamed from the
    /// phone); ends after [`STREAM_GAP`] without data or once [`GEN`] moves
    /// on from its generation.
    Stream(Receiver<Vec<u8>>, u32),
}

/// A stream ends when no audio arrived for this long (and nothing is queued).
const STREAM_GAP: Duration = Duration::from_millis(1500);
/// Blocks (20 ms each) buffered before playback starts / resumes. With 3-block
/// (60 ms) BLE packets and a 15 ms link, 9 blocks (180 ms) starts audio fast
/// while still absorbing transient jitter.
const PREBUFFER: usize = 9;
const REBUFFER: usize = 9;
static PLAYER: OnceLock<Sender<AudioCmd>> = OnceLock::new();
/// Sink of the stream being played (None = no stream running).
static STREAM: Mutex<Option<Sender<Vec<u8>>>> = Mutex::new(None);
static PLAYING: AtomicBool = AtomicBool::new(false);
/// Pauses in streamed speech since boot (the jitter buffer ran dry mid-utterance).
pub static UNDERRUNS: AtomicU32 = AtomicU32::new(0);
/// Playback generation: bumped by every stop and every new stream; whatever
/// is playing stops once it differs from the value it started with.
static GEN: AtomicU32 = AtomicU32::new(0);
/// After a stop, drop speech frames until the next utterance (sequence 0):
/// frames already on their way must not restart the sound.
static MUTE_UNTIL_NEXT: AtomicBool = AtomicBool::new(false);
/// Keep the speaker amplifier off (console `mute`, for silent testing; not
/// persisted).
static MUTED: AtomicBool = AtomicBool::new(false);
/// The microphone is recording.
static CAPTURING: AtomicBool = AtomicBool::new(false);

/// Keeps the speaker silent until reboot.
pub fn mute() {
    MUTED.store(true, Ordering::Relaxed);
}

/// The microphone is recording (no light sleep meanwhile).
pub fn is_capturing() -> bool {
    CAPTURING.load(Ordering::Relaxed)
}

/// Max wait for the I2S DMA to accept a block before giving up.
const WRITE_TIMEOUT: u32 = 1000;

/// Marks the speaker busy; clears it on every exit path (incl. errors), so
/// the UI never stays in "press = stop playback" mode.
struct Playing;
impl Playing {
    fn start() -> Self {
        PLAYING.store(true, Ordering::Relaxed);
        Playing
    }
}
impl Drop for Playing {
    fn drop(&mut self) {
        PLAYING.store(false, Ordering::Relaxed);
    }
}

fn amp_on(pa: &mut PinDriver<'_, Output>) -> Result<()> {
    if !MUTED.load(Ordering::Relaxed) {
        pa.set_high()?;
    }
    Ok(())
}

/// Queues streamed audio (IMA-ADPCM block `seq` of an utterance), starting
/// a new stream if none is running.
pub fn stream_chunk(seq: u16, block: Vec<u8>) {
    let Some(player) = PLAYER.get() else { return };
    if seq == 0 {
        MUTE_UNTIL_NEXT.store(false, Ordering::Relaxed);
    } else if MUTE_UNTIL_NEXT.load(Ordering::Relaxed) {
        return;
    }
    let mut sink = STREAM.lock().unwrap();
    let block = match sink.as_ref() {
        Some(tx) => match tx.send(block) {
            Ok(()) => return,
            Err(mpsc::SendError(b)) => b,
        },
        None => block,
    };
    let (tx, rx) = mpsc::channel();
    let _ = tx.send(block);
    let gen = GEN.fetch_add(1, Ordering::Relaxed) + 1;
    log::info!("audio: new speech stream");
    if player.send(AudioCmd::Stream(rx, gen)).is_ok() {
        *sink = Some(tx);
    }
}

/// Speaker playing (streamed speech, chime or PCM).
pub fn is_playing() -> bool {
    PLAYING.load(Ordering::Relaxed)
}

/// Records the microphone as 20 ms IMA-ADPCM blocks, passing each to
/// `on_block(seq, block)` on a small thread; `on_done(blocks)` runs when the
/// recording ends (stop flag, `max_ms` or error). Returns the stop flag.
pub fn record_adpcm(
    player: &Sender<AudioCmd>,
    max_ms: u32,
    mut on_block: impl FnMut(u32, &[u8]) + Send + 'static,
    on_done: impl FnOnce(u32) + Send + 'static,
) -> Option<Arc<AtomicBool>> {
    stop_playback();
    let stop = Arc::new(AtomicBool::new(false));
    // Bounded: if the encoder falls behind (slow flash, a busy link), the
    // microphone waits and drops audio instead of filling the heap.
    let (tx, rx) = mpsc::sync_channel::<Vec<i16>>(CAPTURE_QUEUE);
    player.send(AudioCmd::Capture { sink: tx, stop: stop.clone(), max_ms }).ok()?;
    let spawned = crate::spawn_named("record", 6, move || {
        let mut enc = handheld_ui::adpcm::Encoder::default();
        let mut seq = 0;
        while let Ok(chunk) = rx.recv() {
            if chunk.is_empty() {
                break;
            }
            on_block(seq, &enc.encode_block(&chunk));
            seq += 1;
        }
        on_done(seq);
    });
    if spawned.is_err() {
        stop.store(true, Ordering::Relaxed);
        return None;
    }
    Some(stop)
}

/// Stops playback right away (within one 20 ms chunk).
pub fn stop_playback() {
    MUTE_UNTIL_NEXT.store(true, Ordering::Relaxed);
    let mut sink = STREAM.lock().unwrap();
    GEN.fetch_add(1, Ordering::Relaxed);
    *sink = None;
}

fn w(i2c: &mut I2cDriver<'_>, reg: u8, val: u8) -> Result<()> {
    i2c.write(ES8311_ADDR, &[reg, val], BLOCK)?;
    Ok(())
}

fn r(i2c: &mut I2cDriver<'_>, reg: u8) -> Result<u8> {
    let mut b = [0u8; 1];
    i2c.write_read(ES8311_ADDR, &[reg], &mut b, BLOCK)?;
    Ok(b[0])
}

/// Powers up the ES8311 DAC path (port of esp_codec_dev's es8311 open /
/// config_sample / start for slave mode, MCLK from the ESP32, 16 kHz).
pub fn init_codec(i2c: &mut I2cDriver<'_>) -> Result<()> {
    let id = (r(i2c, 0xFD)?, r(i2c, 0xFE)?);
    log::info!("ES8311 chip id {:02X}{:02X}", id.0, id.1);
    // open
    w(i2c, 0x44, 0x08)?; // I2C noise immunity (written twice, as upstream)
    w(i2c, 0x44, 0x08)?;
    for (reg, val) in [
        (0x01, 0x30),
        (0x02, 0x00),
        (0x03, 0x10),
        (0x16, 0x24),
        (0x04, 0x10),
        (0x05, 0x00),
        (0x0B, 0x00),
        (0x0C, 0x00),
        (0x10, 0x1F),
        (0x11, 0x7F),
        (0x00, 0x80), // slave mode
        (0x01, 0x3F), // MCLK from pin, clocks on
    ] {
        w(i2c, reg, val)?;
    }
    let v = r(i2c, 0x06)? & !0x20; // SCLK not inverted
    w(i2c, 0x06, v)?;
    w(i2c, 0x13, 0x10)?;
    w(i2c, 0x1B, 0x0A)?;
    w(i2c, 0x1C, 0x6A)?;
    w(i2c, 0x44, 0x08)?;
    // I2S Philips, 16-bit
    let dac = (r(i2c, 0x09)? & 0xFC) | 0x0C;
    let adc = (r(i2c, 0x0A)? & 0xFC) | 0x0C;
    w(i2c, 0x09, dac)?;
    w(i2c, 0x0A, adc)?;
    // clocks for 16 kHz @ MCLK 4.096 MHz: pre_div 1, mult 1, adc/dac div 1,
    // single speed, LRCK div 0x00FF (256), BCLK div 4, ADC OSR 0x10, DAC OSR 0x20
    let v = r(i2c, 0x02)? & 0x07;
    w(i2c, 0x02, v)?;
    w(i2c, 0x05, 0x00)?;
    let v = r(i2c, 0x03)? & 0x80;
    w(i2c, 0x03, v | 0x10)?;
    let v = r(i2c, 0x04)? & 0x80;
    w(i2c, 0x04, v | 0x20)?;
    let v = r(i2c, 0x07)? & 0xC0;
    w(i2c, 0x07, v)?;
    w(i2c, 0x08, 0xFF)?;
    let v = r(i2c, 0x06)? & 0xE0;
    w(i2c, 0x06, v | 0x03)?;
    // start, DAC only
    w(i2c, 0x00, 0x80)?;
    w(i2c, 0x01, 0x3F)?;
    let dac = r(i2c, 0x09)? & !0x40; // enable serial data in (DAC)
    let adc = r(i2c, 0x0A)? & !0x40; // ADC serial out on (microphone)
    w(i2c, 0x09, dac)?;
    w(i2c, 0x0A, adc)?;
    for (reg, val) in [(0x17, 0xBF), (0x0E, 0x02), (0x12, 0x00), (0x14, 0x1A), (0x0D, 0x01), (0x15, 0x40), (0x37, 0x08), (0x45, 0x00)] {
        w(i2c, reg, val)?;
    }
    w(i2c, 0x32, DAC_VOLUME)?;
    let v = r(i2c, 0x16)? & !0x07;
    w(i2c, 0x16, v | MIC_GAIN)?;
    let v = r(i2c, 0x31)? & 0x9F; // unmute
    w(i2c, 0x31, v)?;
    log::info!("ES8311 DAC + ADC ready");
    Ok(())
}

/// Creates the full-duplex I2S channel (starts MCLK so the codec can be
/// configured).
pub fn new_i2s<'d>(
    i2s: impl esp_idf_svc::hal::i2s::I2s + 'd,
    bclk: impl esp_idf_svc::hal::gpio::InputPin + esp_idf_svc::hal::gpio::OutputPin + 'd,
    din: impl esp_idf_svc::hal::gpio::InputPin + 'd,
    dout: impl esp_idf_svc::hal::gpio::OutputPin + 'd,
    mclk: impl esp_idf_svc::hal::gpio::InputPin + esp_idf_svc::hal::gpio::OutputPin + 'd,
    ws: impl esp_idf_svc::hal::gpio::InputPin + esp_idf_svc::hal::gpio::OutputPin + 'd,
) -> Result<I2sDriver<'d, I2sBiDir>> {
    let cfg = StdConfig::philips(SAMPLE_RATE, DataBitWidth::Bits16);
    let mut drv = I2sDriver::new_std_bidir(i2s, &cfg, bclk, din, dout, Some(mclk), ws)?;
    // In full-duplex mode TX only clocks out data while RX runs too, so both
    // stay enabled (unread mic data is simply overwritten by the DMA).
    drv.tx_enable()?;
    drv.rx_enable()?;
    Ok(drv)
}

pub fn spawn(mut i2s: I2sDriver<'static, I2sBiDir>, mut pa: PinDriver<'static, Output>) -> Result<Sender<AudioCmd>> {
    let (tx, rx): (Sender<AudioCmd>, Receiver<AudioCmd>) = mpsc::channel();
    let _ = PLAYER.set(tx.clone());
    pa.set_low()?;
    crate::spawn_named("audio", 8, move || {
        while let Ok(cmd) = rx.recv() {
            let pcm = match cmd {
                AudioCmd::Chime => chime(),
                AudioCmd::Pcm(p) => p,
                AudioCmd::Stream(chunks, gen) => {
                    if let Err(e) = play_stream(&mut i2s, &mut pa, &chunks, gen) {
                        log::error!("audio: stream failed: {e:?}");
                        let _ = pa.set_low();
                    }
                    // Unless a stop or a newer stream took over, the sink is still ours.
                    let mut sink = STREAM.lock().unwrap();
                    if GEN.load(Ordering::Relaxed) == gen {
                        *sink = None;
                    }
                    continue;
                }
                AudioCmd::Capture { sink, stop, max_ms } => {
                    CAPTURING.store(true, Ordering::Relaxed);
                    if let Err(e) = capture(&mut i2s, &sink, &stop, max_ms) {
                        log::error!("audio: capture failed: {e:?}");
                    }
                    CAPTURING.store(false, Ordering::Relaxed);
                    let _ = sink.send(Vec::new());
                    continue;
                }
            };
            if let Err(e) = play(&mut i2s, &mut pa, &pcm) {
                log::error!("audio: playback failed: {e:?}");
                let _ = pa.set_low();
            }
        }
    })?;
    Ok(tx)
}

fn capture(i2s: &mut I2sDriver<'_, I2sBiDir>, sink: &SyncSender<Vec<i16>>, stop: &AtomicBool, max_ms: u32) -> Result<()> {
    let mut raw = vec![0u8; CHUNK_SAMPLES * 4];
    let chunks = max_ms as usize / CHUNK_MS;
    // Drain stale DMA buffers, then drop 100 ms more (codec settling).
    while matches!(i2s.read(&mut raw, 0), Ok(n) if n > 0) {}
    for _ in 0..5 {
        i2s.read(&mut raw, BLOCK)?;
    }
    for _ in 0..chunks {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let mut got = 0;
        while got < raw.len() {
            got += i2s.read(&mut raw[got..], BLOCK)?;
        }
        // Stereo frames -> left slot.
        let mono: Vec<i16> = raw.chunks_exact(4).map(|f| i16::from_le_bytes([f[0], f[1]])).collect();
        if sink.send(mono).is_err() {
            break;
        }
    }
    Ok(())
}

fn write_mono(i2s: &mut I2sDriver<'_, I2sBiDir>, frame: &mut Vec<u8>, chunk: &[i16]) -> Result<()> {
    frame.clear();
    for &s in chunk {
        let b = s.to_le_bytes();
        frame.extend_from_slice(&b);
        frame.extend_from_slice(&b);
    }
    i2s.write_all(frame, WRITE_TIMEOUT)?;
    Ok(())
}

/// Plays streamed speech (IMA-ADPCM blocks) through a jitter buffer: starts
/// once [`PREBUFFER`] blocks are queued (or the utterance has clearly
/// ended), and on an underrun pauses with silence until [`REBUFFER`] blocks
/// are back, so a weak BLE link causes the odd pause instead of stutter.
fn play_stream(i2s: &mut I2sDriver<'_, I2sBiDir>, pa: &mut PinDriver<'_, Output>, blocks: &Receiver<Vec<u8>>, gen: u32) -> Result<()> {
    let _busy = Playing::start();
    amp_on(pa)?;
    let mut frame = Vec::with_capacity(2048);
    let mut queue = std::collections::VecDeque::new();
    let (mut playing, mut last_data, mut n, mut underruns) = (false, std::time::Instant::now(), 0usize, 0u32);
    let current = || GEN.load(Ordering::Relaxed) == gen;
    while current() {
        // While playing the queue only needs topping up; otherwise wait a bit.
        let wait = if playing && !queue.is_empty() { Duration::ZERO } else { Duration::from_millis(20) };
        match blocks.recv_timeout(wait) {
            Ok(b) => {
                queue.push_back(b);
                last_data = std::time::Instant::now();
                while let Ok(b) = blocks.try_recv() {
                    queue.push_back(b);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) if queue.is_empty() => break,
            Err(_) if queue.is_empty() && last_data.elapsed() >= STREAM_GAP => break,
            Err(_) => {}
        }
        let quiet = last_data.elapsed() >= QUIET;
        if !playing && (queue.len() >= if n == 0 { PREBUFFER } else { REBUFFER } || (quiet && !queue.is_empty())) {
            playing = true;
            // Only a gap that audio resumes after is a real underrun (the
            // queue also runs dry at the end of every utterance).
            underruns += u32::from(n > 0);
            UNDERRUNS.fetch_add(u32::from(n > 0), Ordering::Relaxed);
        }
        // (Only take a block when playing; while buffering, keep them.)
        match if playing { queue.pop_front() } else { None } {
            Some(b) => {
                let pcm = handheld_ui::adpcm::decode_block(&b);
                write_mono(i2s, &mut frame, &pcm)?;
                n += pcm.len();
            }
            // Underrun: overwrite the whole DMA ring with silence so
            // it can't loop stale audio, then keep it fed while rebuffering.
            None if playing => {
                playing = false;
                write_mono(i2s, &mut frame, &[0i16; DMA_RING_SAMPLES])?;
            }
            None if n > 0 => write_mono(i2s, &mut frame, &[0i16; CHUNK_SAMPLES])?,
            None => {}
        }
    }
    write_mono(i2s, &mut frame, &[0i16; DMA_RING_SAMPLES])?; // play out what is queued
    pa.set_low()?;
    log::info!("audio: stream played {:.1} s, {underruns} underrun(s){}", n as f32 / SAMPLE_RATE as f32, if current() { "" } else { " (stopped)" });
    Ok(())
}

fn play(i2s: &mut I2sDriver<'_, I2sBiDir>, pa: &mut PinDriver<'_, Output>, pcm: &[i16]) -> Result<()> {
    let _busy = Playing::start();
    let gen = GEN.load(Ordering::Relaxed);
    amp_on(pa)?;
    FreeRtos::delay_ms(20); // amplifier settle
    // Mono -> stereo frames, plus a short tail of silence to flush the DMA.
    let mut frame = Vec::with_capacity(1024);
    let silence = [0i16; 256];
    let tail = std::iter::repeat_n(&silence[..], SAMPLE_RATE as usize / 20 / 256 + 1);
    for chunk in pcm.chunks(256).chain(tail) {
        frame.clear();
        for &s in chunk {
            let b = s.to_le_bytes();
            frame.extend_from_slice(&b);
            frame.extend_from_slice(&b);
        }
        if GEN.load(Ordering::Relaxed) != gen {
            break;
        }
        i2s.write_all(&frame, WRITE_TIMEOUT)?;
    }
    FreeRtos::delay_ms(30);
    pa.set_low()?;
    log::info!("audio: played {} samples", pcm.len());
    Ok(())
}

/// 880 Hz then 1320 Hz, with short fades to avoid clicks.
fn chime() -> Vec<i16> {
    let mut out = Vec::new();
    for (freq, ms) in [(880.0f32, 110u32), (1320.0, 170)] {
        let n = SAMPLE_RATE * ms / 1000;
        let fade = (SAMPLE_RATE / 200) as f32; // 5 ms
        for i in 0..n {
            let t = i as f32 / SAMPLE_RATE as f32;
            let env = (i as f32 / fade).min(1.0).min((n - i) as f32 / fade);
            let s = (2.0 * core::f32::consts::PI * freq * t).sin() * env * 0.3;
            out.push((s * i16::MAX as f32) as i16);
        }
    }
    out
}
