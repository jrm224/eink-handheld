//! Renders Notatki screens to target/preview/notes_*.pbm.
use std::{fs, io::Write};
use handheld_ui::notes_app::NotesApp;
use handheld_ui::{App, Button, DisplayBuffer, MemoryPlatform, SystemEvent, HEIGHT, WIDTH};
fn save(n: &str, app: &NotesApp) {
    let mut fb = DisplayBuffer::new();
    app.render(&mut fb);
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/preview");
    fs::create_dir_all(dir).unwrap();
    let mut f = fs::File::create(format!("{dir}/notes_{n}.pbm")).unwrap();
    write!(f, "P4\n{WIDTH} {HEIGHT}\n").unwrap();
    f.write_all(&fb.as_bytes().iter().map(|b| !b).collect::<Vec<u8>>()).unwrap();
}
fn main() {
    handheld_ui::battery::set(3900, false);
    let mut p = MemoryPlatform { now: 1_792_489_000, record_secs: 23, ..Default::default() };
    let mut app = NotesApp::new();
    app.on_mount(&mut p);
    for line in [
        "NT\t1792300000\tPomysł na prezent\tprezenty,basia\tKsiążka o ogrodach albo warsztaty ceramiki w Krakowie.",
        "NT\t1792400000\tDzień w biurze\tdziennik,praca\tDużo spotkań, ale udało się skończyć zegar w czytniku. Wieczorem spacer nad Wisłą.",
        "NT\t1792450000\tZakupy na weekend\tdom,zakupy\tNa sobotnią kolację:\u{1F}[x] mleko\u{1F}[ ] chleb na zakwasie\u{1F}[ ] pomidory malinowe i bazylia\u{1F}[ ] wino",
    ] {
        app.phone(&handheld_ui::proto::FromPhone::parse(line).unwrap(), &mut p);
    }
    app.handle_event(&SystemEvent::ButtonPress { button: Button::Boot, long_press: true }, &mut p);
    save("b_recording", &app);
    app.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p);
    save("a_home", &app);
    app.handle_event(&SystemEvent::TouchTap { x: 100, y: 25 + 3 * 35 + 5 }, &mut p);
    save("c_note", &app);
    app.handle_event(&SystemEvent::Back, &mut p);
    app.handle_event(&SystemEvent::TouchTap { x: 100, y: 25 + 35 + 5 }, &mut p);
    save("d_tags", &app);
}
