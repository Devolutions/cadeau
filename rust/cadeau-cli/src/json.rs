//! JSON with only ASCII characters, so that no code page can damage it.

use std::fmt;

/// Value to write.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Json {
    Bool(bool),
    Number(u64),
    Decimal(f32),
    Text(String),
    List(Vec<Json>),
    Object(Object),
}

/// Fields, in their order.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Object(Vec<(&'static str, Json)>);

impl Object {
    pub(crate) fn with(mut self, name: &'static str, value: impl Into<Json>) -> Self {
        self.0.push((name, value.into()));
        self
    }

    /// Without a value, there is no field.
    pub(crate) fn with_some(self, name: &'static str, value: Option<impl Into<Json>>) -> Self {
        match value {
            Some(value) => self.with(name, value),
            None => self,
        }
    }

    /// Writes the fields and the items of their lists on lines of their own.
    pub(crate) fn lines(&self) -> Lines<'_> {
        Lines(self)
    }
}

impl From<bool> for Json {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<u64> for Json {
    fn from(value: u64) -> Self {
        Self::Number(value)
    }
}

impl From<f32> for Json {
    fn from(value: f32) -> Self {
        Self::Decimal(value)
    }
}

impl From<&str> for Json {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<String> for Json {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<Object> for Json {
    fn from(value: Object) -> Self {
        Self::Object(value)
    }
}

impl FromIterator<Object> for Json {
    fn from_iter<T: IntoIterator<Item = Object>>(items: T) -> Self {
        Self::List(items.into_iter().map(Self::Object).collect())
    }
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(value) => write!(f, "{value}"),
            Self::Number(value) => write!(f, "{value}"),
            Self::Decimal(value) if value.is_finite() => write!(f, "{value}"),
            Self::Decimal(_) => f.write_str("null"),
            Self::Text(text) => write_text(f, text),
            Self::List(items) => {
                f.write_str("[")?;
                for (index, item) in items.iter().enumerate() {
                    write!(f, "{}{item}", if index == 0 { "" } else { ", " })?;
                }
                f.write_str("]")
            }
            Self::Object(object) => write!(f, "{object}"),
        }
    }
}

impl fmt::Display for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("{")?;
        for (index, (name, value)) in self.0.iter().enumerate() {
            write!(f, "{}\"{name}\": {value}", if index == 0 { "" } else { ", " })?;
        }
        f.write_str("}")
    }
}

/// See [`Object::lines`].
#[derive(Debug)]
pub(crate) struct Lines<'a>(&'a Object);

impl fmt::Display for Lines<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("{")?;
        for (index, (name, value)) in self.0 .0.iter().enumerate() {
            write!(f, "{}\n  \"{name}\": ", if index == 0 { "" } else { "," })?;
            match value {
                Json::List(items) if !items.is_empty() => {
                    f.write_str("[")?;
                    for (index, item) in items.iter().enumerate() {
                        write!(f, "{}\n    {item}", if index == 0 { "" } else { "," })?;
                    }
                    f.write_str("\n  ]")?;
                }
                value => write!(f, "{value}")?,
            }
        }
        f.write_str("\n}\n")
    }
}

fn write_text(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    f.write_str("\"")?;
    for c in text.chars() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            ' '..='~' => write!(f, "{c}")?,
            c => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    write!(f, "\\u{unit:04x}")?;
                }
            }
        }
    }
    f.write_str("\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_are_ascii() {
        let text = Json::from("a\"\\\n\u{1B}\u{7F}é\u{1F600}/");
        assert_eq!(text.to_string(), r#""a\"\\\n\u001b\u007f\u00e9\ud83d\ude00/""#);
    }

    #[test]
    fn numbers_are_json() {
        assert_eq!(Json::from(48000.0).to_string(), "48000");
        assert_eq!(Json::from(0.5).to_string(), "0.5");
        assert_eq!(Json::from(f32::NAN).to_string(), "null");
        assert_eq!(Json::from(u64::MAX).to_string(), "18446744073709551615");
    }

    #[test]
    fn lists_have_lines() {
        let item = |number: u64| Object::default().with("number", number);
        let object = item(1)
            .with("none", Json::List(Vec::new()))
            .with("items", [item(2), item(3)].into_iter().collect::<Json>())
            .with_some("absent", None::<u64>);
        let expected =
            "{\n  \"number\": 1,\n  \"none\": [],\n  \"items\": [\n    {\"number\": 2},\n    {\"number\": 3}\n  ]\n}\n";
        assert_eq!(object.lines().to_string(), expected);
        assert_eq!(
            object.to_string(),
            r#"{"number": 1, "none": [], "items": [{"number": 2}, {"number": 3}]}"#
        );
    }
}
