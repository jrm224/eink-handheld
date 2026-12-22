//! Chat with one allow-listed contact, bridged from WhatsApp by the phone
//! companion app over BLE. Persistent log of the last [`MAX_MESSAGES`]
//! messages plus the wire protocol shared with the app.
//!
//! # Wire protocol (UTF-8 lines, tab-separated, one message per frame)
//!
//! Phone → handheld:
//! - `M\t<id>\t<mine 0|1>\t<unix>\t<text>`: a message (id assigned by the
//!   phone, increasing). `mine` = sent by the user from the phone.
//! - `S\t<id>\t<ok|err>`: result of a reply the handheld requested.
//! - `T\t<unix>\t<utc offset s>`: phone clock + time zone, sent on connect.
//! - `X\t<id>\t<text>`: transcript of voice recording `id`.
//! - `E\t<id>\t<message>`: voice recording `id` could not be transcribed
//!   (or Gemini failed).
//! - `A\t<id>\t<question>\t<answer>`: Gemini's answer to voice question `id`.
//!
//! Handheld → phone:
//! - `H\t<last id>`: hello on connect; the phone resends newer messages.
//! - `R\t<id>\t<text>`: send this reply (ids from the handheld have bit 31 set).
//! - `V\tbegin\t<id>[\tgemini\t<new chat 0|1>\t<speak 0|1>]`, `V\tend|cancel\t<id>`:
//!   a voice recording (dictation, or a question for Gemini); its audio goes over the
//!   separate audio characteristic as IMA-ADPCM blocks ([`crate::adpcm`])
//!   prefixed with a u16 LE sequence number.
//!
//! Frames longer than the BLE MTU are split by the transport (see the
//! firmware's `ble.rs` and the app's `Link.kt`).

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::app::Platform;
use crate::blob::{Reader, Writer};

pub const MAX_MESSAGES: usize = 50;
/// Longest stored message text in bytes (longer ones are cut with "…").
pub const MAX_TEXT: usize = 400;
/// Ids of replies created on the handheld.
pub const DEVICE_ID_BIT: u32 = 1 << 31;
const KEY: &str = "wa_log";
const VERSION: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Received,
    /// Reply handed to the phone, waiting for its result.
    Pending,
    Sent,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub id: u32,
    pub mine: bool,
    /// Unix time of the message.
    pub time: u32,
    pub status: Status,
    pub text: String,
}

/// Something that arrived from the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEvent {
    Message { id: u32, mine: bool, time: u32, text: String },
    Status { id: u32, ok: bool },
    Clock { unix: i64, utc_offset_s: i32 },
    /// Transcript of a voice recording, or the reason it failed.
    Transcript { id: u32, text: Result<String, String> },
    /// Gemini's answer to voice question `id` (`question` = what it heard).
    Answer { id: u32, question: String, answer: String },
    /// The messages were read on the phone (WhatsApp cleared its notification).
    Read,
}

impl ChatEvent {
    /// Parses one protocol line from the phone.
    pub fn parse(line: &str) -> Option<Self> {
        let mut f = line.splitn(5, '\t');
        match f.next()? {
            "M" => {
                let id = f.next()?.parse().ok()?;
                let mine = f.next()? == "1";
                let time = f.next()?.parse().ok()?;
                let text = String::from(f.next().unwrap_or(""));
                Some(ChatEvent::Message { id, mine, time, text })
            }
            "S" => {
                let id = f.next()?.parse().ok()?;
                let ok = f.next()? == "ok";
                Some(ChatEvent::Status { id, ok })
            }
            "X" | "E" => {
                let ok = line.starts_with('X');
                let mut f = line.splitn(3, '\t').skip(1);
                let id = f.next()?.parse().ok()?;
                let text = String::from(f.next().unwrap_or("").trim());
                Some(ChatEvent::Transcript { id, text: if ok { Ok(text) } else { Err(text) } })
            }
            "A" => {
                let mut f = line.splitn(4, '\t').skip(1);
                let id = f.next()?.parse().ok()?;
                let question = String::from(f.next()?);
                let answer = String::from(f.next().unwrap_or(""));
                Some(ChatEvent::Answer { id, question, answer })
            }
            "U" => Some(ChatEvent::Read),
            "T" => {
                let unix = f.next()?.parse().ok().filter(|&u| crate::time::plausible(u))?;
                let utc_offset_s = f.next()?.parse().ok()?;
                Some(ChatEvent::Clock { unix, utc_offset_s })
            }
            _ => None,
        }
    }
}

