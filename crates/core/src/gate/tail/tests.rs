use super::*;

#[test]
fn default_tail_bytes_constant_is_16_kib() {
    assert_eq!(DEFAULT_TAIL_BYTES, 16 * 1024);
}

#[test]
fn read_tail_into_retries_interrupted_buffers_data_and_returns_permanent_error() {
    use std::io::ErrorKind;

    enum Step {
        Bytes(&'static [u8]),
        Err(ErrorKind),
    }

    struct ScriptedReader {
        steps: VecDeque<Step>,
        panic_when_exhausted: bool,
    }

    impl Read for ScriptedReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.steps.pop_front() {
                Some(Step::Bytes(bytes)) => {
                    let n = bytes.len().min(buf.len());
                    buf[..n].copy_from_slice(&bytes[..n]);
                    Ok(n)
                }
                Some(Step::Err(kind)) => Err(std::io::Error::from(kind)),
                None if self.panic_when_exhausted => {
                    panic!("read_tail_into retried after permanent error")
                }
                None => Ok(0),
            }
        }
    }

    // Interrupted -> data -> permanent BrokenPipe error.
    let tail = Arc::new(Mutex::new(TailBuffer::new(64)));
    let reader = ScriptedReader {
        steps: VecDeque::from([
            Step::Err(ErrorKind::Interrupted),
            Step::Bytes(b"hello"),
            Step::Err(ErrorKind::BrokenPipe),
        ]),
        panic_when_exhausted: true,
    };
    let err = read_tail_into(reader, &tail);
    assert!(
        matches!(err, Err(ref e) if e.kind() == ErrorKind::BrokenPipe),
        "expected BrokenPipe, got {err:?}"
    );
    assert_eq!(
        snapshot_tail(&tail, "stdout").ok(),
        Some(("hello".to_string(), false))
    );

    // Interrupted -> data -> clean EOF.
    let tail_ok = Arc::new(Mutex::new(TailBuffer::new(64)));
    let reader_ok = ScriptedReader {
        steps: VecDeque::from([Step::Err(ErrorKind::Interrupted), Step::Bytes(b"world")]),
        panic_when_exhausted: false,
    };
    assert!(read_tail_into(reader_ok, &tail_ok).is_ok());
    assert_eq!(
        snapshot_tail(&tail_ok, "stdout").ok(),
        Some(("world".to_string(), false))
    );
}

