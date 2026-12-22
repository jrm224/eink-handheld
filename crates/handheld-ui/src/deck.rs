//! Flashcard decks, generated at build time from `data/{ru,de,it}_core.tsv`
//! (see tools/deck/). Sources: FrequencyWords (MIT) for ranking; OpenRussian
//! (CC BY-SA 4.0) for Russian lemmas/stress; lemmatization-lists (ODbL) for
//! German/Italian lemmas.

/// One flashcard. Russian stress is marked with U+0301 after the vowel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Card {
    /// Frequency rank (1 = most common). Also the key for saved progress.
    pub rank: u16,
    pub headword: &'static str,
    /// Polish part-of-speech label, e.g. "czas. ndk.".
    pub pos: &'static str,
    /// Polish gloss.
    pub pl: &'static str,
    /// Example sentence in the target language (field name is historical).
    pub ru: &'static str,
    /// Polish translation of the example.
    pub pl_ex: &'static str,
    /// Optional note: forms, false friends, grammar.
    pub note: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/deck.rs"));

/// A language course: one deck plus its storage namespace.
#[derive(Debug)]
pub struct Language {
    /// ASCII name for the header bar.
    pub title: &'static str,
    /// Native name for the language menu.
    pub native: &'static str,
    pub deck: &'static [Card],
    /// BCP-47 language tag for speech output.
    pub tts: &'static str,
    /// "In this language", in Polish ("po rosyjsku").
    pub adverb: &'static str,
    /// Prefix for persisted progress keys. Russian keeps "" so progress saved
    /// before multi-language support stays valid.
    pub key_prefix: &'static str,
    /// What a card's front shows.
    pub front: Front,
    /// Grammar lessons (empty: no "Gramatyka" entry).
    pub grammar: &'static [crate::grammar::Topic],
    /// The course's sentence cards ("Zdania" in its menu), if any.
    pub sentences: Option<&'static Language>,
}

/// What a card's front shows (the back reveals the rest).
#[derive(Debug, Clone, Copy)]
pub enum Front {
    /// The headword and its example sentence.
    Word,
    /// Only the rack (`ru` column), not the headword: the learner must find
    /// the word(s) themselves (Scrabble bingos).
    Rack,
    /// The example's Polish translation; the answer is the example itself.
    /// A card unlocks once its word has been learned in `words` (same deck).
    Sentence { words: &'static Language },
}

pub static RUSSIAN: Language =
    Language { title: "Russian", native: "Русский", deck: DECK_RU, tts: "ru-RU", adverb: "po rosyjsku", key_prefix: "", front: Front::Word, grammar: crate::grammar::GRAMMAR_RU, sentences: Some(&RUSSIAN_SENTENCES) };
pub static GERMAN: Language =
    Language { title: "German", native: "Deutsch", deck: DECK_DE, tts: "de-DE", adverb: "po niemiecku", key_prefix: "de_", front: Front::Word, grammar: crate::grammar::GRAMMAR_DE, sentences: Some(&GERMAN_SENTENCES) };
pub static ITALIAN: Language =
    Language { title: "Italian", native: "Italiano", deck: DECK_IT, tts: "it-IT", adverb: "po włosku", key_prefix: "it_", front: Front::Word, grammar: crate::grammar::GRAMMAR_IT, sentences: Some(&ITALIAN_SENTENCES) };

/// Russian example sentences, Polish on the front (in the Russian course menu).
pub static RUSSIAN_SENTENCES: Language = Language {
    title: "Zdania RU",
    native: "Zdania PL → RU",
    deck: DECK_RU,
    tts: "ru-RU",
    adverb: "po rosyjsku",
    key_prefix: "zd_",
    front: Front::Sentence { words: &RUSSIAN },
    grammar: &[],
    sentences: None,
};

/// German example sentences, Polish on the front (in the German course menu).
pub static GERMAN_SENTENCES: Language = Language {
    title: "Zdania DE",
    native: "Zdania PL → DE",
    deck: DECK_DE,
    tts: "de-DE",
    adverb: "po niemiecku",
    key_prefix: "de_zd_",
    front: Front::Sentence { words: &GERMAN },
    grammar: &[],
    sentences: None,
};

/// Italian example sentences, Polish on the front (in the Italian course menu).
pub static ITALIAN_SENTENCES: Language = Language {
    title: "Zdania IT",
    native: "Zdania PL → IT",
    deck: DECK_IT,
    tts: "it-IT",
    adverb: "po włosku",
    key_prefix: "it_zd_",
    front: Front::Sentence { words: &ITALIAN },
    grammar: &[],
    sentences: None,
};

pub static LANGUAGES: [&Language; 3] = [&RUSSIAN, &GERMAN, &ITALIAN];

pub static SCRABBLE_2: Language =
    Language { title: "Scrabble 2", native: "2-literówki", deck: DECK_PL_2, tts: "pl-PL", adverb: "po polsku", key_prefix: "sc2_", front: Front::Word, grammar: &[], sentences: None };
pub static SCRABBLE_3: Language =
    Language { title: "Scrabble 3", native: "3-literówki", deck: DECK_PL_3, tts: "pl-PL", adverb: "po polsku", key_prefix: "sc3_", front: Front::Word, grammar: &[], sentences: None };
pub static SCRABBLE_7: Language =
    Language { title: "Binga (7)", native: "Binga (7-lit.)", deck: DECK_PL_7, tts: "pl-PL", adverb: "po polsku", key_prefix: "sc7_", front: Front::Rack, grammar: &[], sentences: None };
pub static SCRABBLE_Z: Language =
    Language { title: "Słowa z Ź", native: "Słowa z Ź", deck: DECK_PL_Z, tts: "pl-PL", adverb: "po polsku", key_prefix: "scz_", front: Front::Word, grammar: &[], sentences: None };

pub static SCRABBLE_COURSES: [&Language; 4] = [&SCRABBLE_2, &SCRABBLE_3, &SCRABBLE_7, &SCRABBLE_Z];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decks_are_ranked_and_complete() {
        assert!(DECK_RU.len() >= 1000);
        assert_eq!(DECK_PL_2.len(), 129);
        assert_eq!(DECK_PL_3.len(), 1519);
        assert_eq!(DECK_PL_7.len(), 1000);
        assert_eq!(DECK_PL_Z.len(), 1000);
        for lang in LANGUAGES {
            for c in lang.deck {
                assert!(!c.pl_ex.is_empty(), "{} rank {} missing pl_ex", lang.title, c.rank);
            }
        }
        for lang in LANGUAGES.into_iter().chain(SCRABBLE_COURSES) {
            assert!(lang.deck.windows(2).all(|w| w[0].rank < w[1].rank), "{}", lang.title);
            for c in lang.deck {
                assert!(!c.headword.is_empty() && !c.pl.is_empty() && !c.ru.is_empty(), "{c:?}");
            }
        }
    }
}
