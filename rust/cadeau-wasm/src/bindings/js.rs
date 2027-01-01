//! What JavaScript has, and conversions of its values.

use core::time::Duration;
use std::error::Error;

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsError, JsValue};

const NANOSECONDS_PER_MILLISECOND: f64 = 1e6;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = String)]
    fn to_string(value: &JsValue) -> String;

    /// Exists in pages and in workers. `std::time::Instant` does not work on this platform.
    #[wasm_bindgen(js_namespace = performance)]
    fn now() -> f64;

    #[wasm_bindgen(js_namespace = Date, js_name = now)]
    fn date_now() -> f64;
}

/// Returns the date, in nanoseconds since the start of 2001.
pub(super) fn date_utc_ns() -> Option<i64> {
    const START_OF_2001: i64 = 978_307_200;
    let seconds = i64::try_from(to_ns(date_now()).ok()? / 1_000_000_000).ok()?;
    (seconds - START_OF_2001).checked_mul(1_000_000_000)
}

/// Returns the time since the start of the page or of the worker.
pub(super) fn clock() -> Duration {
    Duration::try_from_secs_f64(now() / 1000.0).unwrap_or_default()
}

/// Returns the message of an error of JavaScript.
pub(super) fn message(error: &JsValue) -> String {
    to_string(error)
}

/// Makes an error for JavaScript, which only receives a text, from all that is known.
pub(super) fn js_error(error: impl Error) -> JsError {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(error) = source {
        let reason = error.to_string();
        // Some errors already tell their source.
        if !text.ends_with(&reason) {
            text = format!("{text}: {reason}");
        }
        source = error.source();
    }
    JsError::new(&text)
}

/// Converts a time in milliseconds, which can have a fraction.
pub(super) fn to_ns(time: f64) -> Result<u64, JsError> {
    /// 292 years.
    const MAX_NS: f64 = 9.2e18;
    let time = (time * NANOSECONDS_PER_MILLISECOND).round();
    if !(0.0..=MAX_NS).contains(&time) {
        return Err(JsError::new("the time is negative or too large"));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It is in the range.
    let time = time as u64;
    Ok(time)
}

/// Converts a time to milliseconds.
#[allow(clippy::cast_precision_loss)] // It is exact to the nanosecond for 104 days, and to 16 nanoseconds for 4 years.
pub(super) fn to_ms(time_ns: u64) -> f64 {
    time_ns as f64 / NANOSECONDS_PER_MILLISECOND
}

/// Converts a size or a position.
#[allow(clippy::cast_precision_loss)] // It is exact up to 9 PB.
pub(super) fn to_number(value: u64) -> f64 {
    value as f64
}

/// Tells whether a value has a class, even if this class does not exist here.
pub(super) fn is<T: JsCast>(value: &JsValue) -> bool {
    value.has_type::<T>()
}
