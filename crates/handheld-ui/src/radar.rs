//! Real-time Flight Radar app: 1-bit monochrome map + rotated aircraft icons,
//! nearest-flights list, and per-aircraft telemetry/route detail card.
//!
//! Data arrives from the Android companion app (`Flights.kt`) over BLE:
//! - `FM` delivers a PackBits-RLE + Base64 `200x144` basemap tile whenever
//!   zoom or center changes.
//! - `FL` pushes live ADS-B snapshots every ~15 s while the app is open.
//! - `FT` fills in origin-destination routes asynchronously (`hexdb.io`).
//! - `FE` reports location/network errors.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Circle, Line, PrimitiveStyle, Rectangle};

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::display::{DisplayBuffer, WIDTH};
use crate::input::Button;
use crate::menu::{ListMenu, MenuAction, MenuItem};
use crate::proto::{Aircraft, FlightLine, FromPhone, ToPhone};
use crate::text::{self, Face};
use crate::widgets::{self, Bar, HEADER_H, INK, PAPER};

pub const MAP_W: usize = WIDTH as usize;
pub const MAP_H: usize = 144;
pub const MAP_Y: i32 = HEADER_H as i32;
pub const MAP_BYTES: usize = (MAP_W * MAP_H) / 8;

/// Available Mercator zoom levels (cycled by the Zoom button).
/// z=10 (~10 km radius) -> z=9 (~20 km) -> z=8 (~40 km) -> z=11 (~5 km).
const ZOOMS: [u8; 4] = [10, 9, 8, 11];

/// Fixed-point `(sin, cos)` * 256 for headings 0°, 15°, 30°, ..., 345° (0° = North / up).
const SIN_COS_15: [(i32, i32); 24] = [
    (0, 256),
    (66, 247),
    (128, 222),
    (181, 181),
    (222, 128),
    (247, 66),
    (256, 0),
    (247, -66),
    (222, -128),
    (181, -181),
    (128, -222),
    (66, -247),
    (0, -256),
    (-66, -247),
    (-128, -222),
    (-181, -181),
    (-222, -128),
    (-247, -66),
    (-256, 0),
    (-247, 66),
    (-222, 128),
    (-181, 181),
    (-128, 222),
    (-66, 247),
];

enum View {
    Map,
    List(ListMenu),
    Detail { key: String, route_requested: bool },
}

pub struct RadarApp {
    view: View,
    zoom_idx: usize,
    radius_km: u16,
    place: String,
    map_zoom: u8,
    map_bits: Option<Vec<u8>>,
    aircraft: Vec<Aircraft>,
    selected_key: Option<String>,
    routes_cache: Vec<(String, String)>,
    waiting: bool,
    error: Option<String>,
}

impl Default for RadarApp {
    fn default() -> Self {
        Self::new()
    }
}

impl RadarApp {
    pub fn new() -> Self {
        Self {
            view: View::Map,
            zoom_idx: 0,
            radius_km: 12,
            place: String::new(),
            map_zoom: 0,
            map_bits: None,
            aircraft: Vec::new(),
            selected_key: None,
            routes_cache: Vec::new(),
            waiting: false,
            error: None,
        }
    }

    fn zoom(&self) -> u8 {
        ZOOMS[self.zoom_idx]
    }

