use std::io::{self, Write};

/// Decoded a chunk at a time, so that an image's bytes are never held beside its text.
const CHUNK: usize = 64 << 10;

pub fn decode(text: &[u8], out: &mut impl Write) -> io::Result<()> {
    if !text.len().is_multiple_of(4) {
        return Err(invalid());
    }
    let quads = text.len() / 4;
    let mut bytes = Vec::with_capacity(CHUNK + 3);
    for (index, quad) in text.as_chunks::<4>().0.iter().enumerate() {
        // Only the last group may end in padding, one or two `=`.
        let padding = match quad {
            _ if index + 1 < quads => 0,
            [.., b'=', b'='] => 2,
            [.., b'='] => 1,
            _ => 0,
        };
        let mut group = 0u32;
        for &letter in &quad[..4 - padding] {
            group = group << 6 | u32::from(six_bits(letter).ok_or_else(invalid)?);
        }
        group <<= 6 * padding;
        bytes.extend_from_slice(&group.to_be_bytes()[1..4 - padding]);
        if bytes.len() >= CHUNK {
            out.write_all(&bytes)?;
            bytes.clear();
        }
    }
    out.write_all(&bytes)
}

const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let mut padded = [0; 4];
        padded[1..=group.len()].copy_from_slice(group);
        let bits = u32::from_be_bytes(padded);
        for letter in 0..4 {
            text.push(match letter <= group.len() {
                true => char::from(LETTERS[(bits >> (18 - 6 * letter) & 63) as usize]),
                false => '=',
            });
        }
    }
    text
}

fn six_bits(letter: u8) -> Option<u8> {
    match letter {
        b'A'..=b'Z' => Some(letter - b'A'),
        b'a'..=b'z' => Some(letter - b'a' + 26),
        b'0'..=b'9' => Some(letter - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the text is no padded base64")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(text: &str) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        decode(text.as_bytes(), &mut out).map(|()| out)
    }

    #[test]
    fn the_vectors_of_rfc_4648_are_encoded() {
        for (bytes, text) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode(bytes), text);
        }
    }

    #[test]
    fn every_byte_encoded_is_decoded_back() {
        let bytes: Vec<u8> = (0..=255).chain((0..=255).rev()).collect();

        assert_eq!(decoded(&encode(&bytes)).unwrap(), bytes);
    }

    #[test]
    fn the_vectors_of_rfc_4648_are_decoded() {
        for (text, bytes) in [
            ("", &b""[..]),
            ("Zg==", b"f"),
            ("Zm8=", b"fo"),
            ("Zm9v", b"foo"),
            ("Zm9vYg==", b"foob"),
            ("Zm9vYmE=", b"fooba"),
            ("Zm9vYmFy", b"foobar"),
        ] {
            assert_eq!(decoded(text).unwrap(), bytes, "{text}");
        }
    }

    #[test]
    fn every_byte_and_every_letter_of_the_alphabet_are_decoded() {
        let text = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4vMDEyMzQ1Njc4OTo7PD0+\
                    P0BBQkNERUZHSElKS0xNTk9QUVJTVFVWV1hZWltcXV5fYGFiY2RlZmdoaWprbG1ub3BxcnN0dXZ3eHl6e3x9\
                    fn+AgYKDhIWGh4iJiouMjY6PkJGSk5SVlpeYmZqbnJ2en6ChoqOkpaanqKmqq6ytrq+wsbKztLW2t7i5uru8\
                    vb6/wMHCw8TFxsfIycrLzM3Oz9DR0tPU1dbX2Nna29zd3t/g4eLj5OXm5+jp6uvs7e7v8PHy8/T19vf4+fr7\
                    /P3+/w==";

        assert_eq!(decoded(text).unwrap(), (0..=255).collect::<Vec<u8>>());
    }

    #[derive(Default)]
    struct Counted {
        bytes: Vec<u8>,
        writes: usize,
    }

    impl Write for Counted {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            self.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_text_is_written_a_chunk_at_a_time_not_a_group_at_a_time() {
        let mut out = Counted::default();

        decode("Zm9v".repeat(1000).as_bytes(), &mut out).unwrap();

        assert_eq!(out.bytes, b"foo".repeat(1000));
        assert_eq!(out.writes, 1);
    }

    #[test]
    fn a_text_longer_than_a_chunk_is_decoded_whole() {
        let text = "Zm9v".repeat(CHUNK);

        assert_eq!(decoded(&text).unwrap(), b"foo".repeat(CHUNK));
    }

    #[test]
    fn a_text_that_is_no_padded_base64_is_refused_as_invalid_data() {
        for text in [
            "Zg",
            "Zg=",
            "Zm9",
            "Z===",
            "====",
            "Zg==Zm9v",
            "Zm=v",
            "Zm9v\n",
            "Zm9v YmFy",
            "Zm-v",
            "Zm_v",
            "Zm9vé===",
        ] {
            let err = decoded(text).unwrap_err();

            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{text:?}");
        }
    }
}
