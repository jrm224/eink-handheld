//! Compiles data/{ru,de,it}_core.tsv into static Rust arrays
//! (`$OUT_DIR/deck.rs`: DECK_RU, DECK_DE, DECK_IT). A missing file yields an
//! empty deck so the firmware still builds while a deck is being authored.

use std::fmt::Write as _;
use std::{env, fs, path::Path, path::PathBuf};

fn deck(out: &mut String, name: &str, tsv: &Path) {
    println!("cargo:rerun-if-changed={}", tsv.display());
    writeln!(out, "pub static {name}: &[Card] = &[").unwrap();
    if let Ok(text) = fs::read_to_string(tsv) {
        for (n, line) in text.lines().enumerate().skip(1) {
            if line.trim().is_empty() {
                continue;
            }
            let f: Vec<&str> = line.split('\t').collect();
            assert!(f.len() >= 6, "{}:{}: expected at least 6 columns", tsv.display(), n + 1);
            let get = |i: usize| f.get(i).copied().unwrap_or("");
            let rank: u16 = get(0).parse().expect("rank");
            writeln!(
                out,
                "    Card {{ rank: {rank}, headword: {:?}, pos: {:?}, pl: {:?}, ru: {:?}, pl_ex: {:?}, note: {:?} }},",
                get(1), get(2), get(3), get(4), get(5), get(6)
            )
            .unwrap();
        }
    }
    out.push_str("];\n");
}

/// `data/grammar_<lang>.tsv` (tools/deck/build_grammar.py) → `pub static NAME: &[Topic]`.
fn grammar(out: &mut String, name: &str, tsv: &Path) {
    println!("cargo:rerun-if-changed={}", tsv.display());
    let text = fs::read_to_string(tsv).unwrap_or_default();
    writeln!(out, "pub static {name}: &[Topic] = &[").unwrap();
    let mut open = false;
    let (mut pages, mut items): (Vec<Vec<String>>, Vec<String>) = (Vec::new(), Vec::new());
    let mut head = (String::new(), String::new());
    let flush = |out: &mut String, head: &(String, String), pages: &Vec<Vec<String>>, items: &Vec<String>| {
        let pages: Vec<String> = pages.iter().map(|p| format!("&[{}]", p.iter().map(|l| format!("{l:?}")).collect::<Vec<_>>().join(", "))).collect();
        assert!(["A1", "A2", "B1", "B2"].contains(&head.1.as_str()), "{}: {:?} has unknown level {:?}", tsv.display(), head.0, head.1);
        writeln!(out, "    Topic {{ title: {:?}, level: Level::{}, rule: &[{}], items: &[{}] }},", head.0, head.1, pages.join(", "), items.join(", ")).unwrap();
    };
    for line in text.lines().filter(|l| !l.is_empty()) {
        let f: Vec<&str> = line.split('\t').collect();
        let get = |i: usize| f.get(i).copied().unwrap_or("");
        match get(0) {
            "T" => {
                if open {
                    flush(out, &head, &pages, &items);
                }
                (open, head, pages, items) = (true, (get(1).into(), get(2).into()), vec![Vec::new()], Vec::new());
            }
            "R" if f.len() == 1 => pages.push(Vec::new()),
            "R" => pages.last_mut().unwrap().push(get(1).into()),
            k @ ("C" | "F") => {
                let kind = match k { "C" => "Choice", _ => "Flip" };
                let extra: Vec<String> = get(3).split(';').filter(|s| !s.is_empty() && *s != "-").map(|s| format!("{s:?}")).collect();
                items.push(format!("GItem {{ kind: GKind::{kind}, prompt: {:?}, answer: {:?}, extra: &[{}], reason: {:?} }}", get(1), get(2), extra.join(", "), get(4)));
            }
            _ => {}
        }
    }
    if open {
        flush(out, &head, &pages, &items);
    }
    out.push_str("];\n");
}

