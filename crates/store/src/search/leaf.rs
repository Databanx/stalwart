/*
 * SPDX-FileCopyrightText: 2020 Stalwart Labs LLC <hello@stalw.art>
 *
 * SPDX-License-Identifier: AGPL-3.0-only OR LicenseRef-SEL
 */

use crate::search::{
    KeyValueMatch, MAX_PLANNED_TOKENS, MAX_QUERY_LEAVES, MAX_QUERY_PLANNED_TOKENS, SearchField,
    SearchFilter, TextMatch,
    tokenize::{integer_term, key_value_term, stem_term, tokenize},
};
use ahash::AHashSet;
use nlp::language::Language;
use roaring::RoaringBitmap;
use std::{borrow::Cow, cmp::Ordering, mem, ops::Range};
use utils::cheeky_hash::{CheekyHash, CheekyHashSet};

pub(crate) const GROUP_SIZE: usize = 8;

pub(crate) type Probe = (u8, CheekyHash);

pub(crate) enum Leaf {
    Empty,
    Groups {
        field: u8,
        groups: Vec<[Option<CheekyHash>; GROUP_SIZE]>,
    },
    Terms {
        field: u8,
        terms: Vec<CheekyHash>,
    },
    Phrase {
        field: u8,
        words: Vec<CheekyHash>,
    },
    Prefix {
        field: u8,
        prefix: Box<[u8]>,
    },
    Resolved(RoaringBitmap),
    UnsupportedRange,
}

pub(crate) fn single_term_prefix(value: &str) -> Cow<'_, str> {
    if value.chars().any(char::is_uppercase) {
        Cow::Owned(value.to_lowercase())
    } else {
        Cow::Borrowed(value)
    }
}

impl Leaf {
    pub(crate) fn plan(filter: &SearchFilter) -> Self {
        match filter {
            SearchFilter::Text {
                field,
                op,
                value,
                language,
            } => {
                let field = field.u8_id();
                match op {
                    TextMatch::Standard => {
                        let stemmed = !matches!(language, Language::None | Language::Unknown);
                        let mut groups: Vec<[Option<CheekyHash>; GROUP_SIZE]> = Vec::new();
                        let mut distinct = DistinctTerms::default();
                        let mut buf = String::new();
                        tokenize(value, *language, |token| {
                            let word = CheekyHash::new(token.word.as_bytes());
                            if !distinct.is_new(word) {
                                return true;
                            }
                            let mut group = [None; GROUP_SIZE];
                            group[0] = Some(word);
                            if stemmed {
                                group[1] = Some(stem_term(&token.word, &mut buf));
                                if let Some(stem) = &token.stem {
                                    group[2] = Some(CheekyHash::new(stem.as_bytes()));
                                    group[3] = Some(stem_term(stem, &mut buf));
                                }
                            }
                            if let Some(stem) = &token.reaccented_stem {
                                // Only the "stem*" term: the raw stem would also match
                                // unrelated words (e.g. "macao" -> "mação" -> "maçã").
                                group[7] = Some(stem_term(stem, &mut buf));
                            }
                            if let Some(folded) = &token.folded {
                                group[4] = Some(CheekyHash::new(folded.as_bytes()));
                                if stemmed {
                                    group[5] = Some(stem_term(folded, &mut buf));
                                    if let Some(stem) = &token.folded_stem {
                                        group[6] = Some(CheekyHash::new(stem.as_bytes()));
                                        group[7] = Some(stem_term(stem, &mut buf));
                                    }
                                }
                            }
                            groups.push(group);
                            distinct.has_room(&mut groups, |group| group[0])
                        });
                        if groups.is_empty() {
                            Leaf::Empty
                        } else {
                            Leaf::Groups { field, groups }
                        }
                    }
                    TextMatch::Exact => {
                        let mut words = Vec::new();
                        tokenize(value, *language, |token| {
                            words.push(CheekyHash::new(token.word.as_bytes()));
                            words.len() < MAX_PLANNED_TOKENS
                        });
                        match words.len() {
                            0 => Leaf::Empty,
                            1 => Leaf::Terms {
                                field,
                                terms: words,
                            },
                            _ => Leaf::Phrase { field, words },
                        }
                    }
                    TextMatch::Prefix => {
                        let prefix = single_term_prefix(value);
                        let prefix = prefix.as_bytes();
                        if prefix.is_empty() || prefix.len() > CheekyHash::HASH_SIZE {
                            Leaf::Empty
                        } else {
                            Leaf::Prefix {
                                field,
                                prefix: prefix.into(),
                            }
                        }
                    }
                }
            }
            SearchFilter::Integer { field, op, value } => {
                if *op == Ordering::Equal {
                    Leaf::Terms {
                        field: field.u8_id(),
                        terms: vec![integer_term(*value)],
                    }
                } else {
                    Leaf::UnsupportedRange
                }
            }
            SearchFilter::KeyValue { field, key, op } => {
                let key = key
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .map(|ch| ch.to_ascii_lowercase())
                    .collect::<String>();
                let value = match op {
                    KeyValueMatch::Equals(value) | KeyValueMatch::Contains(value) => value.as_str(),
                    KeyValueMatch::Exists => "",
                };
                let mut terms = Vec::new();
                let mut distinct = DistinctTerms::default();
                let mut buf = String::new();
                tokenize(value, Language::None, |token| {
                    let term = key_value_term(&key, &token.word, &mut buf);
                    if !distinct.is_new(term) {
                        return true;
                    }
                    terms.push(term);
                    distinct.has_room(&mut terms, |term| Some(*term))
                });
                if terms.is_empty() {
                    terms.push(CheekyHash::new(key.as_bytes()));
                }
                Leaf::Terms {
                    field: field.u8_id(),
                    terms,
                }
            }
            SearchFilter::DocumentSet(_)
            | SearchFilter::And
            | SearchFilter::Or
            | SearchFilter::Not
            | SearchFilter::End => Leaf::Empty,
        }
    }

