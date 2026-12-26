use crate::source::{newline_at, Span};

const BLOCK_BYTES: usize = 256;

#[derive(Clone, Copy)]
struct Position {
    line: usize,
    column: usize,
}

impl Position {
    fn advance(&mut self, bytes: &[u8], start: usize, end: usize) {
        for (index, &byte) in bytes[start..end].iter().enumerate() {
            if newline_at(bytes, start + index) {
                self.line += 1;
                self.column = 1;
            } else if byte & 0b1100_0000 != 0b1000_0000 {
                // A UTF-8 scalar contributes one column, even when its
                // bytes straddle a checkpoint.
                self.column += 1;
            }
        }
    }
}

// Keep the cost of each span bounded even for long lines and dense comments.
// Checkpoints are byte-based so the index stays small for every source.
pub(super) struct Positions<'a> {
    text: &'a str,
    checkpoints: Vec<Position>,
}

impl<'a> Positions<'a> {
    pub(super) fn new(text: &'a str) -> Self {
        let mut position = Position { line: 1, column: 1 };
        let mut checkpoints = Vec::with_capacity(text.len() / BLOCK_BYTES + 1);
        checkpoints.push(position);
        for start in (0..text.len() / BLOCK_BYTES * BLOCK_BYTES).step_by(BLOCK_BYTES) {
            position.advance(text.as_bytes(), start, start + BLOCK_BYTES);
            checkpoints.push(position);
        }
        Self { text, checkpoints }
    }

    pub(super) fn span(&self, start: usize, len: usize) -> Span {
        debug_assert!(self.text.is_char_boundary(start));
        let block = start / BLOCK_BYTES;
        let mut position = self.checkpoints[block];
        position.advance(self.text.as_bytes(), block * BLOCK_BYTES, start);
        Span {
            line: position.line,
            column: position.column,
            start,
            end: start + len,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_cr_and_crlf_across_checkpoint_count_once() {
        let text = format!("{}\r\n🌍\r  x", " ".repeat(BLOCK_BYTES - 1));
        let positions = Positions::new(&text);
        for (byte, line, column) in [(BLOCK_BYTES + 1, 2, 1), (BLOCK_BYTES + 8, 3, 3)] {
            let span = positions.span(byte, 0);
            assert_eq!((span.line, span.column), (line, column));
        }
    }

    #[test]
    fn checkpoints_match_single_spans_at_every_character_boundary() {
        let text = format!(
            "{}🌍e\u{301}{}\r\n🛰é",
            " ".repeat(BLOCK_BYTES - 2),
            " ".repeat(BLOCK_BYTES - 7)
        );
        for bytes in [
            text.as_str(),
            &text[..2 * BLOCK_BYTES],
            &text[..BLOCK_BYTES - 2],
        ] {
            let positions = Positions::new(bytes);
            for start in bytes.char_indices().map(|(i, _)| i).chain([bytes.len()]) {
                let expected = Span::at(bytes, start, 0);
                let actual = positions.span(start, 0);
                assert_eq!(
                    (actual.start, actual.end, actual.line, actual.column),
                    (expected.start, expected.end, expected.line, expected.column),
                    "byte {start}"
                );
            }
        }
    }
}
