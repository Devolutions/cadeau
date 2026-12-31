//! Texts for people.

use std::fmt::{self, Write};
use std::path::Path;

/// Replaces what could control a terminal or mislead a reader by escapes such as `\n` and `\u{1b}`.
///
/// Whoever was recorded can choose the texts of a recording, for instance with the title of a window.
pub(crate) fn clean(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => cleaned.push_str("\\n"),
            '\r' => cleaned.push_str("\\r"),
            '\t' => cleaned.push_str("\\t"),
            // The last ones are line separators, and change the direction of the text.
            c if c.is_control()
                || matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{2028}'..='\u{202E}' | '\u{2066}'..='\u{2069}') =>
            {
                cleaned.extend(c.escape_unicode());
            }
            c => cleaned.push(c),
        }
    }
    cleaned
}

/// Returns the name of a file for a message.
pub(crate) fn quoted(path: &Path) -> String {
    format!("\"{}\"", clean(&path.to_string_lossy()))
}

/// Time as `H:MM:SS.mmm`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Time(pub(crate) u64);

impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ms = self.0 / 1_000_000;
        let (hours, minutes, seconds) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60);
        write!(f, "{hours}:{minutes:02}:{seconds:02}.{:03}", ms % 1000)
    }
}

/// Number with its thousands apart, and what it counts.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Count(pub(crate) u64, pub(crate) &'static str);

impl fmt::Display for Count {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.0.to_string();
        for (index, digit) in digits.char_indices() {
            if index > 0 && (digits.len() - index) % 3 == 0 {
                f.write_char(',')?;
            }
            f.write_char(digit)?;
        }
        write!(f, " {}{}", self.1, if self.0 == 1 { "" } else { "s" })
    }
}

/// Returns a field of a CSV file.
pub(crate) fn csv_field(text: &str) -> String {
    let mut text = clean(text);
    // Spreadsheets would run it as a formula.
    if text.starts_with(['=', '+', '-', '@']) {
        text.insert(0, '\'');
    }
    if text.contains([',', '"']) {
        text = format!("\"{}\"", text.replace('"', "\"\""));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_are_escaped() {
        assert_eq!(clean("Café 日本 \u{1F600}"), "Café 日本 \u{1F600}");
        assert_eq!(clean("a\r\n\tb"), "a\\r\\n\\tb");
        assert_eq!(clean("\u{1B}]0;x\u{7}\u{7F}\u{9B}"), "\\u{1b}]0;x\\u{7}\\u{7f}\\u{9b}");
        assert_eq!(
            clean("\u{202E}gnp.exe\u{2069}\u{2028}"),
            "\\u{202e}gnp.exe\\u{2069}\\u{2028}"
        );
    }

    #[test]
    fn times_and_counts() {
        assert_eq!(Time(0).to_string(), "0:00:00.000");
        assert_eq!(Time(3_723_004_999_999).to_string(), "1:02:03.004");
        assert_eq!(Time(u64::MAX).to_string(), "5124095:34:33.709");
        assert_eq!(Count(1, "byte").to_string(), "1 byte");
        assert_eq!(Count(0, "byte").to_string(), "0 bytes");
        assert_eq!(Count(999, "byte").to_string(), "999 bytes");
        assert_eq!(Count(1_234_567, "byte").to_string(), "1,234,567 bytes");
    }

    #[test]
    fn csv_fields_are_no_formulas() {
        assert_eq!(csv_field("a b"), "a b");
        assert_eq!(csv_field("a,\"b\""), "\"a,\"\"b\"\"\"");
        assert_eq!(csv_field("a\nb"), "a\\nb");
        assert_eq!(csv_field("=1+1"), "'=1+1");
        assert_eq!(csv_field("@a,b"), "\"'@a,b\"");
        assert_eq!(csv_field(""), "");
    }
}
