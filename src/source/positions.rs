use super::{newline_at, Form, Span};
use std::cell::OnceCell;

const BLOCK_BYTES: usize = 256;

#[derive(Clone, Copy)]
struct Position {
    line: usize,
    column: usize,
}

impl Position {
    fn advance<const UTF16: bool>(&mut self, bytes: &[u8], start: usize, end: usize) {
        for (index, &byte) in bytes[start..end].iter().enumerate() {
            if newline_at(bytes, start + index) {
                self.line += 1;
                self.column = 1;
            } else if byte & 0b1100_0000 != 0b1000_0000 {
                // Count a scalar at its leading byte even when it straddles
                // a checkpoint. Only four-byte scalars need a surrogate pair.
                self.column += 1 + usize::from(UTF16 && byte >= 0xf0);
            }
        }
    }
}

// Keep the cost of each span bounded even for long lines and dense comments.
// Checkpoints are byte-based so the index stays small for every source.
pub(crate) struct PositionIndex<'a, const UTF16: bool> {
    text: &'a str,
    checkpoints: OnceCell<Vec<Position>>,
}

pub(crate) type Positions<'a> = PositionIndex<'a, false>;
pub(super) type EditorPositions<'a> = PositionIndex<'a, true>;

impl<'a, const UTF16: bool> PositionIndex<'a, UTF16> {
    // Plain WAT without annotations needs no source index. Build it only
    // when the compiler or a source tool actually requests a position.
    pub(crate) fn new(text: &'a str) -> Self {
        Self {
            text,
            checkpoints: OnceCell::new(),
        }
    }

    fn index(&self) -> Vec<Position> {
        let text = self.text;
        let mut position = Position { line: 1, column: 1 };
        let mut checkpoints = Vec::with_capacity(text.len() / BLOCK_BYTES + 1);
        checkpoints.push(position);
        for start in (0..text.len() / BLOCK_BYTES * BLOCK_BYTES).step_by(BLOCK_BYTES) {
            position.advance::<UTF16>(text.as_bytes(), start, start + BLOCK_BYTES);
            checkpoints.push(position);
        }
        checkpoints
    }

    fn at(&self, start: usize) -> Position {
        debug_assert!(self.text.is_char_boundary(start));
        let block = start / BLOCK_BYTES;
        let mut position = if block == 0 {
            Position { line: 1, column: 1 }
        } else {
            self.checkpoints.get_or_init(|| self.index())[block]
        };
        position.advance::<UTF16>(self.text.as_bytes(), block * BLOCK_BYTES, start);
        position
    }
}

impl EditorPositions<'_> {
    pub(super) fn coordinates(&self, at: usize) -> (usize, usize) {
        let position = self.at(at);
        (position.line - 1, position.column - 1)
    }
}

impl Positions<'_> {
    pub(super) fn form_span(&self, form: &Form<'_>) -> Span {
        self.span(form.start, form.text.len())
    }

    pub(crate) fn span(&self, start: usize, len: usize) -> Span {
        let position = self.at(start);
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
            let editor = EditorPositions::new(bytes);
            for start in bytes.char_indices().map(|(i, _)| i).chain([bytes.len()]) {
                let expected = Span::at(bytes, start, 0);
                let (line, prefix) = super::super::line_prefix(bytes, start);
                assert_eq!(
                    editor.coordinates(start),
                    (line, prefix.encode_utf16().count())
                );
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
