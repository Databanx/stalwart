/*
 * SPDX-FileCopyrightText: 2020 Stalwart Labs LLC <hello@stalw.art>
 *
 * SPDX-License-Identifier: AGPL-3.0-only OR LicenseRef-SEL
 */

use super::Language;
use crate::fold::fold_diacritics;
use std::{borrow::Cow, collections::VecDeque};

fn folded(word: &str) -> Cow<'_, str> {
    fold_diacritics(word).map_or(Cow::Borrowed(word), Cow::Owned)
}

fn escape_char(c: char, string: &mut String) {
    match c {
        '&' => string.push_str("&amp;"),
        '<' => string.push_str("&lt;"),
        '>' => string.push_str("&gt;"),
        '"' => string.push_str("&quot;"),
        '\n' | '\r' => string.push(' '),
        _ => string.push(c),
    }
}

fn escape_char_len(c: char) -> usize {
    match c {
        '&' => "&amp;".len(),
        '<' => "&lt;".len(),
        '>' => "&gt;".len(),
        '"' => "&quot;".len(),
        '\r' | '\n' => 1,
        _ => c.len_utf8(),
    }
}

const MAX_SNIPPET_LEN: usize = 255;
const MARK_LEN: usize = "<mark>".len() * 2;
const LEADING_CONTEXT_THRESHOLD: usize = 240;
const LEADING_CONTEXT_CHARS: usize = 40;
const LEADING_CONTEXT_WORDS: usize = 3;
const MAX_TOKEN_LEN: usize = 200;
const MAX_WINDOW_CAPACITY: usize = 64;

struct Term {
    offset: usize,
    len: usize,
}

struct SnippetWriter<'x> {
    text: &'x str,
    snippet: String,
    last_end: Option<usize>,
    stop_offset: usize,
}

enum Flow {
    Continue,
    Full,
}

pub fn generate_snippet(
    text: &str,
    needles: &[impl AsRef<str>],
    language: Language,
    is_exact: bool,
) -> Option<String> {
    let mut writer = SnippetWriter {
        text,
        snippet: String::new(),
        last_end: None,
        stop_offset: usize::MAX,
    };
    let tokens = language.tokenize_text(text, MAX_TOKEN_LEN);
    // Accents are ignored when highlighting, as they are by the search index.
    let needles = needles
        .iter()
        .map(|needle| folded(needle.as_ref()).into_owned())
        .collect::<Vec<_>>();

    if is_exact {
        if needles.is_empty() {
            return None;
        }
        let mut window = VecDeque::with_capacity(needles.len().min(MAX_WINDOW_CAPACITY));
        for token in tokens {
            if window.len() == needles.len() {
                window.pop_front();
            }
            window.push_back(token);
            if window.len() < needles.len() {
                continue;
            }
            if window
                .front()
                .is_some_and(|first| first.from >= writer.stop_offset)
            {
                break;
            }
            if needles
                .iter()
                .zip(&window)
                .all(|(needle, token)| needle.as_str() == folded(&token.word))
            {
                for token in &window {
                    if let Flow::Full = writer.push(Term {
                        offset: token.from,
                        len: token.to - token.from,
                    })? {
                        return Some(writer.snippet);
                    }
                }
            }
        }
    } else {
        for token in tokens {
            if token.from >= writer.stop_offset {
                break;
            }
            if needles.iter().any(|needle| {
                let word = folded(&token.word);
                needle.as_str() == word || needle.len() > 2 && word.contains(needle.as_str())
            }) && let Flow::Full = writer.push(Term {
                offset: token.from,
                len: token.to - token.from,
            })? {
                return Some(writer.snippet);
            }
        }
    }

    writer.finish()
}

