//! Notatki (voice notes / journal): data model, storage and phone protocol.
//!
//! A note's id is its creation time (unix seconds), which doubles as its
//! journal date. Audio is recorded and uploaded by the firmware; the phone
//! transcribes it and sends the note back:
//!
//! - phone → handheld: `NT\t<id>\t<title>\t<tags>\t<body>` (new or updated
//!   note), `NE\t<id>\t<message>` (transcription failed for good).
//! - handheld → phone: `NU\t<id>\t<title>\t<tags>\t<body>` (edited here, e.g.
//!   a ticked item), `ND\t<id>` (deleted). Sent at once, or queued until the
//!   next hello.
//!
//! `tags` is comma-separated; in `body` newlines travel as [`crate::proto::NL`].
//! Checklist lines start with `[ ] ` / `[x] `.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::app::Platform;
use crate::blob::{Reader, Writer};
use crate::proto::{FromPhone, NoteLine, ToPhone};
use crate::text::cut;

const INDEX_KEY: &str = "ntidx";
const OUTBOX_KEY: &str = "ntout";
/// 2 adds `updated`; version 1 blobs still load.
const VERSION: u8 = 2;
const MAX_NOTES: usize = 200;
const MAX_TITLE: usize = 60;
const MAX_TAGS: usize = 60;
const MAX_BODY: usize = 3000;
const MAX_OUTBOX: usize = 16 * 1024;
/// Largest saved index entry: id, pending, title, tags, updated.
const ENTRY_MAX: usize = 4 + 1 + (1 + MAX_TITLE) + (1 + MAX_TAGS) + 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub id: u32,
    /// Audio recorded, transcript not back from the phone yet.
    pub pending: bool,
    pub title: String,
    /// Comma-separated topic tags.
    pub tags: String,
    /// When it was created or last added to (Dopisz): the list shows the
    /// most recent first.
    pub updated: u32,
}

impl Summary {
    pub fn tags(&self) -> impl Iterator<Item = &str> {
        self.tags.split(',').filter(|t| !t.is_empty())
    }
}

/// "20.10.2026" (or "20.10" without the year) in the phone's time zone.
pub fn format_date(unix: u32, year: bool) -> String {
    crate::time::format_date(unix, year, crate::time::utc_offset_s())
}

fn body_key(id: u32) -> String {
    format!("nb{id}")
}

pub fn load_body(ctx: &mut dyn Platform, id: u32) -> String {
    let mut buf = alloc::vec![0u8; MAX_BODY];
    ctx.load(&body_key(id), &mut buf).and_then(|n| String::from_utf8(buf[..n].to_vec()).ok()).unwrap_or_default()
}

fn save_body(ctx: &mut dyn Platform, id: u32, body: &str) {
    ctx.save(&body_key(id), cut(body, MAX_BODY).as_bytes());
}

/// All notes (oldest first), without bodies; one NVS blob.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Index {
    pub notes: Vec<Summary>,
}

impl Index {
    pub fn load(ctx: &mut dyn Platform) -> Self {
        ctx.load_vec(INDEX_KEY, 3 + MAX_NOTES * ENTRY_MAX).and_then(|b| Self::decode(&b)).unwrap_or_default()
    }

    fn save(&self, ctx: &mut dyn Platform) {
        let mut w = Writer::new();
        w.u8(VERSION).u16(self.notes.len() as u16);
        for n in &self.notes {
            w.u32(n.id).u8(n.pending as u8).str8(&n.title).str8(&n.tags).u32(n.updated);
        }
        ctx.save(INDEX_KEY, &w.finish());
    }

    fn decode(b: &[u8]) -> Option<Self> {
        let mut r = Reader::new(b);
        let version = r.u8()?;
        if version != 1 && version != VERSION {
            return None;
        }
        let n = r.u16()?;
        let notes = (0..n)
            .map(|_| {
                let (id, pending, title, tags) = (r.u32()?, r.u8()? != 0, r.str8()?, r.str8()?);
                let updated = if version == 1 { id } else { r.u32()? };
                Some(Summary { id, pending, title, tags, updated })
            })
            .collect::<Option<_>>()?;
        Some(Self { notes })
    }

