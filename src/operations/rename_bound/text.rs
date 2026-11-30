//! Blanked code (strings and comments turned to spaces) with its brackets matched, read around
//! one occurrence at a time.

/// One file's code and every bracket pair in it.
pub(crate) struct Text<'a> {
    pub code: &'a str,
    /// Every matched bracket pair as `(open, close)`, sorted by `open`. A bracket left open runs to
    /// the end of the code.
    pairs: Vec<(usize, usize)>,
}

/// Whether `character` may continue a script identifier.
pub(crate) fn word_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_' || character == '$'
}

impl<'a> Text<'a> {
    pub(crate) fn new(code: &'a str) -> Self {
        let bytes = code.as_bytes();
        let mut stack: Vec<(u8, usize)> = Vec::new();
        let mut pairs = Vec::new();
        for (index, byte) in bytes.iter().enumerate() {
            match byte {
                b'(' | b'[' | b'{' => stack.push((*byte, index)),
                b')' | b']' | b'}' => {
                    let wanted = match byte {
                        b')' => b'(',
                        b']' => b'[',
                        _ => b'{',
                    };
                    if stack.last().is_some_and(|(open, _)| *open == wanted)
                        && let Some((_, at)) = stack.pop()
                    {
                        pairs.push((at, index));
                    }
                }
                _ => {}
            }
        }
        pairs.extend(stack.into_iter().map(|(_, at)| (at, bytes.len())));
        pairs.sort_unstable();
        Self { code, pairs }
    }

    /// Every bracket pair, sorted by its opening offset.
    pub(crate) fn pairs(&self) -> &[(usize, usize)] {
        &self.pairs
    }

    /// The byte at `at`, or `0` past the end.
    pub(crate) fn byte(&self, at: usize) -> u8 {
        self.code.as_bytes().get(at).copied().unwrap_or(0)
    }

    /// The innermost bracket pair around `at`.
    pub(crate) fn innermost(&self, at: usize) -> Option<(usize, usize)> {
        self.pairs
            .iter()
            .copied()
            .filter(|(open, close)| *open < at && at < *close)
            .max_by_key(|(open, _)| *open)
    }

    /// The offset of the bracket closing the one opening at `open`.
    pub(crate) fn close_of(&self, open: usize) -> Option<usize> {
        self.pairs
            .binary_search_by_key(&open, |(start, _)| *start)
            .ok()
            .and_then(|index| self.pairs.get(index))
            .map(|(_, close)| *close)
    }

    /// The offset of the bracket opening the one closing at `close`.
    pub(crate) fn open_of(&self, close: usize) -> Option<usize> {
        self.pairs
            .iter()
            .find(|(_, end)| *end == close)
            .map(|(open, _)| *open)
    }

    /// The code before `at`, trailing whitespace trimmed.
    pub(crate) fn head(&self, at: usize) -> &'a str {
        self.code[..at.min(self.code.len())].trim_end()
    }

    /// The code from `at` on, leading whitespace trimmed.
    pub(crate) fn tail(&self, at: usize) -> &'a str {
        self.code[at.min(self.code.len())..].trim_start()
    }

    /// Where the code after `at` resumes past whitespace.
    pub(crate) fn next_code(&self, at: usize) -> usize {
        self.code.len() - self.tail(at).len()
    }

    /// The identifier the trimmed code before `at` ends with; empty after punctuation.
    pub(crate) fn word_before(&self, at: usize) -> &'a str {
        let head = self.head(at);
        let start = head
            .char_indices()
            .rev()
            .take_while(|(_, character)| word_character(*character))
            .last()
            .map_or(head.len(), |(index, _)| index);
        &head[start..]
    }

    /// The identifier the code after `at` starts with, past whitespace; empty before punctuation.
    pub(crate) fn word_after(&self, at: usize) -> &'a str {
        let tail = self.tail(at);
        let end = tail
            .char_indices()
            .find(|(_, character)| !word_character(*character))
            .map_or(tail.len(), |(index, _)| index);
        &tail[..end]
    }

    /// Whether a line break separates `at` from the code before it.
    pub(crate) fn line_break_before(&self, at: usize) -> bool {
        let at = at.min(self.code.len());
        self.code[self.head(at).len()..at].contains('\n')
    }

    /// The offset where the physical line holding `at` starts.
    pub(crate) fn line_start(&self, at: usize) -> usize {
        self.code[..at.min(self.code.len())]
            .rfind('\n')
            .map_or(0, |index| index + 1)
    }

    /// The offset of the line break ending the physical line holding `at` (the code's length on
    /// the last line).
    pub(crate) fn line_end(&self, at: usize) -> usize {
        let at = at.min(self.code.len());
        self.code[at..]
            .find('\n')
            .map_or(self.code.len(), |index| at + index)
    }

    /// Whether `at` sits inside any bracket pair.
    pub(crate) fn bracketed(&self, at: usize) -> bool {
        self.innermost(at).is_some()
    }

    /// The first offset at or after `from` and before `limit` where `wanted` holds of a byte that
    /// no bracket pair opened at or after `from` encloses; bracket pairs are jumped over.
    pub(crate) fn scan_flat(
        &self,
        from: usize,
        limit: usize,
        wanted: impl Fn(usize, u8) -> bool,
    ) -> Option<usize> {
        let mut index = from;
        while index < limit.min(self.code.len()) {
            let byte = self.byte(index);
            if wanted(index, byte) {
                return Some(index);
            }
            if matches!(byte, b'(' | b'[' | b'{')
                && let Some(close) = self.close_of(index)
            {
                index = close + 1;
                continue;
            }
            if matches!(byte, b')' | b']' | b'}') {
                return None;
            }
            index += 1;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::Text;

    #[test]
    fn brackets_are_matched_and_read_around_an_offset() {
        let code = "f(a, [b, {c}]) + g(d";
        let text = Text::new(code);
        let c = code.find('c').unwrap_or_default();
        let around = text.innermost(c).unwrap_or_default();
        assert_eq!(text.byte(around.0), b'{', "{around:?}");
        assert!(text.bracketed(c));
        assert_eq!(text.close_of(1), Some(13));
        assert_eq!(text.open_of(13), Some(1));
        let d = code.find('d').unwrap_or_default();
        assert_eq!(text.innermost(d).map(|(_, close)| close), Some(code.len()));
        assert_eq!(text.word_before(code.find('(').unwrap_or_default()), "f");
        assert_eq!(text.word_after(14), "");
    }
}
