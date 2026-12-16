//! Renders the course menu and Powiedz to screens to target/preview/powiedz_*.pbm.
use handheld_ui::languages::LanguagesApp;
use handheld_ui::powiedz::PowiedzApp;
use handheld_ui::proto::FromPhone;
use handheld_ui::{App, Button, DisplayBuffer, MemoryPlatform, SystemEvent, HEIGHT, WIDTH};
use std::{fs, io::Write};

fn save(n: &str, app: &dyn App) {
    let mut fb = DisplayBuffer::new();
    app.render(&mut fb);
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/preview");
    fs::create_dir_all(dir).unwrap();
    let mut f = fs::File::create(format!("{dir}/powiedz_{n}.pbm")).unwrap();
    write!(f, "P4\n{WIDTH} {HEIGHT}\n").unwrap();
    f.write_all(&fb.as_bytes().iter().map(|b| !b).collect::<Vec<u8>>()).unwrap();
}

fn main() {
    handheld_ui::battery::set(3900, false);
    let pwr = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
    let mut p = MemoryPlatform { now: 1_800_000_000, chat_out: Some(Vec::new()), ..Default::default() };
    let mut langs = LanguagesApp::new();
    langs.on_mount(&mut p);
    langs.handle_event(&pwr, &mut p); // Русский
    save("a_course_menu", &langs);
    // Some known cards: learn two in the flashcards.
    langs.handle_event(&pwr, &mut p);
    langs.handle_event(&pwr, &mut p);
    langs.handle_event(&pwr, &mut p);
    let mut app = PowiedzApp::new(&handheld_ui::deck::RUSSIAN);
    app.on_mount(&mut p);
    let line = |app: &mut PowiedzApp, p: &mut MemoryPlatform, l: &str| app.phone(&FromPhone::parse(l).unwrap(), p);
    line(&mut app, &mut p, "PQ\t1\tТвой друг рассказал интересную историю. Спроси, когда это было.\tKolega opowiedział ciekawą historię. Zapytaj, kiedy to było.");
    save("b_ask", &app);
    app.handle_event(&SystemEvent::ButtonPress { button: Button::Boot, long_press: false }, &mut p);
    save("c_ask_pl", &app);
    app.handle_event(&pwr, &mut p);
    app.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p);
    line(&mut app, &mut p, "PA\t1\tc\tКогда это быль?\tКогда это было?\t„было” – czas przeszły od „быть” (ono).");
    save("d_verdict", &app);
}
