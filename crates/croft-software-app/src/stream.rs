//! What croft writes, cut into what the terminal emulator reads and what it
//! has no notion of: pictures (the kitty graphics protocol, in APC strings)
//! and the marks around a frame (DEC mode 2026).

/// One piece of croft's output, in order.
#[derive(Debug, PartialEq, Eq)]
pub enum Piece<'a> {
    /// For the terminal emulator.
    Text(&'a [u8]),
    /// The inside of an APC string.
    Apc(Vec<u8>),
    /// A frame begins (`true`) or is whole.
    Frame(bool),
}

const FRAME: &[u8] = b"\x1b[?2026";
/// The longest APC string kept: a picture comes in pieces of 4 KB.
const APC_CAP: usize = 1 << 20;

/// Cuts a stream that arrives in chunks of any length.
#[derive(Default)]
pub struct Splitter {
    /// Bytes that may yet be the start of one of the marks.
    held: Vec<u8>,
    apc: Option<Vec<u8>>,
}

impl Splitter {
    pub fn feed(&mut self, bytes: &[u8], mut out: impl FnMut(Piece)) {
        let joined;
        let bytes = if self.held.is_empty() {
            bytes
        } else {
            self.held.extend_from_slice(bytes);
            joined = std::mem::take(&mut self.held);
            &joined[..]
        };
        // `from..at` is text seen and not handed on yet.
        let (mut from, mut at) = (0, 0);
        while at < bytes.len() {
            if let Some(apc) = self.apc.as_mut() {
                match end_of_string(&bytes[at..]) {
                    End::At { len, skip } => {
                        apc.extend_from_slice(&bytes[at..at + len]);
                        out(Piece::Apc(self.apc.take().unwrap_or_default()));
                        at += len + skip;
                        from = at;
                    }
                    End::NotYet { len } => {
                        if apc.len() < APC_CAP {
                            apc.extend_from_slice(&bytes[at..at + len]);
                        }
                        self.held = bytes[at + len..].to_vec();
                        return;
                    }
                }
                continue;
            }
            let Some(esc) = bytes[at..].iter().position(|&b| b == 0x1b) else {
                break;
            };
            at += esc;
            let rest = &bytes[at..];
            if rest.starts_with(b"\x1b_") {
                if from < at {
                    out(Piece::Text(&bytes[from..at]));
                }
                self.apc = Some(Vec::new());
                at += 2;
                from = at;
            } else if rest.starts_with(FRAME) && rest.len() > FRAME.len() {
                let begins = match rest[FRAME.len()] {
                    b'h' => true,
                    b'l' => false,
                    _ => {
                        at += 1;
                        continue;
                    }
                };
                if from < at {
                    out(Piece::Text(&bytes[from..at]));
                }
                out(Piece::Frame(begins));
                at += FRAME.len() + 1;
                from = at;
            } else if FRAME.starts_with(rest) {
                // It ends in the middle of what may be a mark.
                if from < at {
                    out(Piece::Text(&bytes[from..at]));
                }
                self.held = rest.to_vec();
                return;
            } else {
                at += 1;
            }
        }
        if from < bytes.len() {
            out(Piece::Text(&bytes[from..]));
        }
    }
}

enum End {
    /// The string ends after `len` bytes, by a terminator of `skip`.
    At { len: usize, skip: usize },
    /// No end yet; `len` bytes are surely inside.
    NotYet { len: usize },
}

fn end_of_string(bytes: &[u8]) -> End {
    for (i, &b) in bytes.iter().enumerate() {
        match (b, bytes.get(i + 1)) {
            (0x1b, Some(b'\\')) => return End::At { len: i, skip: 2 },
            (0x1b, None) => return End::NotYet { len: i },
            // Any other escape cancels the string, and is read itself.
            (0x1b, Some(_)) => return End::At { len: i, skip: 0 },
            (0x9c, _) => return End::At { len: i, skip: 1 },
            _ => {}
        }
    }
    End::NotYet { len: bytes.len() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(chunks: &[&[u8]]) -> Vec<String> {
        let mut splitter = Splitter::default();
        let mut out: Vec<String> = Vec::new();
        for chunk in chunks {
            splitter.feed(chunk, |piece| {
                let said = match piece {
                    Piece::Text(t) => format!("t:{}", String::from_utf8_lossy(t)),
                    Piece::Apc(a) => format!("a:{}", String::from_utf8_lossy(&a)),
                    Piece::Frame(on) => format!("f:{on}"),
                };
                match (out.last_mut(), said.strip_prefix("t:")) {
                    (Some(last), Some(more)) if last.starts_with("t:") => last.push_str(more),
                    _ => out.push(said),
                }
            });
        }
        out
    }

    /// The pieces are the same wherever the stream is cut in two.
    #[test]
    fn pictures_and_frames_come_apart_at_any_cut() {
        let stream = b"ab\x1b[?2026h\x1b[1mX\x1b_Ga=T;QUJD\x1b\\Y\x1b[?2026l\x1b[?25h";
        let want = [
            "t:ab",
            "f:true",
            "t:\x1b[1mX",
            "a:Ga=T;QUJD",
            "t:Y",
            "f:false",
            "t:\x1b[?25h",
        ];
        assert_eq!(cut(&[stream]), want);
        for i in 0..stream.len() {
            assert_eq!(cut(&[&stream[..i], &stream[i..]]), want, "cut at {i}");
        }
        let bytes: Vec<&[u8]> = stream.chunks(1).collect();
        assert_eq!(cut(&bytes), want);
    }
}