    fn planned_terms(&self) -> usize {
        match self {
            Leaf::Groups { groups, .. } => groups.len(),
            Leaf::Terms { terms, .. } => terms.len(),
            Leaf::Phrase { words, .. } => words.len(),
            Leaf::Prefix { .. } => 1,
            Leaf::Empty | Leaf::Resolved(_) | Leaf::UnsupportedRange => 0,
        }
    }

    pub(crate) fn add_probes(&self, probes: &mut AHashSet<Probe>) {
        match self {
            Leaf::Groups { field, groups } => {
                probes.extend(
                    groups
                        .iter()
                        .flatten()
                        .flatten()
                        .map(|hash| (*field, *hash)),
                );
            }
            Leaf::Terms { field, terms } => {
                probes.extend(terms.iter().map(|hash| (*field, *hash)));
            }
            Leaf::Phrase { field, words } => {
                probes.extend(words.iter().map(|hash| (*field, *hash)));
            }
            Leaf::Empty | Leaf::Prefix { .. } | Leaf::Resolved(_) | Leaf::UnsupportedRange => {}
        }
    }
}

#[cold]
fn query_too_large() -> trc::Error {
    trc::LimitEvent::SizeRequest
        .into_err()
        .details("Too many search terms in one query")
}

#[derive(Default)]
struct DistinctTerms(CheekyHashSet);

impl DistinctTerms {
    fn is_new(&mut self, term: CheekyHash) -> bool {
        self.0.is_empty() || self.0.insert(term)
    }

    fn has_room<T>(
        &mut self,
        planned: &mut Vec<T>,
        planned_term: impl Fn(&T) -> Option<CheekyHash>,
    ) -> bool {
        if planned.len() == MAX_PLANNED_TOKENS && self.0.is_empty() {
            self.0.reserve(MAX_PLANNED_TOKENS);
            planned.retain(|item| planned_term(item).is_some_and(|term| self.0.insert(term)));
        }
        planned.len() < MAX_PLANNED_TOKENS
    }
}

pub(crate) struct LeafPlan {
    leaves: Vec<Leaf>,
    units: Vec<Range<usize>>,
    leaf_units: Vec<usize>,
    fetched: Vec<bool>,
}

impl LeafPlan {
    pub(crate) fn new(filters: &[SearchFilter]) -> trc::Result<Self> {
        let mut planned = 0usize;
        let mut leaves = Vec::new();
        let mut units: Vec<Range<usize>> = Vec::new();
        let mut leaf_units = Vec::new();
        let mut depth = 0usize;
        let mut open_unit: Option<(usize, usize)> = None;
        for filter in filters {
            match filter {
                SearchFilter::And => depth += 1,
                SearchFilter::Or | SearchFilter::Not => {
                    depth += 1;
                    if open_unit.is_none() {
                        units.push(leaves.len()..leaves.len());
                        open_unit = Some((depth, units.len() - 1));
                    }
                }
                SearchFilter::End => {
                    if open_unit.is_some_and(|(unit_depth, _)| unit_depth == depth) {
                        open_unit = None;
                    }
                    depth = depth.saturating_sub(1);
                }
                SearchFilter::DocumentSet(_) => {}
                filter if !is_leaf(filter) => {}
                filter => {
                    if leaves.len() == MAX_QUERY_LEAVES {
                        return Err(query_too_large());
                    }
                    let leaf = Leaf::plan(filter);
                    planned += leaf.planned_terms();
                    if planned > MAX_QUERY_PLANNED_TOKENS {
                        return Err(query_too_large());
                    }
                    let unit = match open_unit {
                        Some((_, unit)) => unit,
                        None => {
                            units.push(leaves.len()..leaves.len());
                            units.len() - 1
                        }
                    };
                    leaves.push(leaf);
                    if let Some(range) = units.get_mut(unit) {
                        range.end = leaves.len();
                    }
                    leaf_units.push(unit);
                }
            }
        }
        let fetched = vec![false; units.len()];
        Ok(LeafPlan {
            leaves,
            units,
            leaf_units,
            fetched,
        })
    }

