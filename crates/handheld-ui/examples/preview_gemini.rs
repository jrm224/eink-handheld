//! Renders the Gemini home + answer screens to target/preview/gemini_*.pbm.
use std::{fs, io::Write};
use handheld_ui::chat::ChatEvent;
use handheld_ui::proto::FromPhone;
use handheld_ui::gemini_app::GeminiApp;
use handheld_ui::{App, Button, DisplayBuffer, MemoryPlatform, SystemEvent, HEIGHT, WIDTH};
fn save(n: &str, fb: &DisplayBuffer) {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/preview");
    fs::create_dir_all(dir).unwrap();
    let mut f = fs::File::create(format!("{dir}/gemini_{n}.pbm")).unwrap();
    write!(f, "P4\n{WIDTH} {HEIGHT}\n").unwrap();
    f.write_all(&fb.as_bytes().iter().map(|b| !b).collect::<Vec<u8>>()).unwrap();
}
fn main() {
    handheld_ui::battery::set(3900, false);
    let mut p = MemoryPlatform { now: 1_791_973_800, chat_out: Some(Vec::new()), ..Default::default() };
    let mut app = GeminiApp::new();
    app.on_mount(&mut p);
    app.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p);
    app.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p);
    app.phone(&FromPhone::Chat(ChatEvent::Answer { id: 1, question: "Jaka jest stolica Australii i ile ma mieszkańców?".into(), answer: "Stolicą Australii jest Canberra. Liczy około 460 tysięcy mieszkańców. Miasto zostało zaprojektowane jako kompromis między Sydney a Melbourne i jest siedzibą parlamentu federalnego.".into() }), &mut p);
    let mut fb = DisplayBuffer::new();
    app.render(&mut fb);
    save("b_answer", &fb);
    app.handle_event(&SystemEvent::Back, &mut p);
    app.handle_event(&SystemEvent::ButtonPress { button: Button::Boot, long_press: false }, &mut p);
    app.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p); // tick on
    let mut fb = DisplayBuffer::new();
    app.render(&mut fb);
    save("a_home", &fb);
}
