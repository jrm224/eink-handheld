//! Saved Rozmowa conversations. The handheld keeps the list (id, language,
//! title) and each conversation's last summary, so it can be browsed
//! offline like Notatki; the transcripts live on the phone, which picks a
//! conversation up again from its id (`RS` field 8) and forgets it on `RD`.
//!
//! A conversation is listed when it starts (titled by its date until the
//! phone's summary names it). The summary (`RX\t<text>\t<title>\t<id>`) is
//! stored by the shell even if Rozmowa was left meanwhile; an empty title
//! means the conversation was too short to keep.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::app::Platform;
use crate::blob::{Reader, Writer};

const KEY: &str = "rz_convs";
const VERSION: u8 = 1;
/// Conversations kept (all languages); the oldest go first.
const MAX: usize = 60;
const MAX_SUMMARY: usize = 1500;
const MAX_TITLE: usize = 60;
const MAX_LANG: usize = 16;
/// Largest saved entry: id, language tag, title.
const ENTRY_MAX: usize = 4 + (1 + MAX_LANG) + (1 + MAX_TITLE);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conv {
    /// Unix time the conversation started.
    pub id: u32,
    /// The course's speech language tag (e.g. `ru-RU`).
    pub lang: String,
    /// The phone's title ("" until the first summary).
    pub title: String,
}

#[derive(Debug, Default)]
pub struct Convs {
    /// Most recently used first.
    pub list: Vec<Conv>,
}

fn summary_key(id: u32) -> String {
    format!("rzs{id}")
}

impl Convs {
    pub fn load(ctx: &mut dyn Platform) -> Self {
        let Some(b) = ctx.load_vec(KEY, 1 + MAX * ENTRY_MAX) else { return Self::default() };
        let mut r = Reader::new(&b);
        let mut list = Vec::new();
        if r.version(VERSION).is_some() {
            while let (Some(id), Some(lang), Some(title)) = (r.u32(), r.str8(), r.str8()) {
                list.push(Conv { id, lang, title });
            }
        }
        Self { list }
    }

    fn save(&self, ctx: &mut dyn Platform) {
        let mut w = Writer::new();
        w.u8(VERSION);
        for c in &self.list {
            w.u32(c.id).str8(crate::text::cut(&c.lang, MAX_LANG).as_str()).str8(&c.title);
        }
        ctx.save(KEY, &w.finish());
    }

    /// The conversations of one language, most recent first.
    pub fn of(&self, lang: &str) -> Vec<Conv> {
        self.list.iter().filter(|c| c.lang == lang).cloned().collect()
    }

    /// A new conversation, or one picked up again: listed first.
    pub fn touch(ctx: &mut dyn Platform, id: u32, lang: &str) {
        let mut c = Self::load(ctx);
        let conv = match c.list.iter().position(|x| x.id == id) {
            Some(i) => c.list.remove(i),
            None => Conv { id, lang: lang.into(), title: String::new() },
        };
        c.list.insert(0, conv);
        for old in c.list.split_off(c.list.len().min(MAX)) {
            ctx.remove(&summary_key(old.id));
        }
        c.save(ctx);
    }

    /// The phone's summary of conversation `id` (see the module doc).
    pub fn summarized(ctx: &mut dyn Platform, id: u32, title: &str, summary: &str) {
        let mut c = Self::load(ctx);
        let Some(i) = c.list.iter().position(|x| x.id == id) else { return };
        if title.is_empty() {
            if ctx.load_vec(&summary_key(id), MAX_SUMMARY + 2).is_none() {
                c.list.remove(i); // too short, never summarized
                c.save(ctx);
            }
            return;
        }
        c.list[i].title = crate::text::cut(title, MAX_TITLE);
        c.save(ctx);
        let mut w = Writer::new();
        w.str16(&crate::text::cut(summary, MAX_SUMMARY));
        ctx.save(&summary_key(id), &w.finish());
    }

    pub fn summary(ctx: &mut dyn Platform, id: u32) -> Option<String> {
        let b = ctx.load_vec(&summary_key(id), MAX_SUMMARY + 2)?;
        Reader::new(&b).str16()
    }

    pub fn delete(ctx: &mut dyn Platform, id: u32) {
        let mut c = Self::load(ctx);
        c.list.retain(|x| x.id != id);
        c.save(ctx);
        ctx.remove(&summary_key(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;

    #[test]
    fn saved_format_is_stable() {
        // Version 1, then (id u32 LE, lang str8, title str8) per conversation.
        let b = [1, 0x10, 0x27, 0, 0, 5, b'r', b'u', b'-', b'R', b'U', 2, b'H', b'i'];
        let mut ctx = MemoryPlatform::default();
        ctx.save(KEY, &b);
        let c = Convs::load(&mut ctx);
        assert_eq!(c.list, [Conv { id: 10_000, lang: "ru-RU".into(), title: "Hi".into() }]);
        c.save(&mut ctx);
        assert_eq!(ctx.load_vec(KEY, 64).unwrap(), b);
    }

    #[test]
    fn list_summaries_and_deletion() {
        let mut p = MemoryPlatform::default();
        Convs::touch(&mut p, 100, "ru-RU");
        Convs::touch(&mut p, 200, "de-DE");
        Convs::touch(&mut p, 300, "ru-RU");
        let ru: Vec<u32> = Convs::load(&mut p).of("ru-RU").iter().map(|c| c.id).collect();
        assert_eq!(ru, [300, 100]);
        Convs::summarized(&mut p, 100, "Weekend", "Dobrze: dużo");
        Convs::touch(&mut p, 100, "ru-RU"); // picked up again: first
        let c = Convs::load(&mut p);
        assert_eq!((c.list[0].id, c.list[0].title.as_str()), (100, "Weekend"));
        assert_eq!(Convs::summary(&mut p, 100).as_deref(), Some("Dobrze: dużo"));
        // Too short (empty title): dropped unless it was summarized before.
        Convs::summarized(&mut p, 300, "", "Za krótka");
        Convs::summarized(&mut p, 100, "", "Za krótka");
        let ids: Vec<u32> = Convs::load(&mut p).list.iter().map(|c| c.id).collect();
        assert_eq!(ids, [100, 200]);
        Convs::delete(&mut p, 100);
        assert_eq!(Convs::summary(&mut p, 100), None);
        assert_eq!(Convs::load(&mut p).list.len(), 1);
    }

    #[test]
    fn full_list_with_longest_titles_reloads() {
        let mut p = MemoryPlatform::default();
        let title = "Длинное название разговора о погоде и планах на выходные";
        for id in 1..=MAX as u32 {
            Convs::touch(&mut p, id, "ru-RU");
            Convs::summarized(&mut p, id, title, "x");
        }
        let c = Convs::load(&mut p);
        assert_eq!(c.list.len(), MAX, "nothing lost");
        assert!(c.list.iter().all(|e| e.title.len() <= MAX_TITLE && !e.title.is_empty()));
    }

    #[test]
    fn keeps_at_most_max() {
        let mut p = MemoryPlatform::default();
        for id in 0..(MAX as u32 + 5) {
            Convs::touch(&mut p, id + 1, "it-IT");
        }
        let c = Convs::load(&mut p);
        assert_eq!(c.list.len(), MAX);
        assert_eq!(c.list[0].id, MAX as u32 + 5);
    }
}
