use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Mutex};

use crate::error::Result;
use crate::gate::GateError;

pub const DEFAULT_TAIL_BYTES: usize = 16 * 1024;

pub(super) fn read_tail_into<R: Read>(
    mut reader: R,
    tail: &Arc<Mutex<TailBuffer>>,
) -> std::io::Result<()> {
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                let Ok(mut guard) = tail.lock() else {
                    return Err(std::io::Error::other("tail buffer mutex poisoned"));
                };
                guard.push(&chunk[..n]);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

pub(super) fn snapshot_tail(buf: &Arc<Mutex<TailBuffer>>, stream: &str) -> Result<(String, bool)> {
    let guard = buf.lock().map_err(|_| GateError::Io {
        message: format!("{stream} tail buffer mutex poisoned"),
    })?;
    Ok(guard.snapshot())
}

#[derive(Debug)]
pub(super) struct TailBuffer {
    cap: usize,
    buf: VecDeque<u8>,
    truncated: bool,
}

impl TailBuffer {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            cap,
            buf: VecDeque::with_capacity(cap.min(16 * 1024)),
            truncated: false,
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.cap == 0 {
            self.truncated = true;
            return;
        }
        if bytes.len() >= self.cap {
            if !self.buf.is_empty() || bytes.len() > self.cap {
                self.truncated = true;
            }
            self.buf.clear();
            self.buf.extend(&bytes[bytes.len() - self.cap..]);
            return;
        }
        let overflow = (self.buf.len() + bytes.len()).saturating_sub(self.cap);
        if overflow > 0 {
            self.truncated = true;
            self.buf.drain(..overflow);
        }
        self.buf.extend(bytes);
    }

    pub(super) fn snapshot(&self) -> (String, bool) {
        if self.cap == 0 || self.buf.is_empty() {
            return (String::new(), self.truncated);
        }
        let (head, tail) = self.buf.as_slices();
        let mut bytes = Vec::with_capacity(self.buf.len());
        bytes.extend_from_slice(head);
        bytes.extend_from_slice(tail);

        let mut skip = 0usize;
        if self.truncated {
            while skip < bytes.len() && skip < 3 && (bytes[skip] & 0b1100_0000) == 0b1000_0000 {
                skip += 1;
            }
        }
        let mut decoded = String::from_utf8_lossy(&bytes[skip..]).into_owned();
        let mut truncated = self.truncated;
        if decoded.len() > self.cap {
            let mut start = decoded.len() - self.cap;
            while start < decoded.len() && !decoded.is_char_boundary(start) {
                start += 1;
            }
            decoded.drain(..start);
            truncated = true;
        }
        (decoded, truncated)
    }
}

#[cfg(test)]
mod tests;