    pub fn get(&self, id: u32) -> Option<&Summary> {
        self.notes.iter().find(|n| n.id == id)
    }

    /// Inserts or replaces a note (sorted by id) and saves the index; the
    /// oldest notes go once there are more than [`MAX_NOTES`].
    fn put(&mut self, ctx: &mut dyn Platform, mut s: Summary) {
        s.title = cut(&s.title, MAX_TITLE);
        s.tags = cut(&s.tags, MAX_TAGS);
        match self.notes.binary_search_by_key(&s.id, |n| n.id) {
            Ok(i) => self.notes[i] = s,
            Err(i) => self.notes.insert(i, s),
        }
        while self.notes.len() > MAX_NOTES {
            ctx.remove(&body_key(self.notes.remove(0).id));
        }
        self.save(ctx);
    }

    /// Notes for the list: most recently created or added to first.
    pub fn recent(&self) -> Vec<&Summary> {
        let mut v: Vec<&Summary> = self.notes.iter().collect();
        v.sort_by(|a, b| b.updated.cmp(&a.updated).then(b.id.cmp(&a.id)));
        v
    }

    /// Tags with their note counts, most used first.
    pub fn all_tags(&self) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = Vec::new();
        for t in self.notes.iter().flat_map(|n| n.tags()) {
            match out.iter_mut().find(|(name, _)| name == t) {
                Some(e) => e.1 += 1,
                None => out.push((t.into(), 1)),
            }
        }
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// A fresh id for a recording started at `now` (unique, increasing).
    pub fn new_id(&self, now: i64) -> u32 {
        let now = now.clamp(1, u32::MAX as i64) as u32;
        self.notes.last().map_or(now, |last| now.max(last.id.saturating_add(1)))
    }

    /// Placeholder for a new recording ("Nagranie 0:23") or, with `append`,
    /// marks an existing note as waiting for its addition.
    pub fn add_pending(&mut self, ctx: &mut dyn Platform, id: u32, secs: u32, append: bool) {
        let now = (ctx.now_unix().max(0) as u32).max(id);
        let s = match (append, self.get(id)) {
            (true, Some(s)) => Summary { pending: true, updated: now, ..s.clone() },
            (true, None) => return,
            _ => Summary { id, pending: true, title: format!("Nagranie {}:{:02}", secs / 60, secs % 60), tags: String::new(), updated: id },
        };
        self.put(ctx, s);
    }

    /// Saves an edited body (e.g. a ticked item) and tells the phone.
    pub fn update_body(&self, ctx: &mut dyn Platform, id: u32, body: &str) {
        save_body(ctx, id, body);
        if let Some(s) = self.get(id) {
            publish(ctx, id, ToPhone::NoteUpdate { id, title: &s.title, tags: &s.tags, body });
        }
    }

    /// Deletes a note here and on the phone.
    pub fn delete(&mut self, ctx: &mut dyn Platform, id: u32) {
        self.notes.retain(|n| n.id != id);
        self.save(ctx);
        ctx.remove(&body_key(id));
        publish(ctx, id, ToPhone::NoteDelete { id });
    }

    /// Applies a line from the phone; returns the note's id.
    pub fn apply(&mut self, ctx: &mut dyn Platform, line: &NoteLine) -> Option<u32> {
        match line {
            NoteLine::Text { id, title, tags, body } => {
                let title = if title.trim().is_empty() { "Notatka" } else { title };
                save_body(ctx, *id, body.trim_end());
                let updated = self.get(*id).map_or(*id, |s| s.updated);
                self.put(ctx, Summary { id: *id, pending: false, title: title.into(), tags: tags.clone(), updated });
                Some(*id)
            }
            NoteLine::Failed { id, message } => {
                let s = self.get(*id).filter(|s| s.pending)?.clone();
                // A failed new note shows the reason; a failed addition
                // leaves the note as it was.
                if s.title.starts_with("Nagranie ") && load_body(ctx, *id).is_empty() {
                    save_body(ctx, *id, message);
                    self.put(ctx, Summary { pending: false, title: "Nie rozpoznano".into(), ..s });
                } else {
                    self.put(ctx, Summary { pending: false, ..s });
                }
                Some(*id)
            }
        }
    }

