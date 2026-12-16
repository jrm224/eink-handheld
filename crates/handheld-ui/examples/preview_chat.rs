//! Renders the Basia chat screens + launcher badge to target/preview/chat_*.pbm.
use std::{fs, io::Write};
use handheld_ui::chat::{ChatEvent, Log};
use handheld_ui::chat_app::ChatApp;
use handheld_ui::launcher::Launcher;
use handheld_ui::remote::{set_status, LinkStatus};
use handheld_ui::{App, Button, DisplayBuffer, MemoryPlatform, SystemEvent, HEIGHT, WIDTH};
fn save(n: &str, fb: &DisplayBuffer) {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/preview");
    fs::create_dir_all(dir).unwrap();
    let mut f = fs::File::create(format!("{dir}/chat_{n}.pbm")).unwrap();
    write!(f, "P4\n{WIDTH} {HEIGHT}\n").unwrap();
    f.write_all(&fb.as_bytes().iter().map(|b| !b).collect::<Vec<u8>>()).unwrap();
}
fn main() {
    handheld_ui::battery::set(3900, false);
    set_status(LinkStatus::Connected);
    let now = 1_791_973_800;
    let mut p = MemoryPlatform { now, chat_out: Some(Vec::new()), ..Default::default() };
    let mut log = Log::default();
    let msgs = [(false, "Hej! O której wracasz?"), (true, "Koło 18, a co?"), (false, "Kupisz mleko i chleb po drodze? 🙏"), (true, "Jasne 👍"), (false, "Dzięki kochanie ❤️ do zobaczenia")];
    for (i, (mine, t)) in msgs.iter().enumerate() {
        log.apply(&ChatEvent::Message { id: i as u32 + 1, mine: *mine, time: now as u32 - 3000 + i as u32 * 400, text: t.to_string() }, false);
    }
    log.save(&mut p);
    let mut fb = DisplayBuffer::new();
    Launcher::new().render(&mut fb);
    save("a_launcher", &fb);
    let mut app = ChatApp::new();
    app.on_mount(&mut p);
    let mut fb = DisplayBuffer::new();
    app.render(&mut fb);
    save("b_conv", &fb);
    app.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p);
    let mut fb = DisplayBuffer::new();
    app.render(&mut fb);
    save("c_replies", &fb);
    app.handle_event(&SystemEvent::TouchTap { x: 100, y: 25 + 29 * 2 + 10 }, &mut p);
    let mut fb = DisplayBuffer::new();
    app.render(&mut fb);
    save("d_confirm", &fb);
}
