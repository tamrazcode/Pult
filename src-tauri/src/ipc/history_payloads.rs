//! Size accounting for the historical event payload caps.
//!
//! `serde_json::to_writer` into a counting sink yields the same byte count as
//! `to_string().len()`, without materializing the JSON string.

use std::io::{self, Write};

/// Sink that keeps only the byte count of what serde writes.
#[derive(Default)]
pub(super) struct CountingWriter {
    len: usize,
}

impl Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.len += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Compact JSON length of `value`, or 0 when serialization fails (the same
/// accounting as `serde_json::to_string(..).map(|text| text.len()).unwrap_or(0)`).
pub(super) fn json_len<T: serde::Serialize + ?Sized>(value: &T) -> usize {
    let mut writer = CountingWriter::default();
    match serde_json::to_writer(&mut writer, value) {
        Ok(()) => writer.len,
        Err(_) => 0,
    }
}
