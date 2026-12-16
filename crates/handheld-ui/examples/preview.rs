//! Renders screens to `target/preview/*.pbm` so the layout can be checked on
//! the host without flashing: `cargo run --example preview`.

use std::fs;
use std::io::Write;

use handheld_ui::{Button, DisplayBuffer, MemoryPlatform, Shell, SystemEvent, HEIGHT, WIDTH};

fn dump(name: &str, fb: &DisplayBuffer) {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/preview");
    fs::create_dir_all(dir).unwrap();
    let path = format!("{dir}/{name}.pbm");
    let mut f = fs::File::create(&path).unwrap();
    write!(f, "P4\n{WIDTH} {HEIGHT}\n").unwrap();
    // PBM uses 1 = black; the panel buffer uses 1 = white.
    let inverted: Vec<u8> = fb.as_bytes().iter().map(|b| !b).collect();
    f.write_all(&inverted).unwrap();
    println!("wrote {path}");
}

fn main() {
    let mut shell = Shell::new(Box::new(MemoryPlatform::on_day(100)));
    let mut fb = DisplayBuffer::new();
    let left = SystemEvent::ButtonPress { button: Button::Boot, long_press: false };
    let right = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
    let back = SystemEvent::ButtonPress { button: Button::Boot, long_press: true };

    let mut shot = |shell: &Shell, name: &str| {
        shell.render(&mut fb);
        dump(name, &fb);
    };

    let header = SystemEvent::TouchTap { x: 10, y: 5 };
    handheld_ui::battery::set(3905, false);
    shot(&shell, "00_launcher");
    shell.handle_event(&right); // Languages
    shot(&shell, "01_languages");
    shell.handle_event(&left); // Deutsch
    shell.handle_event(&right); // course menu
    shot(&shell, "02_course_menu");
    shell.handle_event(&right); // Ucz się
    handheld_ui::battery::set(4190, true);
    shot(&shell, "03_de_front");
    handheld_ui::battery::set(3400, false);
    shell.handle_event(&left); // Pokaż
    shot(&shell, "04_de_back");
    shell.handle_event(&right); // Znam
    shell.handle_event(&header); // -> course menu
    shell.handle_event(&left); // Resetuj postęp
    shot(&shell, "05_course_menu_reset");
    shell.handle_event(&right);
    shot(&shell, "06_confirm_reset");
    let _ = back;
}
