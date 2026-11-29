//! Heredocs: the lines of a shell or Terraform `<<WORD` string, which the tokenizer reads as code.
//!
//! A heredoc's body is its value, and its terminator ends it only where the language looks for
//! it: in a shell at column zero (`<<-WORD` strips leading tabs), in Terraform after any
//! indentation. Moving either line changes the string or leaves it open to the end of the file
//! (`bash -n`: "here-document delimited by end-of-file"), so [`super::indent`] keeps those lines
//! where the content has them, as it keeps the lines of a multi-line string literal.

use std::collections::{BTreeSet, VecDeque};
use weavatrix_parse::{Language, Token, TokenKind};

/// Where a heredoc's terminator may stand on its line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// The line is exactly the word: a shell's `<<WORD`.
    Exact,
    /// The line is the word after leading tabs: a shell's `<<-WORD`.
    AfterTabs,
    /// The line is the word after any spaces and tabs: Terraform's `<<WORD` and `<<-WORD`.
    AfterIndentation,
}

/// One `<<WORD`, on the line it opens on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Opener {
    line: usize,
    word: String,
    ending: Ending,
}

impl Opener {
    fn ends_at(&self, line: &str) -> bool {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let rest = match self.ending {
            Ending::Exact => line,
            Ending::AfterTabs => line.trim_start_matches('\t'),
            Ending::AfterIndentation => line.trim_matches([' ', '\t']),
        };
        rest == self.word
    }
}

/// The indices of the lines of `content` that are a heredoc's body or its terminator. A heredoc
/// that never ends takes every line after its opener.
pub(super) fn lines(
    content: &str,
    tokens: &[Token],
    language: Option<Language>,
) -> BTreeSet<usize> {
    let mut inside = BTreeSet::new();
    let Some(language) =
        language.filter(|language| matches!(language, Language::Bash | Language::Terraform))
    else {
        return inside;
    };
    let mut openers = openers(content, tokens, language).into_iter().peekable();
    let mut pending = VecDeque::<Opener>::new();
    for (index, line) in content.split('\n').enumerate() {
        if let Some(open) = pending.front() {
            inside.insert(index);
            if open.ends_at(line) {
                pending.pop_front();
            }
            // A `<<` inside a heredoc's body is its text, not another heredoc.
            while openers.next_if(|opener| opener.line <= index).is_some() {}
            continue;
        }
        while let Some(opener) = openers.next_if(|opener| opener.line <= index) {
            pending.push_back(opener);
        }
    }
    inside
}

/// Every `<<WORD` the tokenizer leaves as code, in order: not inside a string or a comment, not a
/// here-string `<<<`, and in a shell not a shift inside `(( ... ))`.
fn openers(content: &str, tokens: &[Token], language: Language) -> Vec<Opener> {
    let line_starts = std::iter::once(0)
        .chain(content.match_indices('\n').map(|(index, _)| index + 1))
        .collect::<Vec<_>>();
    tokens
        .iter()
        .filter(|token| {
            token.kind == TokenKind::Punctuation && token.text(content).starts_with('<')
        })
        .filter_map(|token| {
            let after = content.get(token.start..)?.strip_prefix("<<")?;
            let before = content.get(..token.start)?;
            if after.starts_with('<') || before.ends_with('<') {
                return None;
            }
            let line = line_starts
                .partition_point(|start| *start <= token.start)
                .saturating_sub(1);
            let on_line = content.get(*line_starts.get(line)?..token.start)?;
            if language == Language::Bash && in_arithmetic(on_line) {
                return None;
            }
            let (word, ending) = word_after(after, language)?;
            Some(Opener { line, word, ending })
        })
        .collect()
}

/// Whether a shell line has an `((` open before this point: `$(( 1 << n ))` shifts.
fn in_arithmetic(before: &str) -> bool {
    before.matches("((").count() > before.matches("))").count()
}

/// The terminator a heredoc opener names, its quotes and backslashes removed, and where it may
/// stand.
fn word_after(after: &str, language: Language) -> Option<(String, Ending)> {
    let (dash, rest) = match after.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, after),
    };
    let rest = if language == Language::Bash {
        rest.trim_start_matches([' ', '\t'])
    } else {
        rest
    };
    let raw = rest
        .split(|character: char| character.is_whitespace() || ";|&()<>".contains(character))
        .next()?;
    let word = raw
        .chars()
        .filter(|character| !matches!(character, '\'' | '"' | '\\'))
        .collect::<String>();
    if word.is_empty() {
        return None;
    }
    let ending = match (language, dash) {
        (Language::Terraform, _) => Ending::AfterIndentation,
        (_, true) => Ending::AfterTabs,
        (_, false) => Ending::Exact,
    };
    Some((word, ending))
}

#[cfg(test)]
mod tests {
    use super::lines;
    use weavatrix_parse::{Language, tokenize};

    fn heredoc_lines(content: &str, language: Language) -> Vec<usize> {
        lines(content, &tokenize(content, language), Some(language))
            .into_iter()
            .collect()
    }

    #[test]
    fn a_shell_heredoc_runs_to_its_terminator_at_column_zero() {
        let content = "greet() {\n    cat <<EOF\nhello\n    EOF\nEOF\n    echo after\n}";
        assert_eq!(heredoc_lines(content, Language::Bash), [2, 3, 4]);
        let content = "f() {\n\tcat <<-'END' | sort\n\tb\n\ta\n\tEND\n}\r\n";
        assert_eq!(heredoc_lines(content, Language::Bash), [2, 3, 4]);
        let content = "cat <<A <<\"B\"\na\nA\nb\nB\necho done\n";
        assert_eq!(heredoc_lines(content, Language::Bash), [1, 2, 3, 4]);
    }

    #[test]
    fn a_shift_a_here_string_or_a_quoted_marker_is_no_heredoc() {
        let content = "x=$(( 1 << n ))\ncat <<< \"$x\"\necho '<<EOF'\n# <<EOF\nnext\n";
        assert!(heredoc_lines(content, Language::Bash).is_empty());
        assert!(heredoc_lines("a << b\nc\n", Language::Rust).is_empty());
    }

    #[test]
    fn a_terraform_heredoc_may_end_indented() {
        let content = "locals {\n  text = <<-EOT\n    hello\n    EOT\n  other = 1\n}\n";
        assert_eq!(heredoc_lines(content, Language::Terraform), [2, 3]);
    }

    #[test]
    fn a_heredoc_that_never_ends_takes_the_rest() {
        assert_eq!(heredoc_lines("cat <<EOF\na\nb", Language::Bash), [1, 2]);
    }
}
