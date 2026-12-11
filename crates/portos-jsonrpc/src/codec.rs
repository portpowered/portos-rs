//! Bounded JSONL framing. Limits exclude LF and include any CR before LF.
use crate::{Dialect, Error, Message, decode, decode_value};
use serde::Serialize;
use serde_json::Value;
use std::{
    io::{self, Write},
    marker::PhantomData,
};

/// Incremental decoder; it never buffers more than the configured line length.
pub struct Decoder<D> {
    bytes: Vec<u8>,
    limit: usize,
    failed: bool,
    skip_non_objects: bool,
    skipped: u64,
    dialect: PhantomData<D>,
}

impl<D: Dialect> Decoder<D> {
    /// # Errors
    /// A zero byte limit is invalid.
    pub fn new(limit: usize) -> Result<Self, Error> {
        if limit == 0 {
            return Err(Error::InvalidLimits);
        }
        Ok(Self {
            bytes: Vec::new(),
            limit,
            failed: false,
            skip_non_objects: false,
            skipped: 0,
            dialect: PhantomData,
        })
    }

    /// Skip (and count) complete lines that are not JSON objects, such as a
    /// child process's log output on stdout, instead of failing. A JSON object
    /// that is not a valid envelope, and a line over the limit, still fail.
    pub fn skip_non_objects(&mut self) {
        self.skip_non_objects = true;
    }

    /// How many lines [`Decoder::skip_non_objects`] has skipped.
    #[must_use]
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Feed one byte. A complete physical line produces one decoded message.
    /// # Errors
    /// Malformed JSON and overflow permanently close the decoder.
    pub fn push(&mut self, byte: u8) -> Result<Option<Message>, Error> {
        if self.failed {
            return Err(Error::Disconnected);
        }
        let result = if byte == b'\n' {
            let result = self.line();
            self.bytes.clear();
            result
        } else if self.bytes.len() == self.limit {
            Err(Error::LineTooLong)
        } else {
            self.bytes.push(byte);
            Ok(None)
        };
        if result.is_err() {
            self.failed = true;
            self.bytes.clear();
        }
        result
    }

    fn line(&mut self) -> Result<Option<Message>, Error> {
        if !self.skip_non_objects {
            return decode::<D>(&self.bytes).map(Some);
        }
        if let Ok(value @ Value::Object(_)) = serde_json::from_slice::<Value>(&self.bytes) {
            return decode_value::<D>(value).map(Some);
        }
        // An envelope glued to log output would otherwise vanish and leave
        // its caller waiting for a deadline.
        if ENVELOPE_KEYS.iter().any(|key| contains(&self.bytes, key)) {
            return Err(Error::Malformed);
        }
        self.skipped = self.skipped.saturating_add(1);
        Ok(None)
    }

    /// EOF is a connection failure, including when a partial line remains.
    pub fn eof(&mut self) -> Error {
        self.failed = true;
        self.bytes.clear();
        Error::Disconnected
    }
}

/// Member names that mark a skipped line as a damaged envelope, not log output.
const ENVELOPE_KEYS: [&[u8]; 3] = [br#""jsonrpc""#, br#""id""#, br#""method""#];

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

struct LimitedWriter {
    bytes: Vec<u8>,
    limit: usize,
    overflowed: bool,
}

impl Write for LimitedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            self.overflowed = true;
            return Err(io::Error::other("line limit exceeded"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Serialize directly into a bounded buffer; append exactly one LF.
/// # Errors
/// Reject invalid limits, oversized output and serialization failures.
pub fn encode(value: &impl Serialize, limit: usize) -> Result<Vec<u8>, Error> {
    if limit == 0 {
        return Err(Error::InvalidLimits);
    }
    let mut writer = LimitedWriter {
        bytes: Vec::new(),
        limit,
        overflowed: false,
    };
    if serde_json::to_writer(&mut writer, value).is_err() {
        return Err(if writer.overflowed {
            Error::LineTooLong
        } else {
            Error::Malformed
        });
    }
    writer.bytes.push(b'\n');
    Ok(writer.bytes)
}

#[cfg(test)]
#[path = "codec_tests.rs"]
mod tests;