    fn aircraft_key(a: &Aircraft) -> String {
        if !a.callsign.is_empty() {
            a.callsign.clone()
        } else if !a.reg.is_empty() {
            a.reg.clone()
        } else {
            format!("{}_{}", a.x, a.y)
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let key = self.selected_key.as_deref()?;
        self.aircraft.iter().position(|a| Self::aircraft_key(a) == key)
    }

    fn request_watch(&mut self, ctx: &mut dyn Platform) {
        self.error = None;
        self.waiting = true;
        if !ctx.send(ToPhone::FlightWatch { zoom: self.zoom(), on: true }) {
            self.waiting = false;
            self.error = Some(String::from("Brak połączenia z telefonem."));
        }
    }

    fn cached_route(&self, callsign: &str) -> Option<&str> {
        self.routes_cache.iter().find(|(c, _)| c == callsign).map(|(_, r)| r.as_str())
    }

    fn remember_route(&mut self, callsign: &str, route: &str) {
        if callsign.is_empty() || route.is_empty() {
            return;
        }
        if let Some((_, existing)) = self.routes_cache.iter_mut().find(|(c, _)| c == callsign) {
            existing.clear();
            existing.push_str(route);
            return;
        }
        if self.routes_cache.len() >= 48 {
            self.routes_cache.remove(0);
        }
        self.routes_cache.push((String::from(callsign), String::from(route)));
    }

    fn open_detail(&mut self, idx: usize, ctx: &mut dyn Platform) {
        let Some(a) = self.aircraft.get(idx) else { return };
        let key = Self::aircraft_key(a);
        self.selected_key = Some(key.clone());
        let mut route_requested = false;
        if a.route.is_empty() && !a.callsign.is_empty() {
            route_requested = ctx.send(ToPhone::FlightRoute { callsign: &a.callsign });
        }
        self.view = View::Detail { key, route_requested };
    }

    fn hit_aircraft(&self, tx: i32, ty: i32) -> Option<usize> {
        let my = ty - MAP_Y;
        if my < 0 || my >= MAP_H as i32 {
            return None;
        }
        let mut best: Option<(usize, i32)> = None;
        for (i, a) in self.aircraft.iter().enumerate() {
            let dx = tx - a.x as i32;
            let dy = my - a.y as i32;
            let d2 = dx * dx + dy * dy;
            // Generous 18 px touch radius around each plane icon.
            if d2 <= 18 * 18 && best.is_none_or(|(_, bd)| d2 < bd) {
                best = Some((i, d2));
            }
        }
        best.map(|(i, _)| i)
    }

    // --- Rendering ---------------------------------------------------------

    fn render_map(&self, fb: &mut DisplayBuffer) {
        let title = if self.aircraft.is_empty() {
            String::from("< Radar")
        } else {
            format!("< Radar ({})", self.aircraft.len())
        };
        widgets::header(fb, &title);

        // 1. Basemap 1-bit monochrome layer (rivers, roads, borders).
        if let Some(bits) = &self.map_bits {
            if bits.len() == MAP_BYTES {
                for y in 0..MAP_H {
                    let row = y * (MAP_W / 8);
                    let dy = (MAP_Y + y as i32) as u32;
                    for bx in 0..(MAP_W / 8) {
                        let byte = bits[row + bx];
                        if byte == 0 {
                            continue;
                        }
                        let base_x = (bx * 8) as i32;
                        for bit in 0..8 {
                            if (byte & (0x80 >> bit)) != 0 {
                                let _ = Pixel(Point::new(base_x + bit, dy as i32), INK).draw(fb);
                            }
                        }
                    }
                }
            }
        }

        let cx = (MAP_W / 2) as i32;
        let cy = MAP_Y + (MAP_H / 2) as i32;

        // 2. Subtle dotted radar range ring (~78% of half-height = 56 px).
        let ring_r = 56i32;
        for &(s, c) in &SIN_COS_15 {
            // Two dots per 15 deg sector -> clean dashed ring.
            let x1 = cx + (ring_r * s) / 256;
            let y1 = cy - (ring_r * c) / 256;
            set_px_clipped(fb, x1, y1, INK);
        }
        // Subtle inner ring (half radius) when no basemap yet so radar still feels alive.
        if self.map_bits.is_none() {
            for &(s, c) in &SIN_COS_15 {
                let x2 = cx + ((ring_r / 2) * s) / 256;
                let y2 = cy - ((ring_r / 2) * c) / 256;
                set_px_clipped(fb, x2, y2, INK);
            }
        }

        // 3. User position crosshair at center with white halo.
        let _ = Circle::with_center(Point::new(cx, cy), 9)
            .into_styled(PrimitiveStyle::with_fill(PAPER))
            .draw(fb);
        let _ = Circle::with_center(Point::new(cx, cy), 7)
            .into_styled(PrimitiveStyle::with_stroke(INK, 1))
            .draw(fb);
        let _ = Line::new(Point::new(cx - 5, cy), Point::new(cx + 5, cy))
            .into_styled(PrimitiveStyle::with_stroke(INK, 1))
            .draw(fb);
        let _ = Line::new(Point::new(cx, cy - 5), Point::new(cx, cy + 5))
            .into_styled(PrimitiveStyle::with_stroke(INK, 1))
            .draw(fb);

        // 4. Compass 'N' chip (top-center) and scale chip (top-right).
        draw_pill(fb, cx - 5, MAP_Y + 2, 11, 12, false);
        text::draw_line(fb, Face::Small, "N", Point::new(cx - 3, MAP_Y + 3));

        let scale = format!("{}km", self.radius_km.max(1));
        let sw = text::width(Face::Small, &scale);
        let sx = WIDTH as i32 - sw - 8;
        draw_pill(fb, sx, MAP_Y + 2, sw + 6, 12, true);
        text::draw_line(fb, Face::Small, &scale, Point::new(sx + 3, MAP_Y + 3));

        // 5. Aircraft icons + non-overlapping callsign tags.
        let sel_idx = self.selected_index();
        let has_strip = sel_idx.is_some();
        let strip_y = MAP_Y + MAP_H as i32 - 15;

        // Track occupied label rectangles so tags never overlap each other or center/header pills.
        let mut occupied: Vec<(i32, i32, i32, i32)> = vec![
            (cx - 8, MAP_Y, cx + 8, MAP_Y + 15),           // N chip
            (sx - 2, MAP_Y, WIDTH as i32, MAP_Y + 15),     // scale chip
            (cx - 7, cy - 7, cx + 7, cy + 7),              // user crosshair
        ];
        if has_strip {
            occupied.push((0, strip_y - 2, WIDTH as i32, MAP_Y + MAP_H as i32));
        }

        // First draw all plane icons (so selected plane draws on top last).
        for (i, a) in self.aircraft.iter().enumerate() {
            if Some(i) == sel_idx {
                continue;
            }
            let px = (a.x as i32).clamp(4, MAP_W as i32 - 5);
            let py = MAP_Y + (a.y as i32).clamp(4, MAP_H as i32 - 5);
            draw_plane(fb, px, py, a.track);
            occupied.push((px - 6, py - 6, px + 6, py + 6));
        }

        // Selected plane drawn on top with crisp corner brackets.
        if let Some(i) = sel_idx {
            let a = &self.aircraft[i];
            let px = (a.x as i32).clamp(6, MAP_W as i32 - 7);
            let py = MAP_Y + (a.y as i32).clamp(6, MAP_H as i32 - 7);
            draw_selection_brackets(fb, px, py, 9);
            draw_plane(fb, px, py, a.track);
            occupied.push((px - 10, py - 10, px + 10, py + 10));
        }

        // Draw up to 5 compact callsign tags for nearest aircraft where space allows.
        let mut labels_drawn = 0usize;
        for (i, a) in self.aircraft.iter().enumerate() {
            if labels_drawn >= 5 && Some(i) != sel_idx {
                continue;
            }
            let tag = short_tag(a);
            if tag.is_empty() {
                continue;
            }
            let tw = text::width(Face::Small, &tag) + 4;
            let th = 11;
            let px = (a.x as i32).clamp(4, MAP_W as i32 - 5);
            let py = MAP_Y + (a.y as i32).clamp(4, MAP_H as i32 - 5);
            // Try right, left, below, above.
            let candidates = [
                (px + 8, py - 5),
                (px - 8 - tw, py - 5),
                (px - tw / 2, py + 8),
                (px - tw / 2, py - 8 - th),
            ];
            for (lx, ly) in candidates {
                if lx < 1 || lx + tw >= MAP_W as i32 || ly < MAP_Y + 1 || ly + th >= MAP_Y + MAP_H as i32 - 1 {
                    continue;
                }
                let rect = (lx, ly, lx + tw, ly + th);
                if !occupied.iter().any(|&o| overlaps(rect, o)) {
                    draw_pill(fb, lx, ly, tw, th, Some(i) == sel_idx);
                    text::draw_line(fb, Face::Small, &tag, Point::new(lx + 2, ly + 1));
                    occupied.push(rect);
                    labels_drawn += 1;
                    break;
                }
            }
        }

        // 6. Selected plane 1-line summary strip OR loading/error/empty banner.
        if let Some(i) = sel_idx {
            let a = &self.aircraft[i];
            let _ = Rectangle::new(Point::new(0, strip_y), Size::new(WIDTH, 15))
                .into_styled(PrimitiveStyle::with_fill(PAPER))
                .draw(fb);
            let _ = Line::new(Point::new(0, strip_y), Point::new(WIDTH as i32 - 1, strip_y))
                .into_styled(PrimitiveStyle::with_stroke(INK, 1))
                .draw(fb);
            let info = format_strip(a);
            let fit = text::fit(Face::Small, &info, WIDTH as i32 - 8);
            text::draw_line(fb, Face::Small, &fit, Point::new(4, strip_y + 3));
        } else if let Some(err) = &self.error {
            let lines = text::wrap(Face::Small, err, 164);
            let bh = (lines.len().min(3) as i32) * 12 + 10;
            let by = cy - bh / 2;
            draw_pill(fb, 14, by, 172, bh, true);
            for (li, l) in lines.iter().take(3).enumerate() {
                text::draw_centered(fb, Face::Small, l, by + 5 + li as i32 * 12, WIDTH as i32);
            }
        } else if self.waiting && self.aircraft.is_empty() {
            draw_pill(fb, 40, cy - 11, 120, 22, true);
            text::draw_centered(fb, Face::Body, "Szukam lotów…", cy - 6, WIDTH as i32);
        } else if self.aircraft.is_empty() {
            draw_pill(fb, 18, strip_y - 2, 164, 15, true);
            text::draw_centered(fb, Face::Small, "Brak lotów (zmień Zoom)", strip_y + 1, WIDTH as i32);
        }

        // Bottom separator + 3 action buttons.
        let _ = Line::new(Point::new(0, Bar::NORMAL.top - 1), Point::new(WIDTH as i32 - 1, Bar::NORMAL.top - 1))
            .into_styled(PrimitiveStyle::with_stroke(INK, 1))
            .draw(fb);
        Bar::NORMAL.draw(fb, &["Zoom", "Lista", "Odśw."]);
    }

    fn list_items(&self) -> Vec<MenuItem> {
        self.aircraft
            .iter()
            .map(|a| {
                let name = display_name(a);
                let dist = format_dist(a.dist_km10);
                let title = format!("{name}  {dist}");
                let mut parts: Vec<String> = Vec::new();
                if !a.ac_type.is_empty() {
                    parts.push(a.ac_type.clone());
                }
                parts.push(format_alt_short(a.alt_ft));
                if a.gs_kt > 0 {
                    parts.push(format!("{}kt", a.gs_kt));
                }
                if !a.route.is_empty() {
                    parts.push(a.route.clone());
                }
                MenuItem { title, detail: parts.join(" ") }
            })
            .collect()
    }

    fn render_list(&self, fb: &mut DisplayBuffer, m: &ListMenu) {
        let title = format!("< Loty ({})", self.aircraft.len());
        if self.aircraft.is_empty() {
            widgets::header(fb, &title);
            text::draw_centered(fb, Face::Body, "Brak samolotów", 82, WIDTH as i32);
            text::draw_centered(fb, Face::Small, "Wróć do mapy i zmień Zoom", 104, WIDTH as i32);
            Bar::NORMAL.draw(fb, &["Mapa"]);
            return;
        }
        let items = self.list_items();
        m.render(fb, &title, "", &items);
    }

    fn render_detail(&self, fb: &mut DisplayBuffer, key: &str, route_requested: bool) {
        let Some(a) = self.aircraft.iter().find(|x| Self::aircraft_key(x) == key) else {
            widgets::header(fb, "< Lot");
            text::draw_centered(fb, Face::Body, "Samolot zniknął z radaru", 84, WIDTH as i32);
            Bar::NORMAL.draw(fb, &["Mapa"]);
            return;
        };

        widgets::header(fb, &format!("< {}", display_name(a)));
        let mut y = HEADER_H as i32 + 6;

        // Route banner (big bold when known).
        if !a.route.is_empty() {
            let nice = a.route.replace('-', " -> ");
            text::draw_centered(fb, Face::Large, &nice, y, WIDTH as i32);
            y += 24;
        } else if route_requested {
            text::draw_centered(fb, Face::Small, "Szukam trasy…", y + 4, WIDTH as i32);
            y += 18;
        }

        // Aircraft model + registration.
        let model = match (a.ac_type.is_empty(), a.desc.is_empty()) {
            (false, false) => format!("{} - {}", a.ac_type, a.desc),
            (false, true) => a.ac_type.clone(),
            (true, false) => a.desc.clone(),
            (true, true) => String::from("Nieznany typ"),
        };
        let mlines = text::wrap(Face::Body, &model, WIDTH as i32 - 12);
        for l in mlines.iter().take(2) {
            text::draw_line(fb, Face::Body, l, Point::new(6, y));
            y += 15;
        }
        if !a.reg.is_empty() && a.reg != a.callsign {
            text::draw_line(fb, Face::Small, &format!("Rej: {}", a.reg), Point::new(6, y));
            y += 14;
        }

        y += 3;
        let _ = Line::new(Point::new(6, y), Point::new(WIDTH as i32 - 7, y))
            .into_styled(PrimitiveStyle::with_stroke(INK, 1))
            .draw(fb);
        y += 6;

        // Altitude + vertical trend.
        let alt_line = if a.alt_ft < 0 {
            String::from("Wys: na ziemi")
        } else {
            let km10 = (a.alt_ft as i64 * 3048 + 500_000) / 1_000_000;
            let vr = if a.vrate_fpm >= 150 {
                format!(" ^ +{}", a.vrate_fpm)
            } else if a.vrate_fpm <= -150 {
                format!(" v {}", a.vrate_fpm)
            } else {
                String::new()
            };
            format!("Wys: {} ft ({}.{} km){}", a.alt_ft, km10 / 10, km10 % 10, vr)
        };
        text::draw_line(fb, Face::Small, &text::fit(Face::Small, &alt_line, WIDTH as i32 - 12), Point::new(6, y));
        y += 15;

        // Speed.
        let kmh = ((a.gs_kt as u32) * 1852 + 500) / 1000;
        let spd_line = format!("Pręd: {} kt ({} km/h)", a.gs_kt, kmh);
        text::draw_line(fb, Face::Small, &spd_line, Point::new(6, y));
        y += 15;

        // Heading & distance/bearing.
        let hd_line = format!(
            "Kurs: {} deg {}  |  {} {}",
            a.track,
            compass_dir(a.track),
            format_dist(a.dist_km10),
            compass_dir(a.bearing)
        );
        text::draw_line(fb, Face::Small, &text::fit(Face::Small, &hd_line, WIDTH as i32 - 12), Point::new(6, y));

        Bar::NORMAL.draw(fb, &["Odśwież", "Mapa"]);
    }
}

impl App for RadarApp {
    fn id(&self) -> AppId {
        AppId::FlightRadar
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        self.request_watch(ctx);
    }

