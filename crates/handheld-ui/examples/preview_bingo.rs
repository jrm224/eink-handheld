//! Renders bingo cards (front, word list, first word's detail) to
//! target/preview/bingo: `cargo run --example preview_bingo -- 2 4 7`
use std::fs;
use std::io::Write;

use handheld_ui::deck::{DECK_PL_7, SCRABBLE_7};
use handheld_ui::flashcards::FlashcardApp;
use handheld_ui::{App, DisplayBuffer, MemoryPlatform, SystemEvent, HEIGHT, WIDTH};

fn save(dir: &str, name: &str, fb: &DisplayBuffer) {
    let mut f = fs::File::create(format!("{dir}/{name}.pbm")).unwrap();
    write!(f, "P4\n{WIDTH} {HEIGHT}\n").unwrap();
    f.write_all(&fb.as_bytes().iter().map(|b| !b).collect::<Vec<u8>>()).unwrap();
}

fn main() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/preview/bingo");
    fs::create_dir_all(dir).unwrap();
    let mut p = MemoryPlatform::on_day(100);
    let mut t = FlashcardApp::new(&SCRABBLE_7);
    for arg in std::env::args().skip(1) {
        let rank: u16 = arg.parse().expect("rank");
        let Some(idx) = DECK_PL_7.iter().position(|c| c.rank == rank) else { continue };
        for (back, name) in [(false, "a"), (true, "b")] {
            t.preview_card(idx as u16, back);
            let mut fb = DisplayBuffer::new();
            t.render(&mut fb);
            save(dir, &format!("{rank:04}_{name}"), &fb);
        }
        // Tap the first word row -> detail view.
        t.handle_event(&SystemEvent::TouchTap { x: 100, y: 50 }, &mut p);
        let mut fb = DisplayBuffer::new();
        t.render(&mut fb);
        save(dir, &format!("{rank:04}_c"), &fb);
    }
}