    /// [`Self::apply`] for a raw `NT` / `NE` line (tests, previews).
    pub fn apply_line(&mut self, ctx: &mut dyn Platform, line: &str) -> Option<u32> {
        match FromPhone::parse(line)? {
            FromPhone::Note(n) => self.apply(ctx, &n),
            _ => None,
        }
    }
}

/// Sends a line now, or keeps it (replacing older lines for the same note;
/// when full, the oldest lines go) until [`flush_outbox`].
fn publish(ctx: &mut dyn Platform, id: u32, msg: ToPhone) {
    let line = msg.to_string();
    if ctx.send_chat(&line) {
        return;
    }
    let mut buf = alloc::vec![0u8; MAX_OUTBOX];
    let n = ctx.load(OUTBOX_KEY, &mut buf).unwrap_or(0);
    let id = format!("{id}");
    let mut out: Vec<&str> = core::str::from_utf8(&buf[..n]).unwrap_or("").lines().filter(|l| l.split('\t').nth(1) != Some(&id)).collect();
    out.push(&line);
    while out.iter().map(|l| l.len() + 1).sum::<usize>() > MAX_OUTBOX {
        out.remove(0);
    }
    ctx.save(OUTBOX_KEY, out.join("\n").as_bytes());
}

/// Sends queued edits (after the phone's hello).
pub fn flush_outbox(ctx: &mut dyn Platform) {
    let mut buf = alloc::vec![0u8; MAX_OUTBOX];
    let Some(n) = ctx.load(OUTBOX_KEY, &mut buf) else { return };
    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
    let unsent: Vec<&str> = text.lines().skip_while(|l| ctx.send_chat(l)).collect();
    if unsent.is_empty() {
        ctx.remove(OUTBOX_KEY);
    } else {
        ctx.save(OUTBOX_KEY, unsent.join("\n").as_bytes());
    }
}

/// `Some(ticked, text)` for a checklist line.
pub fn parse_item(line: &str) -> Option<(bool, &str)> {
    line.strip_prefix("[ ] ").map(|t| (false, t)).or_else(|| line.strip_prefix("[x] ").map(|t| (true, t)))
}