    fn on_unmount(&mut self, ctx: &mut dyn Platform) {
        ctx.send(ToPhone::FlightWatch { zoom: 0, on: false });
    }

    fn back_zone(&self) -> bool {
        // On Map view, taps on the left third select planes on the map instead of going back
        // (header tap `< Radar` and PWR double-click still leave cleanly).
        !matches!(self.view, View::Map)
    }

    fn button_row_top(&self) -> Option<i32> {
        match self.view {
            View::Map | View::Detail { .. } => Some(Bar::NORMAL.hit_top()),
            View::List(_) if self.aircraft.is_empty() => Some(Bar::NORMAL.hit_top()),
            View::List(_) => None,
        }
    }

    fn coalesce_navigation(&self) -> bool {
        matches!(self.view, View::List(_))
    }

    fn phone(&mut self, msg: &FromPhone, _ctx: &mut dyn Platform) -> Option<RedrawScope> {
        let FromPhone::Flight(line) = msg else { return None };
        match line {
            FlightLine::Map { zoom, radius_km, rle_b64 } => {
                if *zoom != self.zoom() {
                    return None;
                }
                if let Some(bits) = decode_rle_b64(rle_b64) {
                    self.map_zoom = *zoom;
                    self.radius_km = *radius_km;
                    self.map_bits = Some(bits);
                    self.error = None;
                    return Some(RedrawScope::Partial);
                }
                None
            }
            FlightLine::List { zoom, radius_km, place, aircraft } => {
                if *zoom != self.zoom() {
                    return None;
                }
                self.radius_km = *radius_km;
                self.place = place.clone();
                self.waiting = false;
                self.error = None;

                // Merge any cached routes into the fresh aircraft snapshot.
                let mut merged = aircraft.clone();
                for a in &mut merged {
                    if !a.route.is_empty() {
                        self.remember_route(&a.callsign, &a.route);
                    } else if let Some(r) = self.cached_route(&a.callsign) {
                        a.route = String::from(r);
                    }
                }
                // Keep list sorted nearest-first.
                merged.sort_by_key(|a| a.dist_km10);
                self.aircraft = merged;
                if let View::List(ref mut m) = self.view {
                    m.set_len(self.aircraft.len());
                }

                if let Some(ref k) = self.selected_key {
                    if !self.aircraft.iter().any(|a| Self::aircraft_key(a) == *k) {
                        self.selected_key = None;
                    }
                }
                Some(RedrawScope::Partial)
            }
            FlightLine::Route { callsign, route } => {
                self.remember_route(callsign, route);
                let mut changed = false;
                for a in &mut self.aircraft {
                    if a.callsign == *callsign && a.route != *route {
                        a.route = route.clone();
                        changed = true;
                    }
                }
                changed.then_some(RedrawScope::Partial)
            }
            FlightLine::Error(msg) => {
                self.waiting = false;
                self.error = Some(msg.clone());
                Some(RedrawScope::Partial)
            }
        }
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        match &mut self.view {
            View::Map => {
                if *event == SystemEvent::Back {
                    return AppAction::SwitchApp(AppId::Launcher);
                }
                match *event {
                    SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => {
                        if self.aircraft.is_empty() {
                            self.zoom_idx = (self.zoom_idx + 1) % ZOOMS.len();
                            self.map_bits = None;
                            self.request_watch(ctx);
                            return AppAction::REDRAW;
                        }
                        let next = match self.selected_index() {
                            None => 0,
                            Some(i) => (i + 1) % self.aircraft.len(),
                        };
                        self.selected_key = Some(Self::aircraft_key(&self.aircraft[next]));
                        AppAction::REDRAW
                    }
                    SystemEvent::ButtonPress { button: Button::Power, long_press: false } => {
                        if let Some(idx) = self.selected_index() {
                            self.open_detail(idx, ctx);
                        } else {
                            self.request_watch(ctx);
                        }
                        AppAction::REDRAW
                    }
                    SystemEvent::TouchTap { x, y } => {
                        // Generous hit target under `< Radar` (the 24 px header bar is only 3.3 mm
                        // tall next to the bezel, so thumb taps often land at y=24..50).
                        if x < 80 && y < 52 {
                            return AppAction::SwitchApp(AppId::Launcher);
                        }
                        if let Some(btn) = Bar::NORMAL.hit(x, y, 3) {
                            match btn {
                                0 => {
                                    // Zoom cycle
                                    self.zoom_idx = (self.zoom_idx + 1) % ZOOMS.len();
                                    self.map_bits = None;
                                    self.selected_key = None;
                                    self.request_watch(ctx);
                                }
                                1 => {
                                    // Nearest-flights list (4 rows/page, 42 px tall)
                                    self.view = View::List(ListMenu::new(self.aircraft.len(), 42, true));
                                }
                                _ => {
                                    // Manual refresh
                                    self.request_watch(ctx);
                                }
                            }
                            return AppAction::REDRAW;
                        }
                        // Tapping the selected plane's bottom summary strip opens its detail card.
                        if let Some(idx) = self.selected_index() {
                            if (y as i32) >= MAP_Y + MAP_H as i32 - 16 {
                                self.open_detail(idx, ctx);
                                return AppAction::REDRAW;
                            }
                        }
                        // Tapping near a plane on the map: first tap selects, second tap opens detail!
                        if let Some(idx) = self.hit_aircraft(x as i32, y as i32) {
                            let tapped_key = Self::aircraft_key(&self.aircraft[idx]);
                            if self.selected_key.as_deref() == Some(tapped_key.as_str()) {
                                self.open_detail(idx, ctx);
                            } else {
                                self.selected_key = Some(tapped_key);
                            }
                            return AppAction::REDRAW;
                        }
                        // Tap on empty map deselects the bottom strip; empty left-third leaves like other apps.
                        if self.selected_key.is_some() {
                            self.selected_key = None;
                            return AppAction::REDRAW;
                        }
                        if x < (WIDTH / 3) as u16 {
                            return AppAction::SwitchApp(AppId::Launcher);
                        }
                        AppAction::None
                    }
                    _ => AppAction::None,
                }
            }
            View::List(m) => {
                if self.aircraft.is_empty() {
                    if *event == SystemEvent::Back
                        || matches!(*event, SystemEvent::ButtonPress { long_press: false, .. })
                        || Bar::NORMAL.hit_event(event, 1).is_some()
                    {
                        self.view = View::Map;
                        return AppAction::REDRAW;
                    }
                    return AppAction::None;
                }
                match m.handle(event) {
                    MenuAction::Nav(act) => act,
                    MenuAction::Back => {
                        self.view = View::Map;
                        AppAction::REDRAW
                    }
                    MenuAction::Select(i) => {
                        self.open_detail(i, ctx);
                        AppAction::REDRAW
                    }
                }
            }
            View::Detail { .. } => {
                if *event == SystemEvent::Back {
                    self.view = View::Map;
                    return AppAction::REDRAW;
                }
                if let Some(btn) = Bar::NORMAL.hit_event(event, 2) {
                    if btn == 0 {
                        self.request_watch(ctx);
                    } else {
                        self.view = View::Map;
                    }
                    return AppAction::REDRAW;
                }
                match *event {
                    SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => {
                        self.request_watch(ctx);
                        AppAction::REDRAW
                    }
                    SystemEvent::ButtonPress { button: Button::Power, long_press: false } => {
                        self.view = View::Map;
                        AppAction::REDRAW
                    }
                    _ => AppAction::None,
                }
            }
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        match &self.view {
            View::Map => self.render_map(fb),
            View::List(m) => self.render_list(fb, m),
            View::Detail { key, route_requested } => self.render_detail(fb, key, *route_requested),
        }
    }
}

// --- Map & aircraft drawing helpers ----------------------------------------

fn set_px_clipped(fb: &mut DisplayBuffer, x: i32, y: i32, color: BinaryColor) {
    if x >= 0 && x < MAP_W as i32 && y >= MAP_Y && y < MAP_Y + MAP_H as i32 {
        let _ = Pixel(Point::new(x, y), color).draw(fb);
    }
}

fn draw_pill(fb: &mut DisplayBuffer, x: i32, y: i32, w: i32, h: i32, border: bool) {
    let r = Rectangle::new(Point::new(x, y), Size::new(w.max(1) as u32, h.max(1) as u32));
    let _ = r.into_styled(PrimitiveStyle::with_fill(PAPER)).draw(fb);
    if border {
        let _ = r.into_styled(PrimitiveStyle::with_stroke(INK, 1)).draw(fb);
    }
}

fn overlaps(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> bool {
    a.0 < b.2 && a.2 > b.0 && a.1 < b.3 && a.3 > b.1
}

/// Draws a crisp rotated airplane silhouette at `(cx, cy)` pointing along `track`
/// degrees (0 = North/up, 90 = East/right), with a 1px white halo underneath so
/// it stays legible over rivers and highways.
fn draw_plane(fb: &mut DisplayBuffer, cx: i32, cy: i32, track: u16) {
    let idx = (((track as usize) + 7) / 15) % 24;
    let (s, c) = SIN_COS_15[idx];
    // Local coords: `fwd` along heading, `right` perpendicular clockwise.
    let rot = |fwd: i32, right: i32| -> Point {
        let dx = (fwd * s + right * c + if fwd * s + right * c >= 0 { 128 } else { -128 }) / 256;
        let dy = (-fwd * c + right * s + if -fwd * c + right * s >= 0 { 128 } else { -128 }) / 256;
        Point::new(cx + dx, cy + dy)
    };

    let nose = rot(6, 0);
    let tail = rot(-5, 0);
    let wing_l = rot(-1, -6);
    let wing_r = rot(-1, 6);
    let wing_c = rot(2, 0);
    let tail_l = rot(-5, -3);
    let tail_r = rot(-5, 3);

    let segments = [(nose, tail), (wing_l, wing_c), (wing_r, wing_c), (tail_l, tail_r)];

    // Pass 1: white halo (3px stroke).
    let halo = PrimitiveStyle::with_stroke(PAPER, 4);
    for (a, b) in segments {
        let _ = Line::new(a, b).into_styled(halo).draw(fb);
    }
    // Pass 2: crisp solid black aircraft (2px fuselage & wings, 1px tailplane).
    let bold = PrimitiveStyle::with_stroke(INK, 2);
    let thin = PrimitiveStyle::with_stroke(INK, 1);
    let _ = Line::new(nose, tail).into_styled(bold).draw(fb);
    let _ = Line::new(wing_l, wing_c).into_styled(bold).draw(fb);
    let _ = Line::new(wing_r, wing_c).into_styled(bold).draw(fb);
    let _ = Line::new(tail_l, tail_r).into_styled(thin).draw(fb);
}

fn draw_selection_brackets(fb: &mut DisplayBuffer, cx: i32, cy: i32, r: i32) {
    let st = PrimitiveStyle::with_stroke(INK, 1);
    let len = 4;
    for (sx, sy) in [(-1, -1), (1, -1), (-1, 1), (1, 1)] {
        let x0 = cx + sx * r;
        let y0 = cy + sy * r;
        let _ = Line::new(Point::new(x0, y0), Point::new(x0 - sx * len, y0)).into_styled(st).draw(fb);
        let _ = Line::new(Point::new(x0, y0), Point::new(x0, y0 - sy * len)).into_styled(st).draw(fb);
    }
}

fn display_name(a: &Aircraft) -> &str {
    if !a.callsign.is_empty() {
        &a.callsign
    } else if !a.reg.is_empty() {
        &a.reg
    } else {
        "?"
    }
}

fn short_tag(a: &Aircraft) -> String {
    let n = display_name(a);
    n.chars().take(7).collect()
}

fn format_alt_short(alt_ft: i32) -> String {
    if alt_ft < 0 {
        String::from("GND")
    } else if alt_ft >= 10_000 {
        format!("FL{}", (alt_ft + 50) / 100)
    } else {
        format!("{alt_ft}ft")
    }
}

fn format_dist(dist_km10: u16) -> String {
    if dist_km10 >= 100 {
        format!("{}km", (dist_km10 + 5) / 10)
    } else {
        format!("{}.{}km", dist_km10 / 10, dist_km10 % 10)
    }
}

fn format_strip(a: &Aircraft) -> String {
    let mut parts: Vec<String> = vec![String::from(display_name(a))];
    if !a.ac_type.is_empty() {
        parts.push(a.ac_type.clone());
    }
    parts.push(format_alt_short(a.alt_ft));
    if !a.route.is_empty() {
        parts.push(a.route.clone());
    } else {
        parts.push(format_dist(a.dist_km10));
    }
    parts.join(" ")
}

fn compass_dir(deg: u16) -> &'static str {
    const DIRS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    DIRS[(((deg as usize) + 22) / 45) % 8]
}

/// Decodes a Base64-encoded PackBits-RLE 1-bit basemap (`MAP_BYTES = 3600` bytes).
/// RLE format:
/// - `b <= 127`: copy next `b + 1` literal bytes
/// - `b >= 128`: repeat next byte `b - 125` times (`3..=130`)
pub fn decode_rle_b64(b64: &str) -> Option<Vec<u8>> {
    let rle = decode_b64(b64)?;
    let mut out = Vec::with_capacity(MAP_BYTES);
    let mut i = 0;
    while i < rle.len() && out.len() < MAP_BYTES {
        let ctrl = rle[i];
        i += 1;
        if ctrl <= 127 {
            let len = ctrl as usize + 1;
            if i + len > rle.len() {
                return None;
            }
            let take = len.min(MAP_BYTES - out.len());
            out.extend_from_slice(&rle[i..i + take]);
            i += len;
        } else {
            if i >= rle.len() {
                return None;
            }
            let count = (ctrl as usize - 125).min(MAP_BYTES - out.len());
            let val = rle[i];
            i += 1;
            out.resize(out.len() + count, val);
        }
    }
    (out.len() == MAP_BYTES).then_some(out)
}

fn b64_val(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_b64(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for &b in bytes {
        if b == b'=' || b == b' ' || b == b'\r' || b == b'\n' {
            continue;
        }
        let v = b64_val(b)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;

    fn sample_aircraft() -> Vec<Aircraft> {
        vec![
            Aircraft {
                callsign: "LOT281".into(),
                reg: "SP-LWA".into(),
                ac_type: "B738".into(),
                desc: "BOEING 737-800".into(),
                route: "WAW-LHR".into(),
                x: 112,
                y: 58,
                track: 285,
                alt_ft: 24500,
                gs_kt: 432,
                vrate_fpm: 1400,
                dist_km10: 64,
                bearing: 315,
            },
            Aircraft {
                callsign: "RYR42K".into(),
                reg: "EI-DVM".into(),
                ac_type: "B738".into(),
                desc: "BOEING 737-800".into(),
                route: "".into(),
                x: 52,
                y: 92,
                track: 45,
                alt_ft: 36000,
                gs_kt: 455,
                vrate_fpm: 0,
                dist_km10: 118,
                bearing: 230,
            },
            Aircraft {
                callsign: "SPKWH".into(),
                reg: "SP-KWH".into(),
                ac_type: "DV20".into(),
                desc: "DIAMOND DA-20".into(),
                route: "".into(),
                x: 148,
                y: 108,
                track: 165,
                alt_ft: 1400,
                gs_kt: 96,
                vrate_fpm: -500,
                dist_km10: 152,
                bearing: 130,
            },
        ]
    }

    fn encode_rle_b64(raw: &[u8]) -> String {
        let mut rle = Vec::new();
        let mut i = 0;
        while i < raw.len() {
            let mut run = 1;
            while i + run < raw.len() && raw[i + run] == raw[i] && run < 130 {
                run += 1;
            }
            if run >= 3 {
                rle.push((125 + run) as u8);
                rle.push(raw[i]);
                i += run;
            } else {
                let start = i;
                while i < raw.len() && i - start < 128 {
                    let mut r2 = 1;
                    while i + r2 < raw.len() && raw[i + r2] == raw[i] && r2 < 3 {
                        r2 += 1;
                    }
                    if r2 >= 3 {
                        break;
                    }
                    i += 1;
                }
                rle.push((i - start - 1) as u8);
                rle.extend_from_slice(&raw[start..i]);
            }
        }
        const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        let mut idx = 0;
        while idx < rle.len() {
            let b0 = rle[idx] as u32;
            let b1 = if idx + 1 < rle.len() { rle[idx + 1] as u32 } else { 0 };
            let b2 = if idx + 2 < rle.len() { rle[idx + 2] as u32 } else { 0 };
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(ALPHA[((n >> 18) & 63) as usize] as char);
            out.push(ALPHA[((n >> 12) & 63) as usize] as char);
            out.push(if idx + 1 < rle.len() { ALPHA[((n >> 6) & 63) as usize] as char } else { '=' });
            out.push(if idx + 2 < rle.len() { ALPHA[(n & 63) as usize] as char } else { '=' });
            idx += 3;
        }
        out
    }

    #[test]
    fn rle_b64_roundtrips_full_map() {
        let mut raw = vec![0u8; MAP_BYTES];
        for (i, b) in raw.iter_mut().enumerate() {
            if i % 25 == 12 {
                *b = 0b1010_0101;
            } else if i > 1000 && i < 1100 {
                *b = 0xFF;
            }
        }
        let encoded = encode_rle_b64(&raw);
        assert!(encoded.len() < 1000, "compact RLE expected, got {}", encoded.len());
        let decoded = decode_rle_b64(&encoded).unwrap();
        assert_eq!(decoded, raw);
    }

    #[test]
    fn watch_lifecycle_map_list_and_detail_flow() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..MemoryPlatform::on_day(10) };
        let mut app = RadarApp::new();
        app.on_mount(&mut p);
        assert_eq!(p.chat_out.as_ref().unwrap().last().map(|s| s.as_str()), Some("FW\t10\t1"));

        // Receive map + live aircraft.
        let b64 = encode_rle_b64(&vec![0u8; MAP_BYTES]);
        assert_eq!(
            app.phone(&FromPhone::Flight(FlightLine::Map { zoom: 10, radius_km: 12, rle_b64: b64 }), &mut p),
            Some(RedrawScope::Partial)
        );
        assert_eq!(
            app.phone(
                &FromPhone::Flight(FlightLine::List {
                    zoom: 10,
                    radius_km: 12,
                    place: "Warszawa".into(),
                    aircraft: sample_aircraft(),
                }),
                &mut p
            ),
            Some(RedrawScope::Partial)
        );
        assert_eq!(app.aircraft.len(), 3);

        // Tap near RYR42K (on the left third — back_zone is false in Map view!).
        assert!(!app.back_zone());
        assert_eq!(app.handle_event(&SystemEvent::TouchTap { x: 54, y: (MAP_Y + 90) as u16 }, &mut p), AppAction::REDRAW);
        assert_eq!(app.selected_key.as_deref(), Some("RYR42K"));

        // Second tap on same plane opens Detail and requests its route via FR!
        assert_eq!(app.handle_event(&SystemEvent::TouchTap { x: 52, y: (MAP_Y + 92) as u16 }, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::Detail { .. }));
        assert_eq!(p.chat_out.as_ref().unwrap().last().map(|s| s.as_str()), Some("FR\tRYR42K"));

        // Receive async route reply FT -> updates aircraft & redraws!
        assert_eq!(
            app.phone(&FromPhone::Flight(FlightLine::Route { callsign: "RYR42K".into(), route: "WMI-STN".into() }), &mut p),
            Some(RedrawScope::Partial)
        );
        assert_eq!(app.aircraft.iter().find(|a| a.callsign == "RYR42K").unwrap().route, "WMI-STN");
        app.render(&mut DisplayBuffer::new());

        // Tap "Mapa" button -> back to Map view.
        assert_eq!(app.handle_event(&SystemEvent::TouchTap { x: 150, y: 180 }, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::Map));

        // Tap "Lista" -> renders list, opens LOT281, then Back -> Map.
        assert_eq!(app.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::List(_)));
        app.render(&mut DisplayBuffer::new());
        assert_eq!(app.handle_event(&SystemEvent::Back, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::Map));

        // Tap "Zoom" -> cycles zoom 10 -> 9 and sends FW\t9\t1.
        assert_eq!(app.handle_event(&SystemEvent::TouchTap { x: 30, y: 180 }, &mut p), AppAction::REDRAW);
        assert_eq!(p.chat_out.as_ref().unwrap().last().map(|s| s.as_str()), Some("FW\t9\t1"));

        // Unmount stops polling cleanly!
        app.on_unmount(&mut p);
        assert_eq!(p.chat_out.as_ref().unwrap().last().map(|s| s.as_str()), Some("FW\t0\t0"));
    }

