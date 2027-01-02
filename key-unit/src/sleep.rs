//! Deep sleep: GPIO12 and GPIO16 wake the board (ext1), which then boots
//! afresh. When to sleep is decided in `key_unit_logic::sleep`.
//! **Not verified on hardware.**

use esp_idf_svc::sys::{self, esp, EspError};
use key_unit_logic::input::Button;
use log::{error, info, warn};

use crate::display::{self, Backlight, Screen};

const POWER_PIN: i32 = 12;
const DEMO_PIN: i32 = 16;
/// The touch controller's reset, held low through sleep.
pub const TOUCH_RESET_PIN: i32 = 13;
/// The backlight, held low through sleep.
pub const BACKLIGHT_PIN: i32 = 48;

fn pin(button: Button) -> Option<i32> {
    match button {
        Button::Power => Some(POWER_PIN),
        Button::Demo => Some(DEMO_PIN),
        Button::Boot => None,
    }
}

fn check(what: &str, result: Result<(), EspError>) {
    if let Err(e) = result {
        warn!("sleep: {what}: {e}");
    }
}

/// The button that woke the board, from the latched status: it may have been
/// let go since. Either end of the side button does the same.
pub fn woken_by() -> Option<Button> {
    // SAFETY: no preconditions; reads what was latched at wake.
    let pins = unsafe {
        if sys::esp_sleep_get_wakeup_cause() != sys::esp_sleep_source_t_ESP_SLEEP_WAKEUP_EXT1 {
            return None;
        }
        sys::esp_sleep_get_ext1_wakeup_status()
    };
    [Button::Power, Button::Demo]
        .into_iter()
        .find(|&b| pin(b).is_some_and(|pin| pins & (1 << pin) != 0))
}

/// Gives the button pins back to the GPIO matrix. Before their drivers are made.
pub fn release_buttons() {
    for pin in [POWER_PIN, DEMO_PIN] {
        // SAFETY: an RTC pin that nothing drives yet.
        unsafe {
            check("release", esp!(sys::rtc_gpio_hold_dis(pin)));
            check("release", esp!(sys::rtc_gpio_deinit(pin)));
        }
    }
}

/// Ends the hold on an output pin. Only once its driver has it low again: the
/// pin takes up its current configuration.
pub fn release_output(pin: i32) {
    // SAFETY: takes any pin number and reports an invalid one.
    check("release", esp!(unsafe { sys::gpio_hold_dis(pin) }));
    if pin == BACKLIGHT_PIN {
        // SAFETY: no preconditions. GPIO48 is not an RTC pin: its hold needed
        // this too.
        unsafe { sys::gpio_deep_sleep_hold_dis() };
    }
}

/// Puts the panel and the backlight down and the chip into deep sleep. 5V has
/// been confirmed off and the touch controller is held in reset. A failed step
/// is logged and does not keep the board up, except arming the buttons: without
/// that only RESET would wake it, so the board restarts.
pub fn enter(screen: &mut Screen, backlight: &mut Backlight, wake: &[Button]) -> ! {
    display::sleep(screen, backlight);
    let mut mask = 0u64;
    // SAFETY: the pins are outputs driven low by their drivers, which live on,
    // and inputs with pull-ups.
    unsafe {
        check("hold", esp!(sys::gpio_hold_en(TOUCH_RESET_PIN)));
        check("hold", esp!(sys::gpio_hold_en(BACKLIGHT_PIN)));
        sys::gpio_deep_sleep_hold_en();
        for pin in wake.iter().filter_map(|&b| pin(b)) {
            check("pull-up", esp!(sys::rtc_gpio_pullup_en(pin)));
            check("pull-down", esp!(sys::rtc_gpio_pulldown_dis(pin)));
            mask |= 1 << pin;
        }
    }
    // SAFETY: a mask of RTC pins; anything else is reported.
    let armed = esp!(unsafe {
        sys::esp_sleep_enable_ext1_wakeup_io(
            mask,
            sys::esp_sleep_ext1_wakeup_mode_t_ESP_EXT1_WAKEUP_ANY_LOW,
        )
    });
    if let Err(e) = armed {
        error!("sleep: no wake pins: {e}");
        esp_idf_svc::hal::reset::restart();
    }
    info!("sleeping");
    // SAFETY: nothing has to be shut down first; waking is a reset.
    unsafe { sys::esp_deep_sleep_start() }
}