/// Flips the checklist item at body line `idx`.
pub fn toggle_item(body: &str, idx: usize) -> String {
    let lines: Vec<String> = body
        .split('\n')
        .enumerate()
        .map(|(i, l)| match parse_item(l) {
            Some((done, t)) if i == idx => format!("[{}] {t}", if done { ' ' } else { 'x' }),
            _ => l.into(),
        })
        .collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;

    #[test]
    fn phone_lines_and_storage() {
        let mut ctx = MemoryPlatform::default();
        let mut ix = Index::default();
        ix.add_pending(&mut ctx, 1000, 83, false);
        assert_eq!(ix.get(1000).unwrap().title, "Nagranie 1:23");
        ix.apply_line(&mut ctx, "NT\t1000\tZakupy\tdom,zakupy\tKupić:\u{1F}[ ] mleko\u{1F}[x] chleb");
        assert_eq!(Index::load(&mut ctx), ix);
        let s = ix.get(1000).unwrap();
        assert_eq!((s.pending, s.title.as_str(), s.tags().count()), (false, "Zakupy", 2));
        assert_eq!(load_body(&mut ctx, 1000), "Kupić:\n[ ] mleko\n[x] chleb");
        assert_eq!(ix.all_tags()[0], ("dom".into(), 1));
        assert_eq!(ix.new_id(5), 1001);
        // A failed addition leaves the note intact; a failed new note shows why.
        ix.add_pending(&mut ctx, 1000, 0, true);
        ix.apply_line(&mut ctx, "NE\t1000\tCisza");
        assert_eq!(ix.get(1000).unwrap().title, "Zakupy");
        ix.add_pending(&mut ctx, 2000, 5, false);
        ix.apply_line(&mut ctx, "NE\t2000\tCisza");
        // Dopisz brings a note to the top of the list.
        assert_eq!(ix.recent().iter().map(|s| s.id).collect::<Vec<_>>(), [2000, 1000]);
        ctx.now = 3000;
        ix.add_pending(&mut ctx, 1000, 0, true);
        ix.apply_line(&mut ctx, "NT\t1000\tZakupy\tdom\tKupić: mleko, chleb, masło");
        assert_eq!(ix.recent().iter().map(|s| s.id).collect::<Vec<_>>(), [1000, 2000]);
        assert_eq!(Index::load(&mut ctx), ix, "saved with the new order");
        assert_eq!((ix.get(2000).unwrap().title.as_str(), load_body(&mut ctx, 2000).as_str()), ("Nie rozpoznano", "Cisza"));
    }

    #[test]
    fn full_index_with_longest_fields_reloads() {
        let mut ctx = MemoryPlatform::default();
        let mut ix = Index::default();
        let long = "Bardzo długi tytuł notatki z polskimi znakami ąęśćżźółń";
        for id in 1..=MAX_NOTES as u32 {
            ix.apply_line(&mut ctx, &format!("NT\t{id}\t{long}\t{long}\tb"));
        }
        assert_eq!(Index::load(&mut ctx).notes.len(), MAX_NOTES, "nothing lost");
    }

    #[test]
    fn reads_the_saved_format() {
        let b = [1, 1, 0, 0xE8, 3, 0, 0, 1, 1, b'T', 3, b'a', b',', b'b'];
        let s = Summary { id: 1000, pending: true, title: "T".into(), tags: "a,b".into(), updated: 1000 };
        assert_eq!(Index::decode(&b), Some(Index { notes: alloc::vec![s] }), "version 1");
        // Version 2 adds the time of the last change.
        let b2 = [2, 1, 0, 0xE8, 3, 0, 0, 0, 1, b'T', 0, 0xD0, 7, 0, 0];
        let s2 = Summary { id: 1000, pending: false, title: "T".into(), tags: "".into(), updated: 2000 };
        let ix = Index { notes: alloc::vec![s2] };
        assert_eq!(Index::decode(&b2), Some(ix.clone()), "version 2");
        let mut ctx = MemoryPlatform::default();
        ix.save(&mut ctx);
        assert_eq!(ctx.load_vec(INDEX_KEY, 64).unwrap(), b2);
    }

    #[test]
    fn edits_wait_for_the_phone() {
        let mut ctx = MemoryPlatform::default();
        let mut ix = Index::default();
        ix.apply_line(&mut ctx, "NT\t7\tT\t\t[ ] a");
        let body = toggle_item(&load_body(&mut ctx, 7), 0);
        assert_eq!(body, "[x] a");
        ix.update_body(&mut ctx, 7, &body);
        ix.apply_line(&mut ctx, "NT\t8\tU\t\tb");
        ix.update_body(&mut ctx, 8, "c");
        ix.delete(&mut ctx, 7);
        ctx.chat_out = Some(Vec::new());
        flush_outbox(&mut ctx);
        assert_eq!(ctx.chat_out.as_deref().unwrap(), ["NU\t8\tU\t\tc", "ND\t7"]);
        assert!(ctx.load(OUTBOX_KEY, &mut [0u8; 8]).is_none());
    }

    #[test]
    fn a_full_outbox_drops_its_oldest_lines() {
        let mut ctx = MemoryPlatform::default();
        let body = "x".repeat(2900);
        for id in 1..=8 {
            publish(&mut ctx, id, ToPhone::NoteUpdate { id, title: "T", tags: "", body: &body });
        }
        publish(&mut ctx, 1, ToPhone::NoteDelete { id: 1 });
        ctx.chat_out = Some(Vec::new());
        flush_outbox(&mut ctx);
        let sent = ctx.chat_out.unwrap();
        assert_eq!(sent.last().unwrap(), "ND\t1", "the newest line is kept");
        assert!(sent.len() >= 4 && sent[0].starts_with("NU\t") && !sent[0].starts_with("NU\t2\t"), "{}", sent.len());
    }
}
