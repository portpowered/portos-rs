//! Helpers the generated code calls. Not public API.
use crate::Error;
use serde::Serialize;
use serde_json::Value;

mod macros;
#[allow(unused_imports, reason = "a contract may have no integer enums")]
pub(crate) use macros::{open_enum, open_int_enum};

/// One operation call before the client adds the base URL, auth and User-Agent.
#[derive(Debug)]
pub(crate) struct Request {
    pub(crate) method: &'static str,
    pub(crate) path: String,
    pub(crate) query: Vec<(String, String)>,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Option<(&'static str, Vec<u8>)>,
    pub(crate) idempotent: bool,
    pub(crate) auth: bool,
    /// The `Idempotency-Key` header; the client fills one in for a write without it.
    pub(crate) idempotency_key: Option<String>,
}

impl Request {
    pub(crate) fn new(method: &'static str, path: impl Into<String>) -> Self {
        Self {
            method,
            path: path.into(),
            query: Vec::new(),
            headers: Vec::new(),
            body: None,
            idempotent: false,
            auth: true,
            idempotency_key: None,
        }
    }

    /// Adds a query parameter; `None` adds nothing and an array repeats the key.
    pub(crate) fn query<T: Serialize + ?Sized>(&mut self, name: &str, value: &T) {
        match to_value(value) {
            Value::Array(items) => {
                for item in &items {
                    self.push_query(name, item);
                }
            }
            value => self.push_query(name, &value),
        }
    }

    /// Adds an array query parameter as one comma-separated value.
    pub(crate) fn query_joined<T: Serialize + ?Sized>(&mut self, name: &str, value: &T) {
        match to_value(value) {
            Value::Array(items) => {
                let joined: Vec<String> = items.iter().filter_map(scalar).collect();
                self.query.push((name.to_owned(), joined.join(",")));
            }
            value => self.push_query(name, &value),
        }
    }

    fn push_query(&mut self, name: &str, value: &Value) {
        if let Some(text) = scalar(value) {
            self.query.push((name.to_owned(), text));
        }
    }

    /// Sets the `Idempotency-Key`, a random UUID when `key` is `None`. The key makes the
    /// write retry-safe: the server replays the stored response for a repeated key.
    pub(crate) fn idempotency_key(&mut self, key: Option<&str>) -> Result<(), Error> {
        self.idempotency_key = Some(match key {
            Some(key) => key.to_owned(),
            None => new_idempotency_key()?,
        });
        self.idempotent = true;
        Ok(())
    }

    pub(crate) fn header<T: Serialize + ?Sized>(&mut self, name: &str, value: &T) {
        if let Some(text) = scalar(&to_value(value)) {
            self.headers.push((name.to_owned(), text));
        }
    }

    pub(crate) fn json<T: Serialize + ?Sized>(&mut self, body: &T) -> Result<(), Error> {
        let bytes = serde_json::to_vec(body).map_err(|error| Error::Encode(error.to_string()))?;
        self.body = Some(("application/json", bytes));
        Ok(())
    }

    /// An `application/x-www-form-urlencoded` body from an object's scalar fields.
    pub(crate) fn form<T: Serialize + ?Sized>(&mut self, body: &T) -> Result<(), Error> {
        let Value::Object(fields) = to_value(body) else {
            return Err(Error::Encode("a form body must be an object".to_owned()));
        };
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in &fields {
            let values = match value {
                Value::Array(items) => items.clone(),
                other => vec![other.clone()],
            };
            for value in values.iter().filter_map(scalar) {
                form.append_pair(name, &value);
            }
        }
        self.body = Some(("application/x-www-form-urlencoded", form.finish().into_bytes()));
        Ok(())
    }
}

/// A random (version 4) UUID, as the client sends for `Idempotency-Key`. Keep one yourself
/// (and pass it in the operation's params) to make a write safe to repeat across restarts.
///
/// # Errors
///
/// [`Error::Config`] when the OS has no randomness to give.
pub fn new_idempotency_key() -> Result<String, Error> {
    use rand_core::{OsRng, RngCore};
    let mut bytes = [0_u8; 16];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|error| Error::Config(format!("no randomness for an Idempotency-Key: {error}")))?;
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    let mut hex = String::with_capacity(32);
    for byte in bytes {
        push_hex(&mut hex, byte, b"0123456789abcdef");
    }
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// Generated models always serialize; a failure (a map with non-string keys) reads as null.
fn to_value<T: Serialize + ?Sized>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// The text form of a parameter value: strings verbatim, numbers and booleans as JSON,
/// objects as JSON text; `None` for null.
fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

fn push_hex(out: &mut String, byte: u8, digits: &[u8; 16]) {
    out.push(char::from(digits[usize::from(byte >> 4)]));
    out.push(char::from(digits[usize::from(byte & 0xF)]));
}

/// A path parameter, percent-encoded as one path segment.
pub(crate) fn path_segment<T: Serialize + ?Sized>(value: &T) -> String {
    let text = scalar(&to_value(value)).unwrap_or_default();
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            push_hex(&mut out, byte, b"0123456789ABCDEF");
        }
    }
    out
}

/// `with` module for optional and nullable fields (`Option<Option<T>>`): absent is
/// `None`, JSON null is `Some(None)`.
#[allow(
    clippy::option_option,
    clippy::ref_option,
    reason = "the shape this module exists for"
)]
pub(crate) mod nullable {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(crate) fn serialize<T: Serialize, S: Serializer>(
        value: &Option<Option<T>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(Some(value)) => value.serialize(serializer),
            _ => serializer.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Option<T>>, D::Error> {
        Option::<T>::deserialize(deserializer).map(Some)
    }
}

/// Open-union support.
pub(crate) mod union {
    use serde::{Serialize, de::DeserializeOwned};
    use serde_json::Value;

    /// The string value of a discriminator property.
    pub(crate) fn tag(value: &Value, property: &str) -> Option<String> {
        value.get(property)?.as_str().map(str::to_owned)
    }

    pub(crate) fn decode<T: DeserializeOwned>(value: &Value) -> Option<T> {
        T::deserialize(value).ok()
    }

    #[cfg_attr(
        not(feature = "envelopes"),
        allow(dead_code, reason = "only envelope variants encode")
    )]
    pub(crate) fn encode<T: Serialize>(value: &T) -> Value {
        serde_json::to_value(value).unwrap_or(Value::Null)
    }

    /// Whether `value` is an object with every `required` key and every constant
    /// (a key path and the string it must hold).
    pub(crate) fn fits(value: &Value, required: &[&str], consts: &[(&[&str], &str)]) -> bool {
        let Some(object) = value.as_object() else {
            return false;
        };
        required.iter().all(|key| object.contains_key(*key))
            && consts.iter().all(|(path, expected)| {
                path.iter()
                    .try_fold(value, |node, key| node.get(key))
                    .and_then(Value::as_str)
                    == Some(*expected)
            })
    }
}

#[cfg(test)]
mod tests;