static UNREAD: AtomicBool = AtomicBool::new(false);

/// Unread messages from the contact (drives the header badge).
pub fn has_unread() -> bool {
    UNREAD.load(Ordering::Relaxed)
}


/// Emoji and other symbols the e-ink fonts lack, as short text.
pub fn display_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let rep = match c {
            '\u{FE0F}' | '\u{200D}' => "",
            '❤' | '💕' | '💖' | '💗' | '😍' | '🥰' => "<3",
            '🙂' | '😊' | '☺' | '😀' | '😃' | '😄' => ":)",
            '😁' | '😆' => ":D",
            '😂' | '🤣' => "xD",
            '😘' | '😗' | '😚' => ":*",
            '😉' => ";)",
            '😢' | '😭' | '🙁' | '☹' => ":(",
            '😮' | '😲' => ":O",
            '😛' | '😜' | '😝' => ":P",
            '👍' => "(y)",
            '👎' => "(n)",
            '🙏' => "(dzięki)",
            '🔥' => "(ogień)",
            '🎉' => "(hura)",
            c if (c as u32) >= 0x1F000 || ('\u{2600}'..='\u{27BF}').contains(&c) => "*",
            _ => {
                out.push(c);
                continue;
            }
        };
        out.push_str(rep);
    }
    out
}

/// Persistent chat log (one NVS blob).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Log {
    pub messages: Vec<Message>,
    pub unread: u16,
    pub next_reply: u32,
}

impl Log {
    pub fn load(ctx: &mut dyn Platform) -> Self {
        Self::load_with_offset(ctx).0
    }

    /// At boot: loads the log and restores the unread badge and the phone's
    /// time zone saved with it.
    pub fn restore(ctx: &mut dyn Platform) -> Self {
        let (log, offset) = Self::load_with_offset(ctx);
        UNREAD.store(log.unread > 0, Ordering::Relaxed);
        if let Some(s) = offset {
            crate::time::set_utc_offset(s);
        }
        log
    }

    fn load_with_offset(ctx: &mut dyn Platform) -> (Self, Option<i32>) {
        ctx.load_vec(KEY, MAX_MESSAGES * (MAX_TEXT + 16) + 16)
            .and_then(|b| Self::decode(&b))
            .map_or_else(Default::default, |(log, off)| (log, Some(off)))
    }

    pub fn save(&self, ctx: &mut dyn Platform) {
        UNREAD.store(self.unread > 0, Ordering::Relaxed);
        ctx.save(KEY, &self.encode());
    }

    fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(VERSION).u16(self.unread).u32(self.next_reply).i32(crate::time::utc_offset_s()).u16(self.messages.len() as u16);
        for m in &self.messages {
            let st = match m.status {
                Status::Received => 0,
                Status::Pending => 1,
                Status::Sent => 2,
                Status::Failed => 3,
            };
            w.u32(m.id).u8(m.mine as u8 | st << 1).u32(m.time).str16(&m.text);
        }
        w.finish()
    }

    /// The log and the phone's UTC offset saved with it.
    fn decode(b: &[u8]) -> Option<(Self, i32)> {
        let mut r = Reader::new(b);
        r.version(VERSION)?;
        let (unread, next_reply, utc_offset, n) = (r.u16()?, r.u32()?, r.i32()?, r.u16()?);
        let messages = (0..n)
            .map(|_| {
                let (id, flags, time, text) = (r.u32()?, r.u8()?, r.u32()?, r.str16()?);
                let status = match flags >> 1 {
                    1 => Status::Pending,
                    2 => Status::Sent,
                    3 => Status::Failed,
                    _ => Status::Received,
                };
                Some(Message { id, mine: flags & 1 == 1, time, status, text })
            })
            .collect::<Option<_>>()?;
        Some((Self { messages, unread, next_reply }, utc_offset))
    }

    /// Highest phone-assigned id (for the `H` resync request).
    pub fn last_phone_id(&self) -> u32 {
        self.messages.iter().filter(|m| m.id & DEVICE_ID_BIT == 0).map(|m| m.id).max().unwrap_or(0)
    }

    fn push(&mut self, m: Message) {
        // Keep time order (resent history may arrive late).
        let pos = self.messages.iter().rposition(|x| x.time <= m.time).map_or(0, |i| i + 1);
        self.messages.insert(pos, m);
        if self.messages.len() > MAX_MESSAGES {
            self.messages.remove(0);
        }
    }

    /// Applies an event from the phone. Returns true if the log changed.
    /// Incoming messages count as unread unless `reading` (chat open).
    pub fn apply(&mut self, ev: &ChatEvent, reading: bool) -> bool {
        match ev {
            ChatEvent::Message { id, mine, time, text } => {
                if self.messages.iter().any(|m| m.id == *id) {
                    return false;
                }
                let text = capped(text);
                // The phone also reports our own replies once WhatsApp shows
                // them: merge with the pending/sent copy instead of doubling.
                if *mine {
                    if let Some(m) = self.messages.iter_mut().rev().take(10).find(|m| {
                        m.mine && m.id & DEVICE_ID_BIT != 0 && m.text == text && m.status != Status::Failed
                    }) {
                        m.status = Status::Sent;
                        return true;
                    }
                }
                let status = if *mine { Status::Sent } else { Status::Received };
                self.push(Message { id: *id, mine: *mine, time: *time, status, text });
                if !mine && !reading {
                    self.unread = self.unread.saturating_add(1);
                }
                true
            }
            ChatEvent::Status { id, ok } => match self.messages.iter_mut().find(|m| m.id == *id) {
                Some(m) => {
                    m.status = if *ok { Status::Sent } else { Status::Failed };
                    true
                }
                None => false,
            },
            ChatEvent::Read => {
                let changed = self.unread > 0;
                self.unread = 0;
                changed
            }
            ChatEvent::Clock { .. } | ChatEvent::Transcript { .. } | ChatEvent::Answer { .. } => false,
        }
    }

    /// Adds a reply written on the handheld; returns its id.
    pub fn add_reply(&mut self, text: &str, now_unix: u32, status: Status) -> u32 {
        self.next_reply = self.next_reply.wrapping_add(1) & !DEVICE_ID_BIT;
        let id = self.next_reply | DEVICE_ID_BIT;
        self.push(Message { id, mine: true, time: now_unix, status, text: capped(text) });
        id
    }
}

