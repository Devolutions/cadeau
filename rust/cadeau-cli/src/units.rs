//! Reads times and sizes of the command line.

const SECOND_NS: u64 = 1_000_000_000;

/// Reads a time such as `90`, `1:30` or `1:02:03.5`, in nanoseconds.
pub(crate) fn parse_time(text: &str) -> Option<u64> {
    let (whole, fraction) = text.split_once('.').map_or((text, None), |(a, b)| (a, Some(b)));
    let mut seconds = 0u64;
    for (index, part) in whole.split(':').enumerate() {
        let value = parse_digits(part)?;
        // The first number has no limit: `90:00` is right.
        if index > 2 || (index > 0 && (value > 59 || part.len() != 2)) {
            return None;
        }
        seconds = seconds.checked_mul(60)?.checked_add(value)?;
    }
    let fraction_ns = match fraction {
        None => 0,
        Some(digits) if digits.len() <= 9 => parse_digits(&format!("{digits:0<9}")).filter(|_| !digits.is_empty())?,
        Some(_) => return None,
    };
    seconds.checked_mul(SECOND_NS)?.checked_add(fraction_ns)
}

/// Reads a size such as `500MB` or `500MiB`, in bytes. The unit is needed, since a number alone is not clear.
pub(crate) fn parse_size(text: &str) -> Option<u64> {
    let digits = text.find(|c: char| !c.is_ascii_digit())?;
    let (number, unit) = text.split_at(digits);
    let unit = match unit.to_ascii_lowercase().as_str() {
        "kb" => 1_000,
        "mb" => 1_000_000,
        "gb" => 1_000_000_000,
        "kib" => 1 << 10,
        "mib" => 1 << 20,
        "gib" => 1 << 30,
        _ => return None,
    };
    parse_digits(number)?.checked_mul(unit)
}

/// Same as `parse`, but without a sign.
fn parse_digits(text: &str) -> Option<u64> {
    let is_number = text.bytes().all(|byte| byte.is_ascii_digit());
    text.parse().ok().filter(|_| is_number)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        for (text, ms) in [
            ("0", 0),
            ("90", 90_000),
            ("90.25", 90_250),
            ("1:30", 90_000),
            ("90:00", 5_400_000),
            ("1:02:03.5", 3_723_500),
            ("0:00:00.001", 1),
        ] {
            assert_eq!(parse_time(text), Some(ms * 1_000_000), "{text}");
        }
        assert_eq!(parse_time("0.123456789"), Some(123_456_789));
        for text in [
            "",
            ".5",
            "1.",
            "-1",
            "+1",
            "1:60",
            "1:5",
            "1:2:3:4",
            "1:00:",
            ":30",
            "1s",
            "1,5",
            "1.+5",
            "0.1234567891",
            "99999999999999999999",
            "18446744074",
            "٣",
        ] {
            assert_eq!(parse_time(text), None, "{text}");
        }
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("500MB"), Some(500_000_000));
        assert_eq!(parse_size("500MiB"), Some(500 << 20));
        assert_eq!(parse_size("2gb"), Some(2_000_000_000));
        assert_eq!(parse_size("1KiB"), Some(1024));
        for text in ["", "500", "MB", "-1MB", "1.5GB", "1 MB", "1M", "1B", "99999999999GiB"] {
            assert_eq!(parse_size(text), None, "{text}");
        }
    }
}
