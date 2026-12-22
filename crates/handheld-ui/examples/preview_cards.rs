//! Renders chosen cards (by frequency rank) front + back to target/preview:
//! `cargo run --example preview_cards -- 816 1055 974` (`--sentences` first:
//! the sentence cards instead)
use std::fs;
use std::io::Write;

use handheld_ui::deck::DECK_RU as DECK;
use handheld_ui::deck::{RUSSIAN, RUSSIAN_SENTENCES};
use handheld_ui::flashcards::FlashcardApp;
use handheld_ui::{App, DisplayBuffer, HEIGHT, WIDTH};

fn main() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/preview/cards");
    fs::create_dir_all(dir).unwrap();
    let sentences = std::env::args().nth(1).as_deref() == Some("--sentences");
    let mut t = FlashcardApp::new(if sentences { &RUSSIAN_SENTENCES } else { &RUSSIAN });
    for arg in std::env::args().skip(1 + sentences as usize) {
        let rank: u16 = arg.parse().expect("rank");
        let Some(idx) = DECK.iter().position(|c| c.rank == rank) else {
            eprintln!("rank {rank} not in deck");
            continue;
        };
        for back in [false, true] {
            t.preview_card(idx as u16, back);
            let mut fb = DisplayBuffer::new();
            t.render(&mut fb);
            let path = format!("{dir}/{rank:04}_{}.pbm", if back { "b" } else { "a" });
            let mut f = fs::File::create(&path).unwrap();
            write!(f, "P4\n{WIDTH} {HEIGHT}\n").unwrap();
            f.write_all(&fb.as_bytes().iter().map(|b| !b).collect::<Vec<u8>>()).unwrap();
        }
    }
}
