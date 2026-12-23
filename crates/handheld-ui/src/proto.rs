//! Line protocol shared with the phone companion app: one UTF-8 line per
//! frame, fields separated by tabs. [`FromPhone::parse`] is the one table of
//! incoming line types; [`ToPhone`] formats (and sanitises) outgoing ones.
//! The chat lines are described in [`crate::chat`], the others in the
//! modules that use them.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use crate::app::AppId;
use crate::chat::ChatEvent;
use crate::config::DeviceConfig;

/// Newline inside a protocol field.
pub const NL: char = '\u{1F}';

/// `s` with tabs and newlines replaced by spaces (they would break the line).
pub fn clean(s: &str) -> Cow<'_, str> {
    if s.contains(['\t', '\n']) {
        Cow::Owned(s.replace(['\t', '\n'], " "))
    } else {
        Cow::Borrowed(s)
    }
}

/// A line from the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromPhone {
    /// `M` `S` `T` `X` `E` `A` `U`: chat, voice transcripts, Gemini, clock.
    Chat(ChatEvent),
    /// `NT` / `NE`: a note's text from the phone, or why it failed.
    Note(NoteLine),
    /// `NK` / `NQ`: the phone has note recording `id` (or is missing parts).
    /// Handled by the firmware's recording store.
    NoteAck { id: u32, ok: bool },
    /// `MS` `MN` `ML` `MR`: Media Remote.
    Media(MediaLine),
    /// `RT` `RX` `RQ`: the conversation tutor (Rozmowa).
    Tutor(TutorLine),
    /// `PQ` `PA` `PE`: spoken practice (Powiedz to).
    Practice(PracticeLine),
    /// `TT` `TE`: the translator (Tłumacz).
    Translation(TranslationLine),
    /// `GY\t<id>\t<text>`: Gemini's explanation of a wrong grammar answer
    /// (request `id`).
    Explanation { id: u32, text: String },
    /// `FM` `FL` `FT` `FE`: Flight Radar map tiles, live aircraft, routes and errors.
    Flight(FlightLine),
    /// `CF\t<mode 0|1>\t<slot0,...,slot8>`: device mode & 3x3 launcher layout from phone.
    Config(DeviceConfig),
    /// `DW\t<goal>\t<w0,...,w12>[\t<lang_mask>]` (also accepts legacy 9-weight CSV):
    /// `Dzisiaj` daily goal + relative topic weights (`0..5`) + language master mask.
    DailyWeights { goal: u16, weights: [u8; crate::today::NUM_SOURCES], lang_mask: u8 },
    /// `QC` / `QA\t<label>\t<size>\t<hex_bits>`: offline QR code wallet sync.
    Qr(QrLine),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrLine {
    /// `QC`: remove all saved QR codes before a fresh sync batch.
    Clear,
    /// `QA\t<label>\t<size>\t<hex_bits>`: add or update one QR code bit-matrix.
    Add { label: String, size: u8, bits: Vec<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlightLine {
    /// `FM\t<zoom>\t<radius_km>\t<rle_base64>`: 1-bit `200x144` basemap tile.
    Map { zoom: u8, radius_km: u16, rle_b64: String },
    /// `FL\t<zoom>\t<radius_km>\t<place>\t<aircraft...>`: live aircraft snapshot.
    List { zoom: u8, radius_km: u16, place: String, aircraft: Vec<Aircraft> },
    /// `FT\t<callsign>\t<route>`: async route lookup result (e.g. `WAW-LHR`).
    Route { callsign: String, route: String },
    /// `FE\t<message>`: error message.
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aircraft {
    pub callsign: String,
    pub reg: String,
    pub ac_type: String,
    pub desc: String,
    pub route: String,
    /// Map pixel coordinates in `0..200`, `0..144`.
    pub x: u16,
    pub y: u16,
    /// True heading / track in degrees `0..360`.
    pub track: u16,
    /// Barometric altitude in feet (`-1` if on ground or unknown).
    pub alt_ft: i32,
    /// Ground speed in knots.
    pub gs_kt: u16,
    /// Vertical rate in feet per minute.
    pub vrate_fpm: i16,
    /// Distance from center in tenths of km (e.g. `124` = `12.4 km`).
    pub dist_km10: u16,
    /// Bearing from user to aircraft in degrees `0..360`.
    pub bearing: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteLine {
    /// `NT\t<id>\t<title>\t<tags>\t<body>` (body newlines as [`NL`], decoded here).
    Text { id: u32, title: String, tags: String, body: String },
    /// `NE\t<id>\t<message>`: transcription failed for good.
    Failed { id: u32, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaLine {
    /// `MS\t<message>`.
    Status(String),
    /// `MN\t<app>\t<title>\t<artist>\t<playing 0|1>` (empty title: nothing).
    NowPlaying(NowPlaying),
    /// `ML\t<player>\t<folder>\t<item>…`, items as `<F|P><title><NL><id>`.
    Library { player: String, folder: String, items: Vec<LibraryItem> },
    /// `MR\t<1|0>`: an NTS sample is being recorded (or not).
    Sampling(bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NowPlaying {
    pub app: String,
    pub title: String,
    pub artist: String,
    pub playing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryItem {
    pub title: String,
    pub id: String,
    /// A playable item (else a folder).
    pub playable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PracticeLine {
    /// `PQ\t<id>\t<situation>\t<pl>[\t<phrase>]`: the situation for request
    /// `id`; with `phrase` ("target – Polish") it is built around a phrase
    /// saved in Tłumacz instead of the requested word.
    Situation { id: u32, text: String, pl: String, phrase: String },
    /// `PA\t<id>\t<g|c|w>\t<heard>\t<better>\t<note>`: the spoken answer to
    /// situation `id` judged good / close / wrong.
    Answer { id: u32, verdict: Verdict, heard: String, better: String, note: String },
    /// `PE\t<id>\t<message>`: request `id` failed.
    Error { id: u32, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranslationLine {
    /// `TT\t<id>\t<heard>\t<translation>\t<note>\t<translation's lang tag>`:
    /// recording `id` translated.
    Result { id: u32, heard: String, translation: String, note: String, lang: String },
    /// `TE\t<id>\t<message>`.
    Error { id: u32, message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Good,
    Close,
    Wrong,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TutorLine {
    /// `RT\t<say>\t<pl>\t<heard>\t<correction>[\t<turn>]` (`turn`: Live turn id, else 0).
    Turn { say: String, pl: String, heard: String, correction: String, turn: u32 },
    /// `RC\t<turn>\t<pl>\t<correction>`: what a Live turn's `RT` left empty.
    Extras { turn: u32, pl: String, correction: String },
    /// `RN\t<message>`: a short notice (e.g. Live unavailable).
    Notice(String),
    /// `RX\t<summary>[\t<title>\t<conversation>]` (newlines as [`NL`]); an
    /// empty title: too short to keep (see [`crate::convs`]).
    Summary { text: String, title: String, conv: u32 },
    /// `RQ\t<message>`.
    Error(String),
}

/// The fields of a line after its kind.
struct Fields<'a>(core::str::Split<'a, char>);

impl Fields<'_> {
    /// The next field, which must be there.
    fn req(&mut self) -> Option<String> {
        self.0.next().map(|s| String::from(s.trim()))
    }

    /// The next field, empty if missing (fields added in later versions).
    fn opt(&mut self) -> String {
        self.req().unwrap_or_default()
    }

    /// The next field as an id.
    fn id(&mut self) -> Option<u32> {
        self.0.next()?.parse().ok()
    }
}

impl FromPhone {
    /// `None` for unknown lines and for lines missing a required field.
    pub fn parse(line: &str) -> Option<Self> {
        let mut f = Fields(line.split('\t'));
        let kind = f.0.next()?;
        Some(match kind {
            "M" | "S" | "T" | "X" | "E" | "A" | "U" => FromPhone::Chat(ChatEvent::parse(line)?),
            "NT" => FromPhone::Note(NoteLine::Text { id: f.id()?, title: f.req()?, tags: f.req()?, body: f.req()?.replace(NL, "\n") }),
            "NE" => FromPhone::Note(NoteLine::Failed { id: f.id()?, message: f.req()? }),
            "NK" | "NQ" => FromPhone::NoteAck { id: f.id()?, ok: kind == "NK" },
            "MS" => FromPhone::Media(MediaLine::Status(f.req()?)),
            "MN" => FromPhone::Media(MediaLine::NowPlaying(NowPlaying { app: f.req()?, title: f.req()?, artist: f.req()?, playing: f.req()? == "1" })),
            "MR" => FromPhone::Media(MediaLine::Sampling(f.req()? == "1")),
            "ML" => {
                let (player, folder) = (f.req()?, f.req()?);
                let items = f
                    .0
                    .filter_map(|e| {
                        let (kind, rest) = e.split_at_checked(1)?;
                        let (title, id) = rest.split_once(NL)?;
                        Some(LibraryItem { title: title.into(), id: id.into(), playable: kind == "P" })
                    })
                    .collect();
                FromPhone::Media(MediaLine::Library { player, folder, items })
            }
            "RT" => FromPhone::Tutor(TutorLine::Turn { say: f.req()?, pl: f.req()?, heard: f.req()?, correction: f.req()?, turn: f.id().unwrap_or(0) }),
            "RC" => FromPhone::Tutor(TutorLine::Extras { turn: f.id()?, pl: f.req()?, correction: f.req()? }),
            "RN" => FromPhone::Tutor(TutorLine::Notice(f.req()?)),
            "RX" => FromPhone::Tutor(TutorLine::Summary { text: f.req()?, title: f.opt(), conv: f.id().unwrap_or(0) }),
            "RQ" => FromPhone::Tutor(TutorLine::Error(f.req()?)),
            "PQ" => FromPhone::Practice(PracticeLine::Situation { id: f.id()?, text: f.req()?, pl: f.req()?, phrase: f.opt() }),
            "PA" => {
                let id = f.id()?;
                let verdict = match f.req()?.as_str() {
                    "g" => Verdict::Good,
                    "c" => Verdict::Close,
                    "w" => Verdict::Wrong,
                    _ => return None,
                };
                FromPhone::Practice(PracticeLine::Answer { id, verdict, heard: f.req()?, better: f.req()?, note: f.req()? })
            }
            "PE" => FromPhone::Practice(PracticeLine::Error { id: f.id()?, message: f.req()? }),
            "TT" => FromPhone::Translation(TranslationLine::Result { id: f.id()?, heard: f.req()?, translation: f.req()?, note: f.req()?, lang: f.req()? }),
            "TE" => FromPhone::Translation(TranslationLine::Error { id: f.id()?, message: f.req()? }),
            "GY" => {
                let (id, text) = line.strip_prefix("GY\t")?.split_once('\t')?;
                FromPhone::Explanation { id: id.parse().ok()?, text: text.into() }
            }
            "FM" => {
                let zoom = f.0.next()?.parse().ok()?;
                let radius_km = f.0.next()?.parse().ok()?;
                let rle_b64 = f.req()?;
                FromPhone::Flight(FlightLine::Map { zoom, radius_km, rle_b64 })
            }
            "FL" => {
                let zoom = f.0.next()?.parse().ok()?;
                let radius_km = f.0.next()?.parse().ok()?;
                let place = f.opt();
                let aircraft = f
                    .0
                    .filter_map(|rec| {
                        let mut p = rec.split(NL);
                        let callsign = String::from(p.next()?.trim());
                        let reg = String::from(p.next()?.trim());
                        let ac_type = String::from(p.next()?.trim());
                        let desc = String::from(p.next()?.trim());
                        let route = String::from(p.next()?.trim());
                        let x: u16 = p.next()?.parse().ok()?;
                        let y: u16 = p.next()?.parse().ok()?;
                        let track: u16 = p.next()?.parse::<u16>().ok()? % 360;
                        let alt_ft: i32 = p.next()?.parse().ok()?;
                        let gs_kt: u16 = p.next()?.parse().ok()?;
                        let vrate_fpm: i16 = p.next()?.parse().ok()?;
                        let dist_km10: u16 = p.next()?.parse().ok()?;
                        let bearing: u16 = p.next()?.parse::<u16>().ok()? % 360;
                        Some(Aircraft {
                            callsign, reg, ac_type, desc, route, x, y, track, alt_ft, gs_kt, vrate_fpm, dist_km10, bearing,
                        })
                    })
                    .collect();
                FromPhone::Flight(FlightLine::List { zoom, radius_km, place, aircraft })
            }
            "FT" => FromPhone::Flight(FlightLine::Route { callsign: f.req()?, route: f.req()? }),
            "FE" => FromPhone::Flight(FlightLine::Error(f.req()?)),
            "CF" => {
                let mode_v: u8 = f.0.next()?.parse().ok()?;
                let csv = f.req()?;
                FromPhone::Config(DeviceConfig::from_wire(mode_v, &csv)?)
            }
            "DW" => {
                let goal: u16 = f.0.next()?.parse().ok()?;
                let csv = f.req()?;
                let parsed: Vec<u8> = csv
                    .split(',')
                    .map(|tok| tok.trim().parse::<u8>().ok().map(|v| v.min(5)))
                    .collect::<Option<Vec<u8>>>()?;
                let (lang_mask, weights) = match parsed.len() {
                    crate::today::NUM_SOURCES => {
                        let mut w = [0u8; crate::today::NUM_SOURCES];
                        w.copy_from_slice(&parsed);
                        let mask = match f.0.next() {
                            Some(m) => m.trim().parse::<u8>().ok()? & 0b111,
                            None => {
                                let mut m = 0u8;
                                if w[0] > 0 || w[1] > 0 || w[2] > 0 { m |= 1; }
                                if w[3] > 0 || w[4] > 0 || w[5] > 0 { m |= 2; }
                                if w[6] > 0 || w[7] > 0 || w[8] > 0 { m |= 4; }
                                m
                            }
                        };
                        (mask, w)
                    }
                    9 => {
                        let mut v4 = [0u8; 9];
                        v4.copy_from_slice(&parsed);
                        if v4.iter().all(|&v| v == 0) {
                            return None;
                        }
                        crate::today::from_v4_weights(v4)
                    }
                    _ => return None,
                };
                // Verify at least one effective source is active.
                let active_lang = |lg: usize| (lang_mask & (1 << lg)) != 0 && weights[lg * 3..lg * 3 + 3].iter().any(|&v| v > 0);
                let any_active = active_lang(0) || active_lang(1) || active_lang(2) || weights[9..].iter().any(|&v| v > 0);
                if !any_active {
                    return None;
                }
                FromPhone::DailyWeights { goal: goal.clamp(5, 200), weights, lang_mask }
            }
            "QC" => FromPhone::Qr(QrLine::Clear),
            "QA" => {
                let label = f.req()?;
                let size: u8 = f.0.next()?.trim().parse().ok()?;
                if !(crate::qr::MIN_SIZE..=crate::qr::MAX_SIZE).contains(&size) {
                    return None;
                }
                let bits = crate::qr::decode_hex(&f.req()?)?;
                if bits.len() != crate::qr::QrCode::expected_bytes(size) {
                    return None;
                }
                FromPhone::Qr(QrLine::Add { label, size, bits })
            }
            _ => return None,
        })
    }

    /// The app that handles this line (`current`: the open one), or `None`
    /// for lines the firmware handles itself.
    pub fn owner(&self, current: AppId) -> Option<AppId> {
        Some(match self {
            FromPhone::Chat(ChatEvent::Answer { .. }) => AppId::GeminiAssistant,
            FromPhone::Chat(ChatEvent::Transcript { .. }) => current,
            FromPhone::Chat(_) => AppId::WhatsApp,
            FromPhone::Note(_) => AppId::Notes,
            FromPhone::NoteAck { .. } => return None,
            FromPhone::Media(_) => AppId::MediaRemote,
            FromPhone::Practice(_) => if current == AppId::Today { AppId::Today } else { AppId::Languages },
            FromPhone::Tutor(_) | FromPhone::Translation(_) => AppId::Languages,
            FromPhone::Explanation { .. } => match current {
                AppId::Poker => AppId::Poker,
                AppId::Today => AppId::Today,
                _ => AppId::Languages,
            },
            FromPhone::Flight(_) => AppId::FlightRadar,
            FromPhone::Config(_) => return None,
            FromPhone::DailyWeights { .. } => AppId::Today,
            FromPhone::Qr(_) => AppId::Qr,
        })
    }
}

/// What a voice recording streamed to the phone is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoicePurpose {
    /// A chat reply, transcribed and sent back for confirmation.
    Dictation,
    /// A turn in a Rozmowa session.
    Tutor,
    /// A question for Gemini (`new_chat`: drop the context; `speak`: read
    /// the answer aloud).
    Gemini { new_chat: bool, speak: bool },
    /// The spoken answer to Powiedz to situation `id`.
    Practice { id: u32 },
    /// Something to translate between Polish and the course language `lang`.
    Translate { lang: &'static str },
    /// A sentence card said aloud: should be `expected` (in `lang`), the
    /// translation of the Polish `pl`. Answered with `PA` / `PE`.
    Check { lang: &'static str, expected: &'static str, pl: &'static str },
}

/// A line to the phone. Free-text fields are sanitised when formatted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToPhone<'a> {
    /// `H`: hello on connect, asking for messages newer than `last_id`.
    Hello { last_id: u32 },
    /// `R`: send a chat reply.
    Reply { id: u32, text: &'a str },
    VoiceBegin { id: u32, purpose: VoicePurpose },
    VoiceEnd { id: u32, blocks: u32 },
    VoiceCancel { id: u32 },
    NoteBegin { id: u32, append_to: u32 },
    NoteEnd { id: u32, blocks: u32 },
    NoteCancel { id: u32 },
    /// `NU`: a note edited here.
    NoteUpdate { id: u32, title: &'a str, tags: &'a str, body: &'a str },
    NoteDelete { id: u32 },
    /// `GX`: explain a wrong grammar answer (request `id`, echoed in `GY`).
    Explain { id: u32, lang: &'a str, topic: &'a str, sentence: &'a str, correct: &'a str, given: &'a str, reason: &'a str },
    /// `PX`: explain a wrong poker decision (request `id`, echoed in `GY`);
    /// optional `why` passes ground-truth hand category / solver freqs so Gemini never hallucinates draws.
    PokerExplain { id: u32, spot: &'a str, hand: &'a str, correct: &'a str, given: &'a str, why: &'a str },
    /// `RS`: start a Rozmowa session (`known` / `learning`: comma-separated;
    /// `live`: on Gemini Live; `conv`: the saved conversation to start or
    /// pick up, see [`crate::convs`]; trailing fields older phones ignore).
    TutorStart { lang: &'a str, mode: &'a str, known: &'a str, learning: &'a str, grammar: &'a str, live: bool, conv: u32 },
    /// `RD`: a saved conversation was deleted.
    TutorDelete { conv: u32 },
    /// `TS`: save a translated pair (Tłumacz): to the phone's phrase note
    /// and Powiedz to's phrases.
    TranslationSave { lang: &'a str, pl: &'a str, target: &'a str },
    /// `PS`: a Powiedz to situation (request `id`) that needs `word`
    /// (`pl`: its meaning; `known`: comma-separated words to build it from).
    PracticeSituation { id: u32, lang: &'a str, word: &'a str, pl: &'a str, known: &'a str },
    TutorEnd,
    MediaResume { player: &'a str },
    MediaBrowse { player: &'a str, folder: &'a str },
    MediaPlay { player: &'a str, id: &'a str },
    /// `MK`: sample the NTS stream (start from 30 s back / from now, or stop and save).
    MediaSample(Sample),
    /// `Y`: speak `text` through the handheld's speaker.
    Speak { lang: &'a str, text: &'a str },
    /// `P\tstop`: stop speaking.
    StopPlayback,
    /// `FW\t<zoom>\t<1|0>`: start/refresh (`1`) or stop (`0`) Flight Radar updates.
    FlightWatch { zoom: u8, on: bool },
    /// `FR\t<callsign>`: ask the phone for a flight's origin-destination route.
    FlightRoute { callsign: &'a str },
    /// `OQ`: ask the phone to check GitHub Releases and start OTA if newer.
    OtaCheck,
    /// `D`: the handheld's health for the phone's log: free heap now, the
    /// lowest it has been since boot, the largest free block (bytes), live
    /// voice blocks dropped because the link was busy, pauses in streamed
    /// speech since boot, and the connection interval (µs).
    Health { free: u32, min_free: u32, largest: u32, dropped: u32, underruns: u32, interval_us: u32 },
}

/// An NTS sampling command ([`ToPhone::MediaSample`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sample {
    /// Start a recording that begins 30 s in the past.
    Back,
    /// Start a recording from now.
    Now,
    /// Stop and save.
    Stop,
}

impl fmt::Display for ToPhone<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let c = clean;
        match *self {
            ToPhone::Hello { last_id } => write!(f, "H\t{last_id}"),
            ToPhone::Reply { id, text } => write!(f, "R\t{id}\t{}", c(text)),
            ToPhone::VoiceBegin { id, purpose } => {
                write!(f, "V\tbegin\t{id}")?;
                match purpose {
                    VoicePurpose::Dictation => Ok(()),
                    VoicePurpose::Tutor => write!(f, "\ttutor"),
                    VoicePurpose::Gemini { new_chat, speak } => write!(f, "\tgemini\t{}\t{}", new_chat as u8, speak as u8),
                    VoicePurpose::Practice { id } => write!(f, "\tsay\t{id}"),
                    VoicePurpose::Translate { lang } => write!(f, "\ttranslate\t{lang}"),
                    VoicePurpose::Check { lang, expected, pl } => write!(f, "\tcheck\t{lang}\t{}\t{}", c(expected), c(pl)),
                }
            }
            ToPhone::VoiceEnd { id, blocks } => write!(f, "V\tend\t{id}\t{blocks}"),
            ToPhone::VoiceCancel { id } => write!(f, "V\tcancel\t{id}"),
            ToPhone::NoteBegin { id, append_to } => write!(f, "N\tbegin\t{id}\t{append_to}"),
            ToPhone::NoteEnd { id, blocks } => write!(f, "N\tend\t{id}\t{blocks}"),
            ToPhone::NoteCancel { id } => write!(f, "N\tcancel\t{id}"),
            ToPhone::NoteUpdate { id, title, tags, body } => {
                write!(f, "NU\t{id}\t{}\t{}\t{}", c(title), c(tags), body.replace('\n', "\u{1F}").replace('\t', " "))
            }
            ToPhone::NoteDelete { id } => write!(f, "ND\t{id}"),
            ToPhone::Explain { id, lang, topic, sentence, correct, given, reason } => {
                write!(f, "GX\t{id}\t{}\t{}\t{}\t{}\t{}\t{}", c(lang), c(topic), c(sentence), c(correct), c(given), c(reason))
            }
            ToPhone::PokerExplain { id, spot, hand, correct, given, why } => {
                write!(f, "PX\t{id}\t{}\t{}\t{}\t{}\t{}", c(spot), c(hand), c(correct), c(given), c(why))
            }
            ToPhone::TutorStart { lang, mode, known, learning, grammar, live, conv } => {
                write!(f, "RS\t{}\t{}\t{}\t{}\t{}\t{}\t{conv}", c(lang), c(mode), c(known), c(learning), c(grammar), live as u8)
            }
            ToPhone::TutorDelete { conv } => write!(f, "RD\t{conv}"),
            ToPhone::TranslationSave { lang, pl, target } => write!(f, "TS\t{}\t{}\t{}", c(lang), c(pl), c(target)),
            ToPhone::PracticeSituation { id, lang, word, pl, known } => write!(f, "PS\t{id}\t{}\t{}\t{}\t{}", c(lang), c(word), c(pl), c(known)),
            ToPhone::TutorEnd => write!(f, "RE"),
            ToPhone::MediaResume { player } => write!(f, "MP\t{}", c(player)),
            ToPhone::MediaBrowse { player, folder } => write!(f, "MB\t{}\t{}", c(player), c(folder)),
            ToPhone::MediaPlay { player, id } => write!(f, "MI\t{}\t{}", c(player), c(id)),
            ToPhone::MediaSample(s) => write!(f, "MK\t{}", match s {
                Sample::Back => "back",
                Sample::Now => "now",
                Sample::Stop => "stop",
            }),
            ToPhone::Speak { lang, text } => write!(f, "Y\t{}\t{}", c(lang), c(text)),
            ToPhone::StopPlayback => write!(f, "P\tstop"),
            ToPhone::FlightWatch { zoom, on } => write!(f, "FW\t{zoom}\t{}", on as u8),
            ToPhone::FlightRoute { callsign } => write!(f, "FR\t{}", c(callsign)),
            ToPhone::OtaCheck => write!(f, "OQ"),
            ToPhone::Health { free, min_free, largest, dropped, underruns, interval_us } => {
                write!(f, "D\t{free}\t{min_free}\t{largest}\t{dropped}\t{underruns}\t{interval_us}")
            }
        }
    }
}

/// Joins BLE write fragments into lines. Each fragment starts with a flags
/// byte; bit 0 set means "more fragments follow".
#[derive(Default)]
pub struct Reassembler {
    buf: Vec<u8>,
    /// The current line grew past [`Reassembler::MAX`]: drop it up to its end.
    overflow: bool,
}

impl Reassembler {
    /// Longest line accepted, in bytes.
    pub const MAX: usize = 8192;

    pub const fn new() -> Self {
        Self { buf: Vec::new(), overflow: false }
    }

    /// Feeds one fragment; returns the line it completes, if any.
    pub fn push(&mut self, data: &[u8]) -> Option<String> {
        let (&flags, payload) = data.split_first()?;
        if self.overflow || self.buf.len() + payload.len() > Self::MAX {
            self.buf.clear();
            self.overflow = flags & 1 != 0;
            return None;
        }
        self.buf.extend_from_slice(payload);
        if flags & 1 != 0 {
            return None;
        }
        let line = String::from_utf8_lossy(&self.buf).into_owned();
        self.buf.clear();
        Some(line)
    }

    /// Drops a half-received line (the connection went away).
    pub fn reset(&mut self) {
        self.buf.clear();
        self.overflow = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn reassembler_joins_fragments_and_drops_oversized_lines_whole() {
        let mut r = Reassembler::default();
        assert_eq!(r.push(b"\x01ab"), None);
        assert_eq!(r.push(b"\x00cd").as_deref(), Some("abcd"));
        assert_eq!(r.push(b""), None);
        // Oversized: nothing of it comes out, not even its tail.
        let big = [1u8; 5000];
        assert_eq!(r.push(&big), None);
        assert_eq!(r.push(&big), None);
        assert_eq!(r.push(b"\x01tail"), None);
        assert_eq!(r.push(b"\x00end"), None);
        assert_eq!(r.push(b"\x00next").as_deref(), Some("next"));
        // A reset forgets a half line.
        assert_eq!(r.push(b"\x01half"), None);
        r.reset();
        assert_eq!(r.push(b"\x00new").as_deref(), Some("new"));
    }

    #[test]
    fn parses_every_line_type_and_routes_it() {
        let p = |l: &str| FromPhone::parse(l);
        assert_eq!(p(""), None);
        assert_eq!(p("Q\t1"), None);
        assert_eq!(p("NK\t5"), Some(FromPhone::NoteAck { id: 5, ok: true }));
        assert_eq!(p("NQ\t5"), Some(FromPhone::NoteAck { id: 5, ok: false }));
        assert_eq!(
            p("NT\t7\tT\ta,b\tx\u{1F}y"),
            Some(FromPhone::Note(NoteLine::Text { id: 7, title: "T".into(), tags: "a,b".into(), body: "x\ny".into() }))
        );
        assert_eq!(p("NE\t7\tCisza"), Some(FromPhone::Note(NoteLine::Failed { id: 7, message: "Cisza".into() })));
        let ml = p("ML\tlibro\t\tFMoje\u{1F}root\tPDiuna\u{1F}b7").unwrap();
        let FromPhone::Media(MediaLine::Library { player, folder, items }) = &ml else { panic!("{ml:?}") };
        assert_eq!((player.as_str(), folder.as_str(), items.len(), items[1].playable), ("libro", "", 2, true));
        assert_eq!(p("MR\t1"), Some(FromPhone::Media(MediaLine::Sampling(true))));
        assert_eq!(
            p("TT\t3\tdzień dobry\tдобрый день\t\tru-RU"),
            Some(FromPhone::Translation(TranslationLine::Result { id: 3, heard: "dzień dobry".into(), translation: "добрый день".into(), note: "".into(), lang: "ru-RU".into() }))
        );
        assert_eq!(p("RX\t a\u{1F}b "), Some(FromPhone::Tutor(TutorLine::Summary { text: "a\u{1F}b".into(), title: "".into(), conv: 0 })));
        assert_eq!(p("RX\tx\tWeekend\t77"), Some(FromPhone::Tutor(TutorLine::Summary { text: "x".into(), title: "Weekend".into(), conv: 77 })));
        assert_eq!(p("GY\t4\tx\ty"), Some(FromPhone::Explanation { id: 4, text: "x\ty".into() }));
        let turn = |turn| FromPhone::Tutor(TutorLine::Turn { say: "a".into(), pl: "b".into(), heard: "c".into(), correction: "d".into(), turn });
        assert_eq!(p("RT\ta\tb\tc\td"), Some(turn(0)), "v1 turn");
        assert_eq!(p("RT\ta\tb\tc\td\t7"), Some(turn(7)), "Live turn");
        assert_eq!(p("RC\t7\tpl\tfix"), Some(FromPhone::Tutor(TutorLine::Extras { turn: 7, pl: "pl".into(), correction: "fix".into() })));
        assert_eq!(p("RC\tx\tpl\tfix"), None);
        assert_eq!(p("RN\tLive niedostępny"), Some(FromPhone::Tutor(TutorLine::Notice("Live niedostępny".into()))));
        let owner = |l: &str| p(l).unwrap().owner(AppId::Notes);
        assert_eq!(owner("A\t1\tq\ta"), Some(AppId::GeminiAssistant));
        assert_eq!(owner("X\t1\tok"), Some(AppId::Notes), "transcripts go to the open app");
        assert_eq!(owner("M\t1\t0\t5\thej"), Some(AppId::WhatsApp));
        assert_eq!(owner("MS\tok"), Some(AppId::MediaRemote));
        assert_eq!(owner("RT\ta\tb\tc\td"), Some(AppId::Languages));
        assert_eq!(owner("NK\t1"), None);
        assert_eq!(p("GY\t1\tx").unwrap().owner(AppId::Today), Some(AppId::Today));
        assert_eq!(p("PA\t1\tg\ta\tb\tc").unwrap().owner(AppId::Today), Some(AppId::Today));
        assert_eq!(p("PA\t1\tg\ta\tb\tc").unwrap().owner(AppId::Languages), Some(AppId::Languages));
        assert_eq!(p("FM\t10\t12\tAAAA").unwrap().owner(AppId::Launcher), Some(AppId::FlightRadar));
        assert_eq!(p("FT\tLOT281\tWAW-LHR"), Some(FromPhone::Flight(FlightLine::Route { callsign: "LOT281".into(), route: "WAW-LHR".into() })));
        assert_eq!(p("FE\tBrak GPS"), Some(FromPhone::Flight(FlightLine::Error("Brak GPS".into()))));
        let fl = p("FL\t10\t12\tWarszawa\tLOT281\u{1F}SP-LWA\u{1F}B738\u{1F}BOEING 737\u{1F}WAW-LHR\u{1F}110\u{1F}60\u{1F}280\u{1F}31000\u{1F}440\u{1F}500\u{1F}85\u{1F}310").unwrap();
        let FromPhone::Flight(FlightLine::List { zoom, radius_km, place, aircraft }) = fl else { panic!("{fl:?}") };
        assert_eq!((zoom, radius_km, place.as_str(), aircraft.len(), aircraft[0].callsign.as_str(), aircraft[0].alt_ft), (10, 12, "Warszawa", 1, "LOT281", 31000));
        let cf = p("CF\t1\tradar,-,poker,-,-,-,-,-,today").unwrap();
        assert_eq!(cf.owner(AppId::Launcher), None);
        let FromPhone::Config(cfg) = cf else { panic!("{cf:?}") };
        assert_eq!(cfg.mode, crate::config::DeviceMode::TodayOnly);
        assert_eq!(cfg.slots[0], Some(AppId::FlightRadar));
        assert_eq!(cfg.slots[1], None);
        assert_eq!(cfg.slots[8], Some(AppId::Today));
        let dw_legacy = p("DW\t40\t5,2,3,1,0,0,4,0,2").unwrap();
        assert_eq!(dw_legacy.owner(AppId::Launcher), Some(AppId::Today));
        assert_eq!(dw_legacy, FromPhone::DailyWeights {
            goal: 40,
            weights: [5, 2, 3, 2, 2, 2, 2, 2, 2, 1, 0, 0, 4],
            lang_mask: 0b101,
        });
        let dw_v5 = p("DW\t35\t2,3,1,2,4,1,2,2,2,1,1,2,0\t3").unwrap();
        assert_eq!(dw_v5, FromPhone::DailyWeights {
            goal: 35,
            weights: [2, 3, 1, 2, 4, 1, 2, 2, 2, 1, 1, 2, 0],
            lang_mask: 0b011,
        });
    }

    #[test]
    fn short_and_malformed_lines_are_rejected() {
        for l in [
            "NT\t5", "NT\t5\tT", "PA\t1", "PA\t1\tz\ta\tb\tc", "TT\t1", "PQ\tx\ta\tb",
            "NK\t-1", "ML\tp", "MN\tapp", "RC\t1",
            "CF\t2\tradar,-,-,-,-,-,-,-,-", "CF\t0\t-,-,-,-,-,-,-,-,-", "CF\t0\tradar,poker",
            "DW\t25\t0,0,0,0,0,0,0,0,0", "DW\t25\t1,2,3", "DW\tx\t1,1,1,1,1,1,1,1,1",
        ] {
            assert_eq!(FromPhone::parse(l), None, "{l:?}");
        }
        assert!(FromPhone::parse("RX\tx").is_some(), "old summary format");
        assert!(FromPhone::parse("PQ\t1\ta\tb").is_some(), "no phrase");
        assert_eq!(FromPhone::parse("GY\t1\t"), Some(FromPhone::Explanation { id: 1, text: "".into() }));
        assert_eq!(FromPhone::parse("GY\tx"), None, "old format, no id");
    }

    #[test]
    fn formats_lines_byte_for_byte() {
        let s = |m: ToPhone| m.to_string();
        assert_eq!(s(ToPhone::Reply { id: 5, text: "a\tb\nc" }), "R\t5\ta b c");
        assert_eq!(s(ToPhone::VoiceBegin { id: 3, purpose: VoicePurpose::Dictation }), "V\tbegin\t3");
        assert_eq!(s(ToPhone::VoiceBegin { id: 3, purpose: VoicePurpose::Tutor }), "V\tbegin\t3\ttutor");
        assert_eq!(s(ToPhone::VoiceBegin { id: 3, purpose: VoicePurpose::Gemini { new_chat: true, speak: false } }), "V\tbegin\t3\tgemini\t1\t0");
        assert_eq!(s(ToPhone::NoteUpdate { id: 8, title: "U", tags: "", body: "a\nb" }), "NU\t8\tU\t\ta\u{1F}b");
        assert_eq!(s(ToPhone::MediaBrowse { player: "libro", folder: "" }), "MB\tlibro\t");
        assert_eq!(s(ToPhone::MediaSample(Sample::Back)), "MK\tback");
        assert_eq!(s(ToPhone::TutorEnd), "RE");
        let start = |live| ToPhone::TutorStart { lang: "de-DE", mode: "free", known: "a,b", learning: "", grammar: "g", live, conv: 42 };
        assert_eq!(s(start(true)), "RS\tde-DE\tfree\ta,b\t\tg\t1\t42");
        assert_eq!(s(start(false)), "RS\tde-DE\tfree\ta,b\t\tg\t0\t42");
        assert_eq!(s(ToPhone::TutorDelete { conv: 42 }), "RD\t42");
        assert_eq!(s(ToPhone::StopPlayback), "P\tstop");
        assert_eq!(s(ToPhone::FlightWatch { zoom: 10, on: true }), "FW\t10\t1");
        assert_eq!(s(ToPhone::FlightWatch { zoom: 0, on: false }), "FW\t0\t0");
        assert_eq!(s(ToPhone::FlightRoute { callsign: "LOT281" }), "FR\tLOT281");
        assert_eq!(s(ToPhone::OtaCheck), "OQ");
        assert_eq!(s(ToPhone::Health { free: 9, min_free: 8, largest: 7, dropped: 1, underruns: 2, interval_us: 7500 }), "D\t9\t8\t7\t1\t2\t7500");
    }
}
