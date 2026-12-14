//! Streaming hashes used for executable, image and recording pins.

use std::io::{self, ErrorKind, Read};

use kit_oracle::{sha256, sha256_reader};

#[test]
fn the_digest_covers_only_the_remaining_bytes_through_eof() {
    let mut bytes = vec![b'a'; 1_000_007];
    bytes[..7].copy_from_slice(b"header!");
    let mut reader = io::Cursor::new(bytes);
    reader.set_position(7);
    // SHA-256 test vector for one million lower-case 'a' bytes.
    assert_eq!(
        sha256_reader(&mut reader).unwrap(),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
    assert_eq!(reader.position(), 1_000_007);
    assert_eq!(sha256_reader(reader).unwrap(), sha256(b""));
}

struct Fragmented<'a> {
    data: &'a [u8],
    interrupted: bool,
    fail_at_end: bool,
}

impl Read for Fragmented<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.data.is_empty() && self.fail_at_end {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        self.interrupted = !self.interrupted;
        if self.interrupted {
            return Err(ErrorKind::Interrupted.into());
        }
        let count = buf.len().min(37);
        self.data.read(&mut buf[..count])
    }
}

#[test]
fn short_reads_and_interruption_preserve_the_tail() {
    let input: Vec<u8> = (0..=255).cycle().take(131_079).collect();
    let stream = Fragmented {
        data: &input,
        interrupted: false,
        fail_at_end: false,
    };
    assert_eq!(sha256_reader(stream).unwrap(), sha256(&input));
}

#[test]
fn read_errors_never_return_a_valid_prefix_digest() {
    let stream = Fragmented {
        data: b"abc",
        interrupted: false,
        fail_at_end: true,
    };
    assert_eq!(
        sha256_reader(stream).unwrap_err().kind(),
        ErrorKind::UnexpectedEof
    );
}
