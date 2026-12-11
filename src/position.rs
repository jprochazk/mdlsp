use lsp_types::{Position, PositionEncodingKind, Range};

/// Controls how LSP character columns map to byte offsets in a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16,
    Utf32,
}

impl Encoding {
    /// Selects the preferred encoding offered by the client, defaulting to UTF-16.
    pub fn negotiate(client_encodings: Option<&[PositionEncodingKind]>) -> Self {
        let Some(encodings) = client_encodings else {
            return Self::Utf16;
        };
        if encodings.contains(&PositionEncodingKind::UTF8) {
            Self::Utf8
        } else if encodings.contains(&PositionEncodingKind::UTF32) {
            Self::Utf32
        } else {
            Self::Utf16
        }
    }

    /// Converts this encoding to its LSP capability representation.
    pub fn to_lsp(self) -> PositionEncodingKind {
        match self {
            Self::Utf8 => PositionEncodingKind::UTF8,
            Self::Utf16 => PositionEncodingKind::UTF16,
            Self::Utf32 => PositionEncodingKind::UTF32,
        }
    }
}

/// Maps between byte offsets and LSP line/character positions.
#[derive(Debug, Clone)]
pub struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    /// Builds a line index from the given document text.
    pub fn new(text: &str) -> Self {
        let mut line_starts = vec![0];
        for (idx, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self { line_starts }
    }

    /// Returns the number of lines in the document.
    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// Converts a byte offset into an LSP `Position`.
    pub fn offset_to_position(&self, text: &str, offset: usize, encoding: Encoding) -> Position {
        let clamped = offset.min(text.len());
        let line = match self.line_starts.binary_search(&clamped) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let line_start = self.line_starts[line];
        let prefix = &text[line_start..clamped];
        let character = match encoding {
            Encoding::Utf8 => prefix.len(),
            Encoding::Utf16 => prefix.encode_utf16().count(),
            Encoding::Utf32 => prefix.chars().count(),
        };
        Position::new(line as u32, character as u32)
    }

    /// Converts an LSP `Position` into a byte offset.
    pub fn position_to_offset(&self, text: &str, pos: Position, encoding: Encoding) -> Option<usize> {
        let line = pos.line as usize;
        let line_start = *self.line_starts.get(line)?;
        let line_end = self
            .line_starts
            .get(line + 1)
            .copied()
            .unwrap_or(text.len());
        let line_text = &text[line_start..line_end];
        let line_content = line_text.trim_end_matches(['\r', '\n']);

        let target = pos.character as usize;
        let col_byte = match encoding {
            Encoding::Utf8 => {
                let mut byte = target.min(line_content.len());
                while byte > 0 && !line_content.is_char_boundary(byte) {
                    byte -= 1;
                }
                byte
            }
            Encoding::Utf16 => {
                let mut units = 0;
                let mut byte = line_content.len();
                for (idx, ch) in line_content.char_indices() {
                    if units >= target {
                        byte = idx;
                        break;
                    }
                    units += ch.len_utf16();
                }
                byte
            }
            Encoding::Utf32 => line_content
                .char_indices()
                .nth(target)
                .map(|(idx, _)| idx)
                .unwrap_or(line_content.len()),
        };

        Some(line_start + col_byte)
    }

    /// Converts a byte range into an LSP `Range`.
    pub fn byte_range_to_lsp(
        &self,
        text: &str,
        range: std::ops::Range<usize>,
        encoding: Encoding,
    ) -> Range {
        Range::new(
            self.offset_to_position(text, range.start, encoding),
            self.offset_to_position(text, range.end, encoding),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_utf8_utf16_and_utf32_positions() {
        let text = "a🦀b\nsecond\n";
        let idx = LineIndex::new(text);
        // '🦀' is 4 UTF-8 bytes, 2 UTF-16 code units, and 1 UTF-32 scalar value.
        let b_offset = text.find('b').unwrap();

        assert_eq!(
            idx.offset_to_position(text, b_offset, Encoding::Utf8),
            Position::new(0, 5)
        );
        assert_eq!(
            idx.offset_to_position(text, b_offset, Encoding::Utf16),
            Position::new(0, 3)
        );
        assert_eq!(
            idx.offset_to_position(text, b_offset, Encoding::Utf32),
            Position::new(0, 2)
        );

        assert_eq!(
            idx.position_to_offset(text, Position::new(0, 5), Encoding::Utf8),
            Some(b_offset)
        );
        assert_eq!(
            idx.position_to_offset(text, Position::new(0, 3), Encoding::Utf16),
            Some(b_offset)
        );
        assert_eq!(
            idx.position_to_offset(text, Position::new(0, 2), Encoding::Utf32),
            Some(b_offset)
        );
    }
}