    pub(crate) fn unfetched_unit(&mut self, leaf: usize) -> Option<Range<usize>> {
        let unit = *self.leaf_units.get(leaf)?;
        let fetched = self.fetched.get_mut(unit)?;
        if *fetched {
            None
        } else {
            *fetched = true;
            self.units.get(unit).cloned()
        }
    }

    pub(crate) fn leaves(&self, unit: Range<usize>) -> &[Leaf] {
        self.leaves.get(unit).unwrap_or_default()
    }

    pub(crate) fn leaves_mut(&mut self, unit: Range<usize>) -> &mut [Leaf] {
        self.leaves.get_mut(unit).unwrap_or_default()
    }

    pub(crate) fn take(&mut self, leaf: usize) -> Leaf {
        self.leaves
            .get_mut(leaf)
            .map_or(Leaf::Empty, |leaf| mem::replace(leaf, Leaf::Empty))
    }
}

pub(crate) fn is_leaf(filter: &SearchFilter) -> bool {
    matches!(
        filter,
        SearchFilter::Text { .. } | SearchFilter::Integer { .. } | SearchFilter::KeyValue { .. }
    ) && !matches!(
        filter,
        SearchFilter::Integer {
            field: SearchField::AccountId,
            op: Ordering::Equal,
            ..
        }
    )
}

#[cfg(all(test, stalwart_tests))]
#[rustfmt::skip]
#[path = "../../../../../stalwart-tests/unit/store/src/search/leaf/tests.rs"]
mod tests;

#[cfg(test)]
mod accent_tests {
    use super::*;
    use crate::search::{
        EmailSearchField, IndexDocument, SearchIndex, TextMatch, term::AccountIndexer,
    };

    const FIELD: SearchField = SearchField::Email(EmailSearchField::Body);

    fn index(text: &str, language: Language) -> crate::search::term::Document {
        let mut doc = IndexDocument::new(SearchIndex::Email);
        doc.index_text(FIELD, text, language);
        AccountIndexer::default().index_document(doc, 1)
    }

    fn matches(text: &str, query: &str, op: TextMatch, language: Language) -> bool {
        let document = index(text, language);
        let filter = SearchFilter::Text {
            field: FIELD,
            op,
            value: query.to_string(),
            language,
        };
        match Leaf::plan(&filter) {
            Leaf::Groups { groups, .. } => groups.iter().all(|group| {
                group
                    .iter()
                    .flatten()
                    .any(|term| document.terms.contains_key(term))
            }),
            Leaf::Terms { terms, .. } => terms.iter().all(|term| document.terms.contains_key(term)),
            Leaf::Phrase { words, .. } => {
                words.iter().all(|term| document.terms.contains_key(term))
            }
            Leaf::Prefix { prefix, .. } => document
                .terms
                .keys()
                .any(|term| term.as_key().starts_with(&prefix)),
            _ => false,
        }
    }

    const PT: Language = Language::Portuguese;

    #[test]
    fn query_without_accent_finds_accented_document() {
        for (doc, query) in [
            ("contrato de locação", "locacao"),
            ("prestação de serviço", "servico"),
            ("contrato de locação", "locação"),
            ("nota fiscal", "fiscal"),
            ("AÇÃO", "acao"),
        ] {
            assert!(
                matches(doc, query, TextMatch::Standard, PT),
                "{doc} / {query}"
            );
        }
    }

    #[test]
    fn query_with_accent_finds_unaccented_document() {
        assert!(matches(
            "contrato de locacao",
            "locação",
            TextMatch::Standard,
            PT
        ));
        assert!(matches(
            "servico prestado",
            "serviço",
            TextMatch::Standard,
            PT
        ));
    }

    #[test]
    fn unrelated_words_still_do_not_match() {
        assert!(!matches(
            "contrato de locação",
            "servico",
            TextMatch::Standard,
            PT
        ));
        assert!(!matches(
            "contrato de locação",
            "locais",
            TextMatch::Standard,
            PT
        ));
    }

