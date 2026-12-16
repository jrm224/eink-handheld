//! Renders the Media Remote screen (waiting + connected) to target/preview.
use std::{fs, io::Write};
use handheld_ui::media::MediaRemoteApp;
use handheld_ui::remote::{set_status, LinkStatus};
use handheld_ui::{App, DisplayBuffer, HEIGHT, WIDTH};
fn main() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/preview");
    fs::create_dir_all(dir).unwrap();
    handheld_ui::battery::set(3900, false);
    for (s, n) in [(LinkStatus::Waiting, "a"), (LinkStatus::Connected, "b")] {
        set_status(s);
        let mut fb = DisplayBuffer::new();
        fb.clear_white();
        MediaRemoteApp::new().render(&mut fb);
        let mut f = fs::File::create(format!("{dir}/media_{n}.pbm")).unwrap();
        write!(f, "P4\n{WIDTH} {HEIGHT}\n").unwrap();
        f.write_all(&fb.as_bytes().iter().map(|b| !b).collect::<Vec<u8>>()).unwrap();
    }
}
