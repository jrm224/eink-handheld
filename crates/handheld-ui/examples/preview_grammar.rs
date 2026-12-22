//! Renders grammar lesson screens to target/preview/grammar_*.pbm.
use std::{fs, io::Write};
use handheld_ui::grammar::{GrammarApp, GRAMMAR_RU};
use handheld_ui::{App, Button, DisplayBuffer, MemoryPlatform, SystemEvent, HEIGHT, WIDTH};
fn save(n: &str, g: &GrammarApp) {
    let mut fb = DisplayBuffer::new();
    g.render(&mut fb);
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/preview");
    fs::create_dir_all(dir).unwrap();
    let mut f = fs::File::create(format!("{dir}/grammar_{n}.pbm")).unwrap();
    write!(f, "P4\n{WIDTH} {HEIGHT}\n").unwrap();
    f.write_all(&fb.as_bytes().iter().map(|b| !b).collect::<Vec<u8>>()).unwrap();
}
fn main() {
    handheld_ui::battery::set(3900, false);
    let mut p = MemoryPlatform { now: 7, ..Default::default() };
    let mut g = GrammarApp::new(GRAMMAR_RU, "ru-RU", "", "Русский", &mut p);
    let pwr = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
    save("a_list", &g);
    g.handle_event(&pwr, &mut p);
    save("b_rule", &g);
    g.handle_event(&pwr, &mut p);
    g.handle_event(&pwr, &mut p); // drills
    save("c_choice", &g);
    g.handle_event(&SystemEvent::TouchTap { x: 50, y: 120 }, &mut p);
    save("d_answered", &g);
}
