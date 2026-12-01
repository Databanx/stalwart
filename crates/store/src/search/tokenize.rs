/*
 * SPDX-FileCopyrightText: 2020 Stalwart Labs LLC <hello@stalw.art>
 *
 * SPDX-License-Identifier: AGPL-3.0-only OR LicenseRef-SEL
 */

use crate::backend::MAX_TOKEN_LENGTH;
use nlp::{
    fold::{fold_diacritics, reaccent_portuguese},
    language::{
        Language,
        stemmer::{Stemmer, stem_word},
    },
    tokenizers::{space::SpaceTokenizer, word::WordTokenizer},
};
use std::borrow::Cow;
use utils::cheeky_hash::CheekyHash;

pub struct QueryToken<'x> {
    pub word: Cow<'x, str>,
    pub stem: Option<Cow<'x, str>>,
    /// The word without diacritics, only when it differs from `word`.
    pub folded: Option<String>,
    /// The stem of `folded` (not of `word`), only when it differs from `folded`.
    pub folded_stem: Option<String>,
    /// For Portuguese words typed without accents, the stem of the accented
    /// spelling of -ção/-ções/-ões endings (the stemmer only knows those).
    pub reaccented_stem: Option<String>,
}

impl<'x> QueryToken<'x> {
    fn new(word: Cow<'x, str>, stem: Option<Cow<'x, str>>, language: Language, fold: bool) -> Self {
        let folded = if fold { fold_diacritics(&word) } else { None };
        let folded_stem = folded
            .as_deref()
            .and_then(|folded| stem_word(folded, language));
        let reaccented_stem = if language == Language::Portuguese && folded.is_none() {
            reaccent_portuguese(&word).and_then(|word| stem_word(&word, language))
        } else {
            None
        };
        QueryToken {
            word,
            stem,
            folded,
            folded_stem,
            reaccented_stem,
        }
    }
}

pub fn tokenize<'x>(text: &'x str, language: Language, mut cb: impl FnMut(QueryToken<'x>) -> bool) {
    match language {
        Language::None => {
            for word in SpaceTokenizer::new(text, MAX_TOKEN_LENGTH) {
                if !cb(QueryToken::new(word, None, language, true)) {
                    return;
                }
            }
        }
        Language::Unknown => {
            for token in WordTokenizer::new(text, MAX_TOKEN_LENGTH) {
                if !cb(QueryToken::new(token.word, None, language, true)) {
                    return;
                }
            }
        }
        _ => {
            for token in Stemmer::new(text, language, MAX_TOKEN_LENGTH) {
                if !cb(QueryToken::new(
                    token.word,
                    token.stemmed_word,
                    language,
                    true,
                )) {
                    return;
                }
            }
        }
    }
}

pub(crate) fn stem_term(stem: &str, buf: &mut String) -> CheekyHash {
    buf.clear();
    buf.push_str(stem);
    buf.push('*');
    CheekyHash::new(buf.as_bytes())
}

pub(crate) fn key_value_term(key: &str, value: &str, buf: &mut String) -> CheekyHash {
    buf.clear();
    buf.push_str(key);
    buf.push(' ');
    buf.push_str(value);
    CheekyHash::new(buf.as_bytes())
}

pub(crate) fn integer_term(value: u64) -> CheekyHash {
    CheekyHash::new(&value.to_be_bytes()[std::cmp::min(7, value.leading_zeros() as usize / 8)..])
}

#[inline(always)]
pub(crate) fn zigzag(value: i64) -> u64 {
    (value.wrapping_shl(1) ^ (value >> 63)) as u64
}

#[cfg(all(test, stalwart_tests))]
#[rustfmt::skip]
#[path = "../../../../../stalwart-tests/unit/store/src/search/tokenize/tests.rs"]
mod tests;
