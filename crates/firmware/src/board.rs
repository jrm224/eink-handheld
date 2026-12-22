//! Board pin map for the Waveshare ESP32-S3-Touch-ePaper-1.54 (V2 layout).
//!
//! Source of truth: Waveshare's ESP-IDF examples
//! (github.com/waveshareteam/ESP32-S3-ePaper-1.54, `02_Example/ESP-IDF/V2/*/main/user_config.h`).
//! NOTE: the pin table in the Architecture doc §2 differs; this file wins.
//!
//! | Signal          | GPIO | Notes                                   |
//! |-----------------|------|-----------------------------------------|
//! | EPD SCK / MOSI  | 12/13| SPI2, write-only                        |
//! | EPD CS/DC/RST   | 11/10/9 |                                      |
//! | EPD BUSY        | 8    | high = busy                             |
//! | EPD power       | 6    | active LOW                              |
//! | Audio power     | 42   | active LOW; also feeds the I2C pull-ups |
//! | VBAT latch      | 17   | drive HIGH to stay on when on battery   |
//! | I2C SDA / SCL   | 47/48| touch 0x38, RTC 0x51, SHTC3 0x70, ES8311|
//! | Touch INT / RST | 21/7 |                                         |
//! | Battery ADC     | 4    | VBAT/2 (200k/200k), ADC1 ch3            |
//! | BOOT key        | 0    | active LOW                              |
//! | PWR key         | 18   | active LOW                              |

pub const FT6336_ADDR: u8 = 0x38;

/// GPIO numbers needed as raw numbers (sleep configuration, early writes).
pub const GPIO_BOOT: i32 = 0;
pub const GPIO_EPD_POWER: i32 = 6;
pub const GPIO_VBAT_LATCH: i32 = 17;
pub const GPIO_PWR: i32 = 18;
pub const GPIO_TOUCH_INT: i32 = 21;
pub const GPIO_AUDIO_POWER: i32 = 42;

/// Long press for BOOT (= "previous" in the launcher).
pub const BOOT_LONG_PRESS_MS: u32 = 600;
/// Long press for PWR (= power off when running from battery).
pub const PWR_LONG_PRESS_MS: u32 = 2000;
/// Double-click window for PWR (= Back).
pub const PWR_DOUBLE_CLICK_MS: u32 = 280;
/// BOOT double-click window (screen lock). A single BOOT press is reported
/// only after it, so keep it short.
pub const BOOT_DOUBLE_CLICK_MS: u32 = 280;

/// Light sleep delay once the screen is locked (only when not on USB).
/// While unlocked, the device stays awake so BLE stays continuously connected.
pub const LOCKED_SLEEP_S: u64 = 2;
/// ADC calibration for the VBAT/2 divider. The 200k/200k divider's source
/// impedance plus ADC tolerance under-reads: a fully charged cell at rest
/// (true ~4.18 V) measured 4.094 V on this unit, so scale by 4180/4094.
pub const BATTERY_CAL: f32 = 1.021;
/// USB must be absent this long (continuously) before light sleep is allowed.
pub const USB_ABSENT_BEFORE_SLEEP_S: u64 = 3;
/// Battery sampling period while awake.
pub const BATTERY_PERIOD_S: u64 = 30;


/// Touch panel -> display coordinate transform. Verified on hardware
/// (2026-10-12): the FT6336 reports in display coordinates already
/// (corners read (0,25) (199,25) (0,191) (199,189)), so no transform.
pub const TOUCH_SWAP_XY: bool = false;
pub const TOUCH_MIRROR_X: bool = false;
pub const TOUCH_MIRROR_Y: bool = false;