/// `text` cut to [`MAX_TEXT`] bytes (with "…"), so the log always fits its
/// load buffer.
fn capped(text: &str) -> String {
    if text.len() <= MAX_TEXT {
        return text.into();
    }
    crate::text::cut(text, MAX_TEXT) + "…"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;

    fn msg(id: u32, mine: bool, time: u32, text: &str) -> ChatEvent {
        ChatEvent::Message { id, mine, time, text: text.into() }
    }

    #[test]
    fn parse_protocol_lines() {
        assert_eq!(ChatEvent::parse("M\t7\t0\t1700000000\tHej\tco tam?"), Some(msg(7, false, 1_700_000_000, "Hej\tco tam?")));
        assert_eq!(ChatEvent::parse("S\t2147483649\tok"), Some(ChatEvent::Status { id: 2_147_483_649, ok: true }));
        assert_eq!(ChatEvent::parse("T\t1700000000\t7200"), Some(ChatEvent::Clock { unix: 1_700_000_000, utc_offset_s: 7200 }));
        assert_eq!(ChatEvent::parse("T\t1700000000000\t7200"), None, "milliseconds");
        assert_eq!(ChatEvent::parse("T\t0\t0"), None, "unset clock");
        assert_eq!(ChatEvent::parse("Q\t1"), None);
        assert_eq!(ChatEvent::parse("X\t9\tjuż jadę"), Some(ChatEvent::Transcript { id: 9, text: Ok("już jadę".into()) }));
        assert_eq!(ChatEvent::parse("E\t9\tbrak mowy"), Some(ChatEvent::Transcript { id: 9, text: Err("brak mowy".into()) }));
    }

    #[test]
    fn read_on_phone_clears_unread() {
        let mut log = Log::default();
        log.apply(&ChatEvent::parse("M\t1\t0\t100\tHej").unwrap(), false);
        assert_eq!(log.unread, 1);
        assert!(log.apply(&ChatEvent::parse("U").unwrap(), false));
        assert_eq!(log.unread, 0);
        assert!(!log.apply(&ChatEvent::Read, false));
    }

    #[test]
    fn log_roundtrips_dedupes_counts_unread_and_caps() {
        let mut p = MemoryPlatform::default();
        let mut log = Log::load(&mut p);
        assert!(log.apply(&msg(1, false, 100, "Hej"), false));
        assert!(!log.apply(&msg(1, false, 100, "Hej"), false), "duplicate id");
        assert_eq!(log.unread, 1);
        let id = log.add_reply("Kocham Cię ❤️", 110, Status::Pending);
        assert!(id & DEVICE_ID_BIT != 0);
        // Phone echoes our reply from WhatsApp's history: merged, not doubled.
        assert!(log.apply(&msg(2, true, 111, "Kocham Cię ❤️"), true));
        assert_eq!(log.messages.len(), 2);
        assert_eq!(log.messages[1].status, Status::Sent);
        log.save(&mut p);
        assert!(has_unread());
        let back = Log::load(&mut p);
        assert_eq!(back, log);
        for i in 0..60 {
            log.apply(&msg(10 + i, false, 200 + i, "x"), true);
        }
        assert_eq!(log.messages.len(), MAX_MESSAGES);
        assert_eq!(log.last_phone_id(), 69);
    }

    #[test]
    fn reads_the_saved_format() {
        let b = [1, 2, 0, 5, 0, 0, 0, 0x10, 0x0E, 0, 0, 1, 0, 7, 0, 0, 0, 0b101, 100, 0, 0, 0, 2, 0, b'h', b'i'];
        let msg = Message { id: 7, mine: true, time: 100, status: Status::Sent, text: "hi".into() };
        let log = Log { messages: alloc::vec![msg], unread: 2, next_reply: 5 };
        assert_eq!(Log::decode(&b), Some((log, 3600)));
    }

    #[test]
    fn long_replies_are_capped_and_a_full_log_loads() {
        let mut p = MemoryPlatform::default();
        let mut log = Log::default();
        let long = "słowo ".repeat(200);
        for i in 0..MAX_MESSAGES as u32 {
            log.apply(&msg(i + 1, false, i, &long), true);
            log.add_reply(&long, i, Status::Sent);
        }
        assert!(log.messages.iter().all(|m| m.text.len() <= MAX_TEXT + '…'.len_utf8()));
        // The phone's echo of a long reply merges with the capped copy.
        let n = log.messages.len();
        let id = log.add_reply(&long, 9_999, Status::Pending);
        assert!(log.apply(&msg(9_999, true, 9_999, &long), true));
        assert_eq!((log.messages.len(), log.messages.last().unwrap().status), (n, Status::Sent));
        log.messages.retain(|m| m.id != id);
        log.save(&mut p);
        assert_eq!(Log::load(&mut p), log);
    }

    #[test]
    fn emoji_become_text() {
        assert_eq!(display_text("Kocham Cię ❤️ 😘👍"), "Kocham Cię <3 :*(y)");
        assert_eq!(display_text("🦄"), "*");
    }
}