fn main() {
    let data = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../data");
    println!("cargo:rerun-if-changed={}", data.display());
    let mut out = String::new();
    for (name, file) in [
        ("DECK_RU", "ru_core.tsv"),
        ("DECK_DE", "de_core.tsv"),
        ("DECK_IT", "it_core.tsv"),
        ("DECK_PL_2", "pl_scrabble_2.tsv"),
        ("DECK_PL_3", "pl_scrabble_3.tsv"),
        ("DECK_PL_7", "pl_scrabble_7.tsv"),
        ("DECK_PL_Z", "pl_scrabble_z.tsv"),
    ] {
        deck(&mut out, name, &data.join(file));
    }
    fs::write(PathBuf::from(env::var("OUT_DIR").unwrap()).join("deck.rs"), out).unwrap();
    let mut g = String::new();
    for (name, file) in [("GRAMMAR_RU", "grammar_ru.tsv"), ("GRAMMAR_DE", "grammar_de.tsv"), ("GRAMMAR_IT", "grammar_it.tsv")] {
        grammar(&mut g, name, &data.join(file));
    }
    fs::write(PathBuf::from(env::var("OUT_DIR").unwrap()).join("grammar.rs"), g).unwrap();
    poker(
        &[&data.join("poker_ranges.tsv"), &data.join("poker_hu_ranges.tsv")],
        &PathBuf::from(env::var("OUT_DIR").unwrap()).join("poker.rs"),
    );
    postflop(
        &[
            ("PF_STEPS", &data.join("poker_postflop.tsv")),
            ("PF_HU_STEPS", &data.join("poker_hu_postflop.tsv")),
        ],
        &PathBuf::from(env::var("OUT_DIR").unwrap()).join("postflop.rs"),
    );
}

/// `data/poker_ranges.tsv` + `data/poker_hu_ranges.tsv` → `pub static CHARTS: &[Chart]`, 169 cells packed 2 per byte (85 bytes/chart).
fn poker(tsvs: &[&Path], dst: &Path) {
    let mut out = String::from("pub static CHARTS: &[Chart] = &[\n");
    for &tsv in tsvs {
        println!("cargo:rerun-if-changed={}", tsv.display());
        if let Ok(text) = fs::read_to_string(tsv) {
            for (n, line) in text.lines().enumerate() {
                if line.trim().is_empty() || line.starts_with('#') {
                    continue;
                }
                let f: Vec<&str> = line.split('\t').collect();
                assert_eq!(f.len(), 3, "{}:{}: expected 3 columns", tsv.display(), n + 1);
                let cat = match f[0] {
                    "RFI" => "Category::Rfi",
                    "VS_RFI" => "Category::VsRfi",
                    "VS_3BET" => "Category::Vs3Bet",
                    "HU_RFI" | "HU_DEF" | "HU_LIMP" => "Category::HeadsUp",
                    other => panic!("{}:{}: unknown category {other:?}", tsv.display(), n + 1),
                };
                let bytes = f[2].as_bytes();
                assert_eq!(bytes.len(), 169, "{}:{}: expected 169 cells, got {}", tsv.display(), n + 1, bytes.len());
                let mut packed = [0u8; 85];
                for (i, &b) in bytes.iter().enumerate() {
                    let code: u8 = match b {
                        b'.' => 0,
                        b'D' => 1,
                        b'G' => 2,
                        b'B' => 3,
                        b'R' => 4,
                        _ => panic!("{}:{}: unknown cell {:?}", tsv.display(), n + 1, b as char),
                    };
                    if i % 2 == 0 {
                        packed[i / 2] |= code;
                    } else {
                        packed[i / 2] |= code << 4;
                    }
                }
                write!(out, "    Chart {{ cat: {cat}, name: {:?}, cells: [", f[1]).unwrap();
                for (i, b) in packed.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write!(out, "{b}").unwrap();
                }
                out.push_str("] },\n");
            }
        }
    }
    out.push_str("];\n");
    fs::write(dst, out).unwrap();
}

