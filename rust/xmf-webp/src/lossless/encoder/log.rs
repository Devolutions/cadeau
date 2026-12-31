//! Logarithms with integers.

/// Number of bits after the point of the costs, which are numbers of bits.
pub(super) const PRECISION: u32 = 23;

/// Below this, the logarithms are in tables.
const TABLE_LEN: usize = 256;
/// From this, the approximation of [`log2`] is corrected.
const CORRECTED_FROM: u32 = 4096;
/// From this, the logarithms are computed with floating point numbers.
const EXACT_FROM: u32 = 65536;

/// `log2(e) * (1 << PRECISION)`.
const LOG2_E: f64 = 12_102_203.161_561_485;
const LOG2_E_INTEGER: u64 = 12_102_203;

const LOG2: [u32; TABLE_LEN] = {
    let mut table = [0; TABLE_LEN];
    let mut value = 1;
    while value < TABLE_LEN {
        table[value] = rounded(precise_log2(value as u64)) as u32;
        value += 1;
    }
    table
};

/// The products of the numbers and their logarithms.
const PRODUCTS: [u64; TABLE_LEN] = {
    let mut table = [0; TABLE_LEN];
    let mut value = 1;
    while value < TABLE_LEN {
        table[value] = rounded(precise_log2(value as u64) * value as u64);
        value += 1;
    }
    table
};

/// Number of bits after the point of [`precise_log2`].
const PRECISE: u32 = 48;

const fn precise_log2(value: u64) -> u64 {
    const ONE: u128 = 1 << 63;

    let integer = value.ilog2();
    let mut mantissa = (value as u128) << (63 - integer);
    let mut log = integer as u64;
    let mut bit = 0;
    while bit < PRECISE {
        mantissa = (mantissa * mantissa) >> 63;
        log <<= 1;
        if mantissa >= 2 * ONE {
            mantissa >>= 1;
            log |= 1;
        }
        bit += 1;
    }
    log
}

const fn rounded(log: u64) -> u64 {
    (log + (1 << (PRECISE - PRECISION - 1))) >> (PRECISE - PRECISION)
}

/// Logarithm in base 2. The one of zero is zero.
#[inline]
pub(super) fn log2(value: u32) -> u32 {
    match LOG2.get(value as usize) {
        Some(&log) => log,
        None => log2_of_large(value),
    }
}

fn log2_of_large(value: u32) -> u32 {
    if value >= EXACT_FROM {
        return (LOG2_E * f64::from(value).ln() + 0.5) as u32;
    }
    let shift = value.ilog2() - 7;
    let log = LOG2[(value >> shift) as usize] + (shift << PRECISION);
    if value < CORRECTED_FROM {
        return log;
    }
    let correction = LOG2_E_INTEGER * u64::from(value & ((1 << shift) - 1));
    log + div_round(correction as i64, i64::from(value)) as u32
}

/// Product of a number and its logarithm in base 2.
#[inline]
pub(super) fn times_log2(value: u32) -> u64 {
    match PRODUCTS.get(value as usize) {
        Some(&product) => product,
        None => times_log2_of_large(value),
    }
}

fn times_log2_of_large(value: u32) -> u64 {
    if value >= EXACT_FROM {
        return (LOG2_E * f64::from(value) * f64::from(value).ln() + 0.5) as u64;
    }
    let shift = value.ilog2() - 7;
    let log = u64::from(LOG2[(value >> shift) as usize]) + (u64::from(shift) << PRECISION);
    u64::from(value) * log + LOG2_E_INTEGER * u64::from(value & ((1 << shift) - 1))
}

/// Division with rounding.
#[inline]
pub(super) const fn div_round(a: i64, b: i64) -> i64 {
    if (a < 0) == (b < 0) {
        (a + b / 2) / b
    } else {
        (a - b / 2) / b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logarithms_are_precise() {
        let one = f64::from(1 << PRECISION);
        assert_eq!((log2(0), times_log2(0)), (0, 0));
        for value in (1..300).chain((300..200_000).step_by(37)).chain([u32::MAX >> 4]) {
            let expected = f64::from(value).log2();
            assert!((f64::from(log2(value)) / one - expected).abs() < 1.2e-2, "{value}");
            let product = times_log2(value) as f64 / one / f64::from(value);
            assert!((product - expected).abs() < 1e-3, "{value}");
        }
    }
}
