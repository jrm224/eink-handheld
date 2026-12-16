//! Battery measurement and light sleep.
//!
//! * Battery: VBAT → 200k/200k divider → GPIO4 (ADC1 ch3), 12 dB attenuation,
//!   curve-fitting calibration, ×2 (Waveshare `01_ADC_Test`).
//! * Light sleep keeps RAM and the e-paper image; GPIO0 (BOOT), GPIO18 (PWR)
//!   and GPIO21 (touch INT) wake it. The power-latch and rail-enable pins are
//!   excluded from ESP-IDF's sleep GPIO isolation, otherwise light sleep would
//!   release the battery latch and switch the board off.

use esp_idf_svc::sys;

use crate::board::{GPIO_AUDIO_POWER, GPIO_BOOT, GPIO_EPD_POWER, GPIO_PWR, GPIO_TOUCH_INT, GPIO_VBAT_LATCH};

/// Wake sources: BOOT and PWR (external pull-ups), touch INT.
const WAKE_PINS: [i32; 3] = [GPIO_BOOT, GPIO_PWR, GPIO_TOUCH_INT];
/// Pins whose normal configuration must survive light sleep: the power
/// rails (EPD and audio / I2C pull-ups are active low), the VBAT latch and
/// the wake sources.
const KEEP_IN_SLEEP: [i32; 6] = [GPIO_EPD_POWER, GPIO_VBAT_LATCH, GPIO_AUDIO_POWER, GPIO_BOOT, GPIO_PWR, GPIO_TOUCH_INT];

/// One-time sleep configuration. Call after the GPIO drivers are set up.
pub fn configure_sleep() {
    // SAFETY: GPIO / sleep configuration calls on valid pin numbers.
    for pin in KEEP_IN_SLEEP {
        unsafe { sys::gpio_sleep_sel_dis(pin) };
    }
    for pin in WAKE_PINS {
        unsafe { sys::gpio_wakeup_enable(pin, sys::gpio_int_type_t_GPIO_INTR_LOW_LEVEL) };
    }
    unsafe { sys::esp_sleep_enable_gpio_wakeup() };
}

/// True while a USB host is connected (SOF packets seen). The charger is
/// active whenever USB power is present, so this doubles as "charging".
pub fn usb_connected() -> bool {
    // SAFETY: reads a driver status flag.
    unsafe { sys::usb_serial_jtag_is_connected() }
}

/// Enters light sleep until a wake pin goes low. Returns the wake cause.
pub fn light_sleep() -> &'static str {
    // SAFETY: wake sources were set up by `configure_sleep`; the caller holds
    // the input thread's gate, so no I2C transfer is in flight.
    let cause = unsafe {
        sys::esp_light_sleep_start();
        sys::esp_sleep_get_wakeup_cause()
    };
    match cause {
        sys::esp_sleep_source_t_ESP_SLEEP_WAKEUP_GPIO => "gpio",
        sys::esp_sleep_source_t_ESP_SLEEP_WAKEUP_TIMER => "timer",
        _ => "other",
    }
}