    #[test]
    fn stem_is_preserved() {
        // Plural/singular still match through the Portuguese stemmer.
        assert!(matches(
            "vários serviços",
            "serviço",
            TextMatch::Standard,
            PT
        ));
        assert!(matches(
            "vários serviços",
            "servicos",
            TextMatch::Standard,
            PT
        ));
        assert!(matches("o serviço", "serviços", TextMatch::Standard, PT));
    }

    #[test]
    fn every_word_of_the_query_must_match() {
        assert!(matches(
            "locação de imóvel",
            "locacao imovel",
            TextMatch::Standard,
            PT
        ));
        assert!(!matches(
            "locação de carro",
            "locacao imovel",
            TextMatch::Standard,
            PT
        ));
    }

    #[test]
    fn unknown_language_also_folds() {
        assert!(matches(
            "locação",
            "locacao",
            TextMatch::Standard,
            Language::Unknown
        ));
    }

    #[test]
    fn prefix_without_accent_matches_folded_term() {
        assert!(matches("locação", "loca", TextMatch::Prefix, PT));
        assert!(matches("locação", "locac", TextMatch::Prefix, PT));
        assert!(matches("locação", "locaç", TextMatch::Prefix, PT));
    }

    #[test]
    fn accent_matrix() {
        // Documento acentuado x consulta sem acento, e vice-versa, nas formas
        // singular/plural. O stem do documento é calculado sobre a palavra
        // original (regras de -ção/-ções intactas); a variante sem acento e o
        // stem dela entram como termos extras.
        let cases = [
            ("locação", "locacao", true),
            ("locação", "locação", true),
            ("locação", "locacoes", false),
            ("locações", "locacoes", true),
            ("locações", "locações", true),
            ("locações", "locação", false), // stemmer pt: -ção e -ções não se unem (já era assim)
            ("locações", "locacao", false),
            ("locação", "locações", false), // idem
            ("serviço", "servico", true),
            ("serviços", "servico", true),
            ("serviço", "servicos", true),
            ("serviços", "servicos", true),
            ("servico", "serviço", true),
            ("servicos", "serviço", true),
        ];
        let mut failures = Vec::new();
        for (doc, query, expected) in cases {
            let got = matches(doc, query, TextMatch::Standard, PT);
            println!("doc={doc} query={query} -> {got}");
            if got != expected {
                failures.push((doc, query, got));
            }
        }
        assert!(failures.is_empty(), "{failures:?}");
    }

    #[test]
    fn exact_keeps_working_with_accents() {
        // Phrase positions are recorded for the original words only, so a
        // quoted phrase still has to be typed with the document's accents.
        // A single exact word additionally finds the folded term.
        assert!(matches("nota de locação", "locação", TextMatch::Exact, PT));
        assert!(matches(
            "nota de locação",
            "nota de locação",
            TextMatch::Exact,
            PT
        ));
        assert!(matches("nota de locação", "locacao", TextMatch::Exact, PT));
        assert!(!matches("nota de locação", "servico", TextMatch::Exact, PT));
    }

    #[test]
    fn unaccented_cao_endings_keep_plural_and_singular() {
        for (doc, query) in [
            ("informações", "informacao"),
            ("informação", "informacoes"),
            ("comunicações", "comunicacao"),
            ("operações", "operacao"),
            ("notificações", "notificacao"),
        ] {
            assert!(
                matches(doc, query, TextMatch::Standard, PT),
                "{doc} / {query}"
            );
        }
    }

    #[test]
    fn names_without_language_ignore_accents() {
        let none = Language::None;
        assert!(matches("João Silva", "joao", TextMatch::Standard, none));
        assert!(matches("joao silva", "joão", TextMatch::Standard, none));
        assert!(!matches("João Silva", "maria", TextMatch::Standard, none));
    }

    #[test]
    fn phrase_positions_stay_accent_sensitive() {
        let document = index("nota de locação", PT);
        let bytes = document.encode().into_document();
        let mut scratch = Vec::new();
        let plain = crate::search::codec::read_document(&bytes, &mut scratch).unwrap();
        let phrase = |query: &str| {
            let filter = SearchFilter::Text {
                field: FIELD,
                op: TextMatch::Exact,
                value: query.to_string(),
                language: PT,
            };
            let Leaf::Phrase { words, .. } = Leaf::plan(&filter) else {
                panic!("not a phrase")
            };
            crate::search::term::matches_phrase(
                plain,
                FIELD.u8_id(),
                &words,
                &mut Vec::new(),
                &mut Vec::new(),
            )
            .unwrap()
        };
        assert!(phrase("nota de locação"));
        assert!(!phrase("nota de locacao"));
        assert!(!phrase("de nota locação"));
    }
}