impl SnippetWriter<'_> {
    fn push(&mut self, term: Term) -> Option<Flow> {
        match self.last_end {
            Some(end) => {
                if let Flow::Full = self.write_gap(end, term.offset)? {
                    return Some(Flow::Full);
                }
            }
            None => self.write_leading_context(term.offset)?,
        }

        if self.snippet.len() + MARK_LEN + term.len + 1 > MAX_SNIPPET_LEN {
            return Some(Flow::Full);
        }

        let end = term.offset + term.len;
        self.snippet.push_str("<mark>");
        self.snippet.push_str(self.text.get(term.offset..end)?);
        self.snippet.push_str("</mark>");
        self.last_end = Some(end);
        self.stop_offset = self.overflow_offset(end);

        Some(Flow::Continue)
    }

    fn finish(mut self) -> Option<String> {
        let end = self.last_end?;
        self.write_gap(end, self.text.len())?;
        Some(self.snippet)
    }

    fn write_leading_context(&mut self, start_offset: usize) -> Option<()> {
        self.snippet
            .reserve(self.text.len().min(MAX_SNIPPET_LEN + 1));

        if start_offset > 0 {
            let mut word_count = 0;
            let mut from_offset = 0;
            let mut last_is_space = false;

            if self.text.len() > LEADING_CONTEXT_THRESHOLD {
                for (pos, char) in self.text.get(0..start_offset)?.char_indices().rev() {
                    if char.is_whitespace() {
                        if !last_is_space {
                            word_count += 1;
                            if word_count == LEADING_CONTEXT_WORDS {
                                break;
                            }
                            last_is_space = true;
                        }
                    } else {
                        last_is_space = false;
                    }
                    from_offset = pos;
                    if start_offset - from_offset >= LEADING_CONTEXT_CHARS {
                        break;
                    }
                }
            }

            last_is_space = false;
            for char in self.text.get(from_offset..start_offset)?.chars() {
                if !char.is_whitespace() {
                    last_is_space = false;
                } else {
                    if last_is_space {
                        continue;
                    }
                    last_is_space = true;
                }
                escape_char(char, &mut self.snippet);
            }
        }

        Some(())
    }

    fn write_gap(&mut self, from: usize, to: usize) -> Option<Flow> {
        let mut last_is_space = false;
        for char in self.text.get(from..to)?.chars() {
            if !char.is_whitespace() {
                last_is_space = false;
            } else {
                if last_is_space {
                    continue;
                }
                last_is_space = true;
            }

            if self.snippet.len() + escape_char_len(char) <= MAX_SNIPPET_LEN {
                escape_char(char, &mut self.snippet);
            } else {
                return Some(Flow::Full);
            }
        }

        Some(Flow::Continue)
    }

    fn overflow_offset(&self, from: usize) -> usize {
        let Some(rest) = self.text.get(from..) else {
            return usize::MAX;
        };
        let mut len = self.snippet.len();
        let mut last_is_space = false;
        for (pos, char) in rest.char_indices() {
            if !char.is_whitespace() {
                last_is_space = false;
            } else {
                if last_is_space {
                    continue;
                }
                last_is_space = true;
            }
            len += escape_char_len(char);
            if len > MAX_SNIPPET_LEN {
                return from + pos;
            }
        }
        usize::MAX
    }
}

#[cfg(all(test, stalwart_tests))]
#[rustfmt::skip]
#[path = "../../../../../stalwart-tests/unit/nlp/src/language/search_snippet/tests.rs"]
mod tests;

#[cfg(test)]
mod accent_tests {
    use super::*;

    #[test]
    fn highlights_regardless_of_accents() {
        let snippet = generate_snippet(
            "Contrato de locação",
            &["locacao"],
            Language::Portuguese,
            false,
        );
        assert_eq!(snippet.as_deref(), Some("Contrato de <mark>locação</mark>"));
        let snippet = generate_snippet(
            "contrato de locacao",
            &["locação"],
            Language::Portuguese,
            false,
        );
        assert_eq!(snippet.as_deref(), Some("contrato de <mark>locacao</mark>"));
        let snippet = generate_snippet("nota fiscal", &["fiscal"], Language::Portuguese, false);
        assert_eq!(snippet.as_deref(), Some("nota <mark>fiscal</mark>"));
    }
}
