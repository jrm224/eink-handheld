# E-Ink Handheld (ESP32-S3) — Rust workspace

Firmware for the **Waveshare ESP32-S3-Touch-ePaper-1.54** handheld described in
the [PRD v5.1](https://docs.google.com/document/d/1dXwiqLCc9xx1tncKuoBcxCEsVFSWx83a0k5jlrdzzQw/edit?tab=t.0).
Stack: Rust `std` on ESP-IDF (`esp-idf-svc`), per Architecture §3.1.

```
eink-handheld/
├── Cargo.toml              workspace (default member = handheld-ui)
├── rust-toolchain.toml     channel = "esp" (Xtensa fork from espup)
└── crates/
    ├── handheld-ui/        no_std App Engine: launcher, App trait, framebuffer,
    │                       button gestures, refresh policy. Host-tested.
    └── firmware/           ESP32-S3 binary `handheld`: SSD1681 e-paper driver,
        ├── .cargo/config.toml   FT6336 touch, buttons, main loop.
        └── sdkconfig.defaults
```

## Quick Start & Customization

The handheld ships with 9 built-in apps (**Dzisiaj**, **Języki** [RU/DE/IT flashcards, grammar, spoken drills, AI tutor], **Poker** [GTO preflop/postflop/Heads-Up], **Scrabble**, **Radar** [live ADS-B flights], **Notatki**, **Gemini**, **Media**, **WhatsApp**) and an Android companion app (`companion/`).

### 1. Device Modes (`Launcher` vs `Tylko Dzisiaj`)
- **Launcher mode (default):** boots into a customizable 3×3 tile grid.
- **Dzisiaj mode (`Tylko Dzisiaj`):** boots straight into the unified daily practice stream (`Dzisiaj`), skips the Launcher, and makes `PWR` double-click return to `Dzisiaj` Home.
- Switch anytime **on the handheld** (`Launcher` header / long-press `BOOT` → `Tryb`, or `Dzisiaj → Ustaw. → Tryb`) or from the **Android companion app**.

### 2. Install/Uninstall Apps & Rearrange the 3×3 Launcher
- **On the handheld:** tap the `Launcher` header (or long-press `BOOT`) to open `< Aplikacje`:
  - Toggle any of the 9 apps on/off (`✓ zainstalowana` / `ukryta`).
  - Open **Układ siatki (3×3)** to pick up any tile and tap any slot (occupied or empty `+`) to swap positions.
- **From the Android companion app:** open **▸ Aplikacje i układ Launchera (3×3)** to check/uncheck apps, reorder slots with `↑`/`↓`, and push over BLE (`CF`).

### 3. Relative Topic Frequencies in `Dzisiaj`
- Each of the 9 `Dzisiaj` exercise streams (`Русский`, `Zdania RU`, `Gramatyka RU`, `Poker preflop`, `Poker postflop`, `Poker Heads-Up`, `Scrabble`, `Deutsch`, `Italiano`) has a relative weight **`0` (off) to `5` (5×)** with live percentage shares.
- Adjust on-device in **`Dzisiaj → Ustaw.`** or in the Android companion app (**▸ Częstotliwość tematów w Dzisiaj**, sent over BLE `DW`).

### 4. Over-the-Air (OTA) Firmware Updates
- Flash once over USB with `partitions.csv` (dual 3 MB `ota_0`/`ota_1` slots; preserves NVS learning progress).
- Subsequent updates pull `handheld.bin` directly from GitHub Releases (`jrm224/eink-handheld` by default, configurable in the companion app) over BLE.

## POC status

Boots straight into the **App Launcher** (FR-3.1) listing the six modules. Each
opens a placeholder screen and returns to the launcher. Partial refresh for list
navigation and screen switches. No automatic full refresh: only at boot and when a launcher row is tapped on its left third (manual clean-up).

| Input            | Lists (launcher, menus) | Placeholder apps |
|------------------|-----------------|---------------|
| BOOT click       | next item       | back          |
| BOOT hold 0.6 s  | reserved (audio) | –            |
| PWR click        | open item       | back          |
| PWR hold 2 s     | power off (battery only) | power off |
| Touch            | tap row to open; left third / header = back (not in the launcher) | tap the left third, header or **Back** |

## One-time setup

```bash
# Xtensa Rust toolchain + LLVM + GCC (already done on this machine)
espup install --targets esp32s3 --export-file ~/export-esp.sh
cargo install ldproxy espflash        # or grab the release binaries
```

Every new shell: `. ~/export-esp.sh`

The first firmware build downloads ESP-IDF v5.5.5 (~1 GB) into `~/.espressif`
and takes a while; later builds are incremental. Builds need network access
(embuild checks the IDF git remote).

> **gLinux gotcha – git reftable:** our git (2.56) creates repos in the new
> *reftable* format, which ESP-IDF's CMake (`GetGitRevisionDescription`) can't
> read (`CMake Error ... git-data/head-ref`). If you hit that after a fresh IDF
> download, run once:
> `git -C ~/.espressif/esp-idf/v5.5.5 refs migrate --ref-format=files`
> (Already done on this machine.) When you `git init` this project, use
> `git init --ref-format=files` to be safe.

## Build, flash, monitor

The board shows up as the ESP32-S3's native USB-Serial/JTAG:

```
/dev/ttyACM1  ->  /dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_70:04:1D:D7:A1:70-if00
               (VID:PID 303a:1001, 8 MB flash, MAC 70:04:1d:d7:a1:70)
```

```bash
. ~/export-esp.sh
cd crates/firmware
cargo run --release            # build + flash + serial monitor (Ctrl-R reset, Ctrl-C quit)
```

`cargo run` uses the runner `espflash flash --monitor` from
`crates/firmware/.cargo/config.toml`. espflash picks the Espressif port
automatically. If it asks, or if the ACM number changes, pin it:

```bash
ESPFLASH_PORT=/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_70:04:1D:D7:A1:70-if00 cargo run --release
# or, flashing an already-built ELF:
espflash flash --monitor --flash-size 8mb --partition-table partitions.csv \
  --port /dev/ttyACM1 ../../target/xtensa-esp32s3-espidf/release/handheld
```

**Permissions:** if you get `Permission denied` on `/dev/ttyACM1`, add yourself
to `dialout` (`sudo usermod -aG dialout $USER`, re-login) or add a udev rule
for `303a:1001`.

**If flashing fails to connect** (e.g. a crashed app hogging USB): unplug USB
(and battery), hold **BOOT**, plug USB back in, release BOOT. That forces ROM
download mode; flash again, then re-plug to run the new firmware.

**Restoring the factory demo:** Waveshare's prebuilt image is in
[waveshareteam/ESP32-S3-ePaper-1.54](https://github.com/waveshareteam/ESP32-S3-ePaper-1.54) under `03_Firmware`.

> **Always flash with `--partition-table partitions.csv`** (the `cargo run`
> runner does). It adds the 256 KB `tutor` NVS partition where Russian Tutor
> progress lives; without it progress is not saved.

## Languages (flashcards)

**Languages** is the first launcher entry. It opens a list of courses —
**Русский**, **Deutsch**, **Italiano** — each showing today's due count and
progress. All three use the same `FlashcardApp`
(`crates/handheld-ui/src/flashcards.rs`), FSRS scheduler and card layout;
only the deck and the storage key prefix differ (`deck.rs`: `LANGUAGES`).
Picking a language opens its menu: **Ucz się** (learn) and **Resetuj postęp**
(reset, with an Anuluj/Usuń confirmation); more entries can be added in
`languages.rs` (`COURSE_ITEMS`).

**Navigation:** buttons only move/select — BOOT = next item / left action,
BOOT long = reserved for audio (push-to-talk), PWR = select / right action, PWR long (2 s)
= power off. **Back = a tap anywhere on the left third of the screen**
(Kindle-style, unmarked) or on the `<` header, on every screen except the
launcher (whose rows are tappable across the full width). On screens with a
bottom button row (cards, reset confirmation) taps on that row still go to the
buttons.

| Course | Cards | Extras |
|--------|-------|--------|
| Russian | 1,020 | stress marks, pronunciation / false-friend notes |
| German | ~1,060 | nouns with article + plural |
| Italian | ~1,100 | nouns with article |

### Russian

**1,020 frequency-ordered Russian→Polish flashcards** (ranks 1–1060, 40 ranking
artifacts skipped) scheduled with **FSRS-5**
(`crates/handheld-ui/src/srs.rs`), 10 new words/day, desired retention 90 %.

| Screen | Left (BOOT / tap) | Right (PWR / tap) |
|--------|-------------------|-------------------|
| Front: word + example | **Pokaż** – reveal | **Znam** – I know it (graded Easy, back in ~2 weeks) |
| Back: + gloss, translation, note | **Uczę się** – still learning (Again, back in 4 cards) | **Znam** – known (Good) |

Tapping the header leaves the course. Progress is
saved after every answer (keyed by frequency rank). The study day rolls over
at 04:00.

### Battery and sleep

- **Battery level** (`crates/firmware/src/main.rs`, `handheld-ui/src/battery.rs`):
  VBAT/2 on GPIO4 (ADC1 ch3, 12 dB, curve-fit calibration), median of 9
  samples every 30 s, ×1.021 calibration (`board::BATTERY_CAL`: the divider
  under-reads ~2 %; checked against the charger's 4.20 V regulation point),
  smoothed, mapped to % with a LiPo discharge curve. Shown
  as `87%[▮▮▮ ]` in every header. **On USB power the icon shows a charging
  bolt and no percentage**: the charger sets the cell voltage, so it says
  nothing about the charge level (there is no fuel-gauge chip). On plug /
  unplug the smoothing restarts and a fresh reading is taken ~10 s later. The header only
  refreshes when the shown level changes by a 10 % step or USB is (un)plugged.
  Below 3.35 V for three readings in a row (on battery) it powers off with a
  "Battery empty" screen to protect the cell.
- **Light sleep** (`crates/firmware/src/power.rs`): after 60 s without input
  and **only when not on USB**, the EPD controller goes into deep sleep (RAM
  retained) and the ESP32-S3 into light sleep. The screen is **not changed**.
  BOOT, PWR or a touch wakes it within milliseconds and that same press acts
  normally. GPIO17 (battery latch), 6, 42 and the wake pins are excluded from
  ESP-IDF's sleep isolation so the board stays powered.

### Input handling

Buttons and touch are polled on their own thread (`crates/firmware/src/input.rs`)
every 10 ms, so presses during a ~0.6 s e-paper refresh are queued instead of
lost. In lists (launcher, language list, course menu) rapid BOOT presses are
counted — the loop waits 180 ms after a "next" press for more — and drawn in a
single refresh. Only those scrolling presses are queued; every other press on
every screen behaves as before (presses during a refresh are dropped), so a
double tap can never grade an unseen card or confirm a reset
(`App::coalesce_navigation`).

### Clock

The PCF85063 RTC is powered through a diode-OR of 3V3 and the raw LiPo
(VBAT, before the power switch) — see the Waveshare schematic. **With a
battery attached it keeps time while the device is off** (~0.25 µA). It
loses time only when both USB and battery are disconnected. At boot
(`crates/firmware/src/timesync.rs`):

1. RTC valid and not behind the last saved time → use it.
2. Otherwise sync over Wi-Fi/SNTP **if credentials were compiled in**:
   `WIFI_SSID=… WIFI_PASS=… cargo run --release`. Wi-Fi is used only for
   this burst, then switched off. (The credentials end up in the flash image.)
3. Otherwise continue from the newest of {last saved time, build time}, so
   the clock never goes backwards. The tutor then shows **(!)** in its header
   and a warning on the summary screen.

The time is saved to NVS every ~10 minutes and before power-off.

**Checking / setting the clock** (no on-screen clock needed): the firmware has
a tiny serial console (`crates/firmware/src/console.rs`: `time`,
`settime <unix>`), driven from the PC by

```bash
python3 tools/clock.py check   # device + RTC time vs this PC (NTP-synced)
python3 tools/clock.py sync    # set device + RTC to this PC's time
```

To verify the RTC keeps time while off: on battery, hold PWR 2 s to power
off, wait, power on, plug in USB and run `check` — the boot log shows
`source=rtc trusted=true` and the offset should still be ~1 s (PCF85063
drift is a few seconds per week).

### Deck data pipeline

```
tools/deck/rank_lemmas.py --fetch   # OpenRussian + FrequencyWords -> data/ru_lemmas_ranked.tsv
                                    #   (corrections: data/ru_lemma_overrides.tsv)
# author/edit data/ru_core_content.tsv (ranks 1-50) and data/content/part_*.tsv
#   (ranks 51-1060) - format + style rules in tools/deck/AUTHORING.md
tools/deck/build_deck.py            # -> data/ru_core.tsv, auto stress marks, reports ambiguities

# German / Italian: lemmatised subtitle frequencies (lemmatization-lists, ODbL)
tools/deck/rank_lemmas_latin.py de --fetch   # -> data/de_lemmas_ranked.tsv
# author data/content_de/part_*.tsv (rules: AUTHORING.md, "German and Italian decks")
tools/deck/build_deck.py --lang de           # -> data/de_core.tsv (same for it)
```

`crates/handheld-ui/build.rs` compiles `data/ru_core.tsv` into the firmware.
Mark a stress by hand with an apostrophe after the vowel (`до'ма`).
Data: OpenRussian (CC BY-SA 4.0), FrequencyWords (MIT, OpenSubtitles 2018),
lemmatization-lists by Michal Měchura (ODbL).

## Host tests

```bash
cargo test                        # from the workspace root; handheld-ui tests on x86_64
cargo run --example preview       # renders every screen to target/preview/*.pbm
```

## Known gaps / next steps

- Verified on hardware (2026-10-12): boots in ~2.7 s to the launcher, I2C scan
  finds ES8311 0x18, FT6336 0x38, PCF85063 0x51, SHTC3 0x70.
- The I2C bus only works with the audio rail (GPIO42, active-low) on; it is
  soft-started because switching it on hard browned out the chip on USB power.
- Buttons, touch (no coordinate transform needed), partial refresh (~0.57 s)
  and full refresh (~2.1 s) all verified on the device.
- Serial logs go over the same USB port. Opening/closing the port with some
  tools resets the chip; the e-paper keeps showing the last image while it
  reboots, so the screen can look "frozen" for ~3 s.
- PSRAM disabled in `sdkconfig.defaults` until the audio pipeline needs it.
- Not yet started: ES8311 audio, Opus, BLE HID/GATT, Wi-Fi, LittleFS, deep sleep.
- Re-ranking the lemma list changes ranks and therefore which saved progress
  belongs to which word; freeze `data/ru_core.tsv` ranks once you start learning.