/// `data/poker_postflop.tsv` & `data/poker_hu_postflop.tsv` → `pub static PF_STEPS` / `PF_HU_STEPS`.
fn postflop(packs: &[(&str, &Path)], dst: &Path) {
    fn parse_card(tok: &str, where_: &str) -> u8 {
        let b = tok.as_bytes();
        assert_eq!(b.len(), 2, "{where_}: bad card {tok:?}");
        let r = b"AKQJT98765432".iter().position(|&c| c == b[0]).unwrap_or_else(|| panic!("{where_}: bad rank in {tok:?}"));
        let s = b"shdc".iter().position(|&c| c == b[1]).unwrap_or_else(|| panic!("{where_}: bad suit in {tok:?}"));
        (r * 4 + s) as u8
    }
    let mut out = String::new();
    for &(name, tsv) in packs {
        println!("cargo:rerun-if-changed={}", tsv.display());
        writeln!(out, "pub static {name}: &[PfStep] = &[").unwrap();
        if let Ok(text) = fs::read_to_string(tsv) {
            let mut prev: Option<(u16, [u8; 2], Vec<u8>)> = None;
            for (n, line) in text.lines().enumerate() {
                if line.trim().is_empty() || line.starts_with('#') || line.starts_with("hand_id\t") {
                    continue;
                }
                let where_ = format!("{}:{}", tsv.display(), n + 1);
                let f: Vec<&str> = line.split('\t').collect();
                assert_eq!(f.len(), 10, "{where_}: expected 10 columns, got {}", f.len());
                let hand_id: u16 = f[0].parse().unwrap_or_else(|_| panic!("{where_}: bad hand_id"));
                let board: Vec<u8> = f[3].split_whitespace().map(|t| parse_card(t, &where_)).collect();
                assert!((3..=5).contains(&board.len()), "{where_}: board must have 3..=5 cards");
                let hero_v: Vec<u8> = f[4].split_whitespace().map(|t| parse_card(t, &where_)).collect();
                assert_eq!(hero_v.len(), 2, "{where_}: hero must have 2 cards");
                let hero = [hero_v[0], hero_v[1]];
                let mut seen = [false; 52];
                for &c in board.iter().chain(hero.iter()) {
                    assert!(!seen[c as usize], "{where_}: duplicate card in board/hero");
                    seen[c as usize] = true;
                }
                if let Some((pid, phero, pboard)) = &prev {
                    if *pid == hand_id {
                        assert_eq!(*phero, hero, "{where_}: hero changed within hand {hand_id}");
                        assert!(board.len() == pboard.len() + 1 && &board[..pboard.len()] == pboard.as_slice(),
                            "{where_}: non-contiguous street in hand {hand_id}");
                    }
                }
                let opts: Vec<&str> = f[7].split(';').collect();
                assert_eq!(opts.len(), 3, "{where_}: expected 3 options");
                let gb = f[8].as_bytes();
                assert_eq!(gb.len(), 3, "{where_}: expected 3 grades");
                assert_eq!(gb.iter().filter(|&&c| c == b'B').count(), 1, "{where_}: need exactly one B grade");
                let grades: Vec<&str> = gb.iter().map(|&c| match c {
                    b'B' => "PfGrade::Best",
                    b'O' => "PfGrade::Ok",
                    b'L' => "PfGrade::Leak",
                    _ => panic!("{where_}: unknown grade {:?}", c as char),
                }).collect();
                writeln!(
                    out,
                    "    PfStep {{ hand_id: {hand_id}, title: {:?}, pot_eff: {:?}, board: &{board:?}, hero: {hero:?}, pre: {:?}, line: {:?}, opts: [{:?}, {:?}, {:?}], grades: [{}, {}, {}], why: {:?} }},",
                    f[1], f[2], f[5], f[6], opts[0], opts[1], opts[2], grades[0], grades[1], grades[2], f[9]
                ).unwrap();
                prev = Some((hand_id, hero, board));
            }
        }
        out.push_str("];\n");
    }
    fs::write(dst, out).unwrap();
}