    #[test]
    #[ignore]
    fn dump_preview_frames() {
        let mut out = Vec::new();
        let mut push = |app: &dyn App| {
            let mut fb = DisplayBuffer::new();
            app.render(&mut fb);
            out.extend_from_slice(fb.as_bytes());
        };
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..MemoryPlatform::on_day(10) };

        // 1. Updated 3x3 Launcher (with Radar in slot 0 & refresh icon in header)
        let launcher = crate::launcher::Launcher::new();
        push(&launcher);

        // 2. Radar Map with real Warsaw ArcGIS map (if /tmp/warsaw_rle_b64.txt exists) + sample flights
        let mut radar = RadarApp::new();
        radar.on_mount(&mut p);
        if let Ok(b64) = std::fs::read_to_string("/tmp/warsaw_rle_b64.txt") {
            radar.phone(
                &FromPhone::Flight(FlightLine::Map { zoom: 10, radius_km: 12, rle_b64: b64.trim().into() }),
                &mut p,
            );
        }
        radar.phone(
            &FromPhone::Flight(FlightLine::List {
                zoom: 10,
                radius_km: 12,
                place: "Warszawa".into(),
                aircraft: sample_aircraft(),
            }),
            &mut p,
        );
        push(&radar);

        // 3. Radar Map with LOT281 selected (brackets + bottom telemetry strip)
        radar.selected_key = Some("LOT281".into());
        push(&radar);

        // 4. Nearest-flights List view
        radar.view = View::List(ListMenu::new(radar.aircraft.len(), 42, true));
        push(&radar);

        // 5. Flight Detail card (LOT281 WAW -> LHR)
        radar.view = View::Detail { key: "LOT281".into(), route_requested: false };
        push(&radar);

        // 6. Empty / Loading state
        let mut loading = RadarApp::new();
        loading.waiting = true;
        push(&loading);

        std::fs::write("/tmp/radar_preview.bin", &out).unwrap();
    }
}
