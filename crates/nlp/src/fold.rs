/*
 * SPDX-FileCopyrightText: 2020 Stalwart Labs LLC <hello@stalw.art>
 *
 * SPDX-License-Identifier: AGPL-3.0-only OR LicenseRef-SEL
 */

use unicode_normalization::UnicodeNormalization;

/// Removes the diacritical marks of Latin letters ("locação" -> "locacao").
///
/// Returns `None` when the text has nothing to fold. Only Latin letters are
/// decomposed: other scripts (Hangul, kana, Cyrillic…) are left untouched,
/// since decomposing them would change their meaning.
pub fn fold_diacritics(text: &str) -> Option<String> {
    if !text.chars().any(is_latin_accented) {
        return None;
    }
    let mut folded = String::with_capacity(text.len());
    let mut changed = false;
    for ch in text.chars() {
        if is_latin_accented(ch) {
            for part in std::iter::once(ch).nfd() {
                if is_combining_mark(part) {
                    changed = true;
                } else {
                    folded.push(part);
                }
            }
        } else {
            folded.push(ch);
        }
    }
    (changed && !folded.is_empty()).then_some(folded)
}

#[inline]
fn is_latin_accented(ch: char) -> bool {
    matches!(ch as u32, 0x00C0..=0x024F | 0x1E00..=0x1EFF)
}

/// Restores the accents of the Portuguese suffixes that the Snowball stemmer
/// only recognises with accents ("informacoes" -> "informações"), so that a
/// query typed without accents still gets the stem of the accented form.
pub fn reaccent_portuguese(word: &str) -> Option<String> {
    if !word.is_ascii() {
        return None;
    }
    [("coes", "ções"), ("cao", "ção"), ("oes", "ões")]
        .iter()
        .find_map(|(plain, accented)| {
            word.strip_suffix(plain)
                .filter(|stem| !stem.is_empty())
                .map(|stem| format!("{stem}{accented}"))
        })
}

#[inline]
fn is_combining_mark(ch: char) -> bool {
    matches!(ch as u32, 0x0300..=0x036F)
}

#[cfg(test)]
mod tests {
    use super::{fold_diacritics, reaccent_portuguese};

    #[test]
    fn folds_latin_diacritics() {
        assert_eq!(fold_diacritics("locação").as_deref(), Some("locacao"));
        assert_eq!(fold_diacritics("serviço").as_deref(), Some("servico"));
        assert_eq!(fold_diacritics("ÁÉÍÕÜ").as_deref(), Some("AEIOU"));
        assert_eq!(fold_diacritics("año").as_deref(), Some("ano"));
    }

    #[test]
    fn reaccents_portuguese_suffixes() {
        assert_eq!(
            reaccent_portuguese("informacoes").as_deref(),
            Some("informações")
        );
        assert_eq!(reaccent_portuguese("operacao").as_deref(), Some("operação"));
        assert_eq!(reaccent_portuguese("botoes").as_deref(), Some("botões"));
        assert_eq!(reaccent_portuguese("fiscal"), None);
        assert_eq!(reaccent_portuguese("operação"), None);
    }

    #[test]
    fn leaves_other_text_untouched() {
        assert_eq!(fold_diacritics("fiscal"), None);
        assert_eq!(fold_diacritics("한국어"), None);
        assert_eq!(fold_diacritics("привет"), None);
        assert_eq!(fold_diacritics("日本語"), None);
        assert_eq!(fold_diacritics("łódź").as_deref(), Some("łodz"));
    }
}