#[test]
fn tail_buffer_matches_reference_oracle_across_grid_and_continuation_bytes() {
    fn reference_tail(input: &[u8], cap: usize) -> (String, bool) {
        if cap == 0 {
            return (String::new(), !input.is_empty());
        }
        let raw_truncated = input.len() > cap;
        let raw_tail = if raw_truncated {
            &input[input.len() - cap..]
        } else {
            input
        };
        let skip = if raw_truncated {
            raw_tail
                .iter()
                .take(3)
                .take_while(|&&b| (b & 0b1100_0000) == 0b1000_0000)
                .count()
        } else {
            0
        };
        let decoded = String::from_utf8_lossy(&raw_tail[skip..]);
        if decoded.len() <= cap {
            return (decoded.into_owned(), raw_truncated);
        }
        let start = decoded
            .char_indices()
            .map(|(idx, _)| idx)
            .find(|&idx| decoded.len() - idx <= cap)
            .unwrap_or(decoded.len());
        (decoded[start..].to_string(), true)
    }

    // Valid UTF-8 oracle for verifying UTF-8 suffix maximality independently.
    fn utf8_suffix_oracle(text: &str, cap: usize) -> (String, bool) {
        if text.len() <= cap {
            return (text.to_string(), false);
        }
        let start = text
            .char_indices()
            .map(|(idx, _)| idx)
            .find(|&idx| text.len() - idx <= cap)
            .unwrap_or(text.len());
        (text[start..].to_string(), true)
    }

    // Explicit 4-continuation-byte check: at most 3 leading continuation bytes are skipped,
    // so the 4th is preserved as U+FFFD rather than silently dropped.
    let mut four_cont = TailBuffer::new(4);
    four_cont.push(&[b'x', 0x80, 0x80, 0x80, 0x80]);
    assert!(four_cont.buf.len() <= 4);
    assert_eq!(four_cont.snapshot(), ("\u{FFFD}".to_string(), true));

    let ascii = b"abcdefghijklmnop";
    let multibyte = "aé€🦀b€éa"; // 1 + 2 + 3 + 4 + 1 + 3 + 2 + 1 = 17 bytes
    let all_cont = [0x80u8; 16];
    let invalid_mix: [u8; 16] = [
        0xFF, 0xFF, b'a', b'b', b'c', 0x80, 0xFF, b'x', b'y', b'z', 0x80, 0x80, 0x80, 0x80, 0xFF,
        b'q',
    ];

    for cap in 0..=8 {
        for sample in [
            &ascii[..],
            &multibyte.as_bytes()[..16],
            &all_cont[..],
            &invalid_mix[..],
        ] {
            for len in 0..=16 {
                let input = &sample[..len];
                let expected = reference_tail(input, cap);
                if let Ok(utf8) = std::str::from_utf8(input) {
                    assert_eq!(expected, utf8_suffix_oracle(utf8, cap));
                }
                for split in 0..=len {
                    let mut tb = TailBuffer::new(cap);
                    tb.push(&input[..split]);
                    assert!(
                        tb.buf.len() <= cap,
                        "cap={cap} len={len} split={split} after chunk 1: buf.len()={}",
                        tb.buf.len()
                    );
                    tb.push(&input[split..]);
                    assert!(
                        tb.buf.len() <= cap,
                        "cap={cap} len={len} split={split} after chunk 2: buf.len()={}",
                        tb.buf.len()
                    );
                    let actual = tb.snapshot();
                    assert!(
                        actual.0.len() <= cap,
                        "cap={cap} len={len} split={split}: out.len()={}",
                        actual.0.len()
                    );
                    assert_eq!(
                        actual, expected,
                        "cap={cap} len={len} split={split} input={input:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn tail_buffer_keeps_untruncated_input() {
    let mut tb = TailBuffer::new(16);
    tb.push(b"hello ");
    tb.push(b"world");
    assert_eq!(tb.snapshot(), ("hello world".to_string(), false));
}

#[test]
fn tail_buffer_truncates_to_end_and_respects_utf8_boundaries() {
    let mut tb = TailBuffer::new(5);
    tb.push(b"hello");
    tb.push("🦀".as_bytes()); // 4 bytes: total 9 bytes -> last 5 bytes = "o🦀"
    assert_eq!(tb.snapshot(), ("o🦀".to_string(), true));

    // 4-byte emoji split at start of 4-byte buffer followed by 'b' -> keeps "b" cleanly.
    let mut tb2 = TailBuffer::new(4);
    tb2.push("a🦀b".as_bytes());
    let (out, truncated) = tb2.snapshot();
    assert!(truncated);
    assert!(out.len() <= 4);
    assert_eq!(out, "b");
}

#[test]
fn tail_buffer_handles_zero_capacity_and_invalid_utf8_bound() {
    let mut tb_zero = TailBuffer::new(0);
    tb_zero.push(b"abc");
    assert_eq!(tb_zero.snapshot(), (String::new(), true));

    let mut tb_zero_empty = TailBuffer::new(0);
    tb_zero_empty.push(b"");
    assert_eq!(tb_zero_empty.snapshot(), (String::new(), false));

    // Invalid byte expands to 3-byte U+FFFD; bound of 2 trims it to stay <= 2 bytes.
    let mut tb_invalid = TailBuffer::new(2);
    tb_invalid.push(&[b'a', 0xFF, b'z']);
    let (out, truncated) = tb_invalid.snapshot();
    assert!(truncated);
    assert!(out.len() <= 2);
    assert_eq!(out, "z");
}
