/*
 * SPDX-FileCopyrightText: 2020 Stalwart Labs LLC <hello@stalw.art>
 *
 * SPDX-License-Identifier: AGPL-3.0-only OR LicenseRef-SEL
 */

use common::{
    Server,
    auth::AccessToken,
    storage::{
        batch::{DocumentBatch, Lookup, MAX_BATCH_BYTES, MAX_BATCH_DOCUMENTS},
        blob::FetchedBlob,
    },
};
use email::{
    cache::{
        MessageCacheFetch,
        email::{MessageAccess, MessageCacheAccess},
        mailbox::MailboxCacheAccess,
    },
    message::{
        messagedata::{EmailMessageData, MetadataForm},
        metadata::{PartKind, PartSource},
    },
};
use futures_util::stream::{FuturesOrdered, StreamExt};
use jmap_proto::{
    method::{
        query::Filter,
        search_snippet::{GetSearchSnippetRequest, GetSearchSnippetResponse, SearchSnippet},
    },
    object::email::EmailFilter,
    request::MaybeInvalid,
};
use nlp::language::{Language, search_snippet::generate_snippet, stemmer::Stemmer};
use std::future::Future;
use store::{
    backend::MAX_TOKEN_LENGTH,
    search::{MAX_PLANNED_TOKENS, MAX_QUERY_LEAVES, MAX_QUERY_PLANNED_TOKENS},
};
use trc::AddContext;
use types::{acl::Acl, blob_hash::BlobHash, collection::Collection, id::Id};
use utils::cheeky_hash::{CheekyHash, CheekyHashSet};

/// Maximum number of blobs downloaded concurrently by `SearchSnippet/get`.
///
/// The blob store can be a remote object store (S3, R2) with a high per-request
/// latency, so fetching the blobs one by one makes large result pages slow.
const SNIPPET_BLOB_CONCURRENCY: usize = 8;

/// Budget of message bytes in flight at once. Each download reserves read memory for
/// the message (twice its size with LZ4), so many large messages in flight could exceed
/// the memory budget and fail the request (and concurrent reads) with a retry-later
/// error. A message is admitted while the bytes of the ones already downloading plus its
/// own fit in this budget (a message larger than the budget downloads alone), up to
/// SNIPPET_BLOB_CONCURRENCY at once. One large message therefore delays only the
/// messages that would not fit beside it, not the whole page.
const SNIPPET_PARALLEL_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Largest message a snippet is built from. Blobs are stored compressed, so the whole
/// object has to be downloaded to read any part of it, and a message this large is
/// mostly attachments: past this size the snippet carries only the subject match (which
/// comes from the metadata) and no preview, instead of spending seconds downloading
/// it. At the 50-100 MB/s a single object-store request sustains, 8 MiB is about
/// 0.1-0.2 s, so everything under the cap stays well inside the time a result page
/// can wait; messages above it are rare and the webmail shows its normal preview for
/// them.
const SNIPPET_MAX_MESSAGE_BYTES: u64 = 8 * 1024 * 1024;

/// A requested id after the metadata pass, in request order.
enum SnippetEntry {
    Done(SearchSnippet),
    NotFound(MaybeInvalid<Id>),
    Fetch {
        snippet: SearchSnippet,
        blob_hash: BlobHash,
        size: u64,
    },
}

enum SnippetDownload {
    Done(SearchSnippet),
    NotFound(MaybeInvalid<Id>),
    Fetched {
        snippet: SearchSnippet,
        blob_hash: BlobHash,
        blob: trc::Result<Option<FetchedBlob>>,
    },
}

impl SnippetEntry {
    /// Bytes this entry reserves in the download budget.
    fn cost(&self) -> u64 {
        match self {
            SnippetEntry::Fetch { size, .. } => (*size).min(SNIPPET_PARALLEL_MAX_BYTES),
            _ => 0,
        }
    }
}

/// Whether another download of `cost` bytes may start beside `count` downloads that
/// reserve `in_flight` bytes. The first one always starts.
fn admits(count: usize, in_flight: u64, cost: u64) -> bool {
    count == 0
        || (count < SNIPPET_BLOB_CONCURRENCY && in_flight + cost <= SNIPPET_PARALLEL_MAX_BYTES)
}

async fn download_snippet(
    server: &Server,
    entry: SnippetEntry,
    cost: u64,
) -> (SnippetDownload, u64) {
    let download = match entry {
        SnippetEntry::Fetch {
            snippet,
            blob_hash,
            size,
        } => {
            let blob = server
                .fetch_blob(&blob_hash, 0..usize::MAX, Some(size))
                .await;
            SnippetDownload::Fetched {
                snippet,
                blob_hash,
                blob,
            }
        }
        SnippetEntry::Done(snippet) => SnippetDownload::Done(snippet),
        SnippetEntry::NotFound(id) => SnippetDownload::NotFound(id),
    };
    (download, cost)
}

pub trait EmailSearchSnippet: Sync + Send {
    fn email_search_snippet(
        &self,
        request: GetSearchSnippetRequest,
        access_token: &AccessToken,
    ) -> impl Future<Output = trc::Result<GetSearchSnippetResponse>> + Send;
}

impl EmailSearchSnippet for Server {
    async fn email_search_snippet(
        &self,
        request: GetSearchSnippetRequest,
        access_token: &AccessToken,
    ) -> trc::Result<GetSearchSnippetResponse> {
        let mut filter_stack = vec![];
        let mut include_term = true;
        let mut terms = vec![];
        let mut seen = CheekyHashSet::default();
        let mut planned = 0usize;
        let mut conditions = 0usize;
        let mut is_exact = false;
        let mut language = self.core.email.default_language;

        for cond in request.filter {
            match cond {
                Filter::Property(cond) => {
                    if let EmailFilter::Text(text)
                    | EmailFilter::Subject(text)
                    | EmailFilter::Body(text) = cond
                        && include_term
                    {
                        conditions += 1;
                        if conditions > MAX_QUERY_LEAVES {
                            return Err(too_many_terms());
                        }
                        let (text, language_) =
                            Language::detect(text, self.core.email.default_language);
                        language = language_;
                        if (text.starts_with('"') && text.ends_with('"'))
                            || (text.starts_with('\'') && text.ends_with('\''))
                        {
                            let before = terms.len();
                            terms.extend(
                                language
                                    .tokenize_text(&text, MAX_TOKEN_LENGTH)
                                    .take(MAX_PLANNED_TOKENS)
                                    .map(|token| token.word.into_owned()),
                            );
                            planned += terms.len() - before;
                            is_exact = true;
                        } else {
                            let mut condition_words = 0;
                            for token in Stemmer::new(&text, language, MAX_TOKEN_LENGTH) {
                                if !seen.insert(CheekyHash::new(token.word.as_bytes())) {
                                    continue;
                                }
                                terms.push(token.word.into_owned());
                                if let Some(stemmed_word) = token.stemmed_word
                                    && seen.insert(CheekyHash::new(stemmed_word.as_bytes()))
                                {
                                    terms.push(stemmed_word.into_owned());
                                }
                                condition_words += 1;
                                if condition_words == MAX_PLANNED_TOKENS {
                                    break;
                                }
                            }
                            planned += condition_words;
                        }
                        if planned > MAX_QUERY_PLANNED_TOKENS {
                            return Err(too_many_terms());
                        }
                    }
                }
                Filter::And | Filter::Or => {
                    filter_stack.push(cond);
                }
                Filter::Not => {
                    filter_stack.push(cond);
                    include_term = !include_term;
                }
                Filter::Close => {
                    if matches!(filter_stack.pop(), Some(Filter::Not)) {
                        include_term = !include_term;
                    }
                }
            }
        }
        let email_ids = request.email_ids.unwrap();
        if email_ids.len() > self.core.jmap.snippet_max_results {
            return Err(trc::JmapEvent::RequestTooLarge.into_err());
        }

        let account_id = request.account_id.document_id();
        let cached_messages = self
            .get_cached_messages(account_id)
            .await
            .caused_by(trc::location!())?;
        let access = if access_token.is_member(account_id) {
            MessageAccess::All
        } else {
            MessageAccess::Mailboxes(cached_messages.shared_mailboxes(access_token, Acl::ReadItems))
        };

        let mut response = GetSearchSnippetResponse {
            account_id: request.account_id,
            list: Vec::with_capacity(email_ids.len()),
            not_found: None,
        };
        let mut not_found = Vec::new();
        let mut batch = DocumentBatch::new(MAX_BATCH_BYTES);

        for chunk in email_ids.chunks(MAX_BATCH_DOCUMENTS) {
            batch.reset();
            if !terms.is_empty() {
                for email_id in chunk {
                    if let MaybeInvalid::Value(email_id) = email_id
                        && cached_messages
                            .email_by_jmap_id(*email_id)
                            .is_some_and(|message| access.allows(message))
                    {
                        batch.request(email_id.document_id());
                    }
                }
            }

            loop {
                self.read_metadata_batch(account_id, MetadataForm::Structure, &mut batch)
                    .await
                    .caused_by(trc::location!())?;

                // First pass: classify every requested id, in request order.
                let mut entries = Vec::with_capacity(chunk.len());
                for email_id in chunk {
                    let email_id = match email_id {
                        MaybeInvalid::Value(email_id) => *email_id,
                        invalid => {
                            if batch.is_first_round() {
                                entries.push(SnippetEntry::NotFound(invalid.clone()));
                            }
                            continue;
                        }
                    };
                    let document_id = email_id.document_id();
                    let mut snippet = SearchSnippet {
                        email_id,
                        subject: None,
                        preview: None,
                    };
                    if !cached_messages
                        .email_by_jmap_id(email_id)
                        .is_some_and(|message| access.allows(message))
                    {
                        if batch.is_first_round() {
                            entries.push(SnippetEntry::NotFound(MaybeInvalid::Value(email_id)));
                        }
                        continue;
                    } else if terms.is_empty() {
                        entries.push(SnippetEntry::Done(snippet));
                        continue;
                    }
                    let structure = match batch.lookup(document_id) {
                        Lookup::Found(structure) => structure,
                        Lookup::Missing => {
                            entries.push(SnippetEntry::NotFound(MaybeInvalid::Value(email_id)));
                            continue;
                        }
                        Lookup::Skip => continue,
                    };
                    let metadata = structure.unarchive().caused_by(trc::location!())?;

                    // Add subject snippet
                    if let Some(subject) =
                        metadata.root().envelope().subject().and_then(|subject| {
                            generate_snippet(subject, &terms, language, is_exact)
                        })
                    {
                        snippet.subject = subject.into();
                    }

                    if metadata.size() as u64 > SNIPPET_MAX_MESSAGE_BYTES {
                        entries.push(SnippetEntry::Done(snippet));
                        continue;
                    }

                    entries.push(SnippetEntry::Fetch {
                        snippet,
                        blob_hash: metadata.blob_hash(),
                        size: metadata.size() as u64,
                    });
                }

                // Second pass: download the blobs, in request order (so the response
                // order, and the order of `notFound`, is the same as with sequential
                // downloads), admitting a blob while it fits the byte budget.
                let mut pending = entries.into_iter().peekable();
                let mut downloads = FuturesOrdered::new();
                let mut in_flight = 0u64;
                loop {
                    while let Some(entry) = pending.peek() {
                        let cost = entry.cost();
                        if !admits(downloads.len(), in_flight, cost) {
                            break;
                        }
                        let Some(entry) = pending.next() else {
                            break;
                        };
                        in_flight += cost;
                        downloads.push_back(download_snippet(self, entry, cost));
                    }
                    let Some((download, cost)) = downloads.next().await else {
                        break;
                    };
                    in_flight -= cost;
                    let (mut snippet, blob_hash, blob) = match download {
                        SnippetDownload::Done(snippet) => {
                            response.list.push(snippet);
                            continue;
                        }
                        SnippetDownload::NotFound(id) => {
                            not_found.push(id);
                            continue;
                        }
                        SnippetDownload::Fetched {
                            snippet,
                            blob_hash,
                            blob,
                        } => (snippet, blob_hash, blob),
                    };
                    let email_id = snippet.email_id;
                    let Some(raw_body) = blob? else {
                        trc::event!(
                            Store(trc::StoreEvent::NotFound),
                            AccountId = account_id,
                            DocumentId = email_id.document_id(),
                            Collection = Collection::Email,
                            BlobId = blob_hash.as_slice(),
                            Details = "Blob not found.",
                            CausedBy = trc::location!(),
                        );

                        not_found.push(MaybeInvalid::Value(email_id));
                        continue;
                    };
                    let Lookup::Found(structure) = batch.lookup(email_id.document_id()) else {
                        // The batch does not change between the two passes, so the
                        // first pass already resolved this document as Found.
                        debug_assert!(false, "snippet batch lookup changed between passes");
                        continue;
                    };
                    let metadata = structure.unarchive().caused_by(trc::location!())?;
                    let root = metadata.root();
                    let raw = metadata.raw_message(None, &raw_body);
                    let source = PartSource::Raw(raw);

                    // Find a matching part
                    'outer: for part in root.parts() {
                        match part.kind() {
                            PartKind::Text | PartKind::Html => {
                                if let Some(body) = part.plain_text(&source).and_then(|text| {
                                    generate_snippet(&text, &terms, language, is_exact)
                                }) {
                                    snippet.preview = body.into();
                                    break;
                                }
                            }
                            PartKind::Message => {
                                let Some(nested) = part.nested() else {
                                    continue;
                                };
                                let Some(nested_source) = metadata.source(nested, raw) else {
                                    continue;
                                };
                                for part in nested.parts().filter(|part| part.is_text()) {
                                    if let Some(body) =
                                        part.plain_text(&nested_source).and_then(|text| {
                                            generate_snippet(&text, &terms, language, is_exact)
                                        })
                                    {
                                        snippet.preview = body.into();
                                        break 'outer;
                                    }
                                }
                            }
                            _ => (),
                        }
                    }

                    response.list.push(snippet);
                }

                if !batch.next_round() {
                    break;
                }
            }
        }

        if !not_found.is_empty() {
            response.not_found = Some(not_found);
        }

        Ok(response)
    }
}

#[cold]
fn too_many_terms() -> trc::Error {
    trc::LimitEvent::SizeRequest
        .into_err()
        .details("Too many search terms in one query")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn one_large_message_does_not_serialize_the_page() {
        // 24 small messages and one of 16 MiB: the small ones fill the concurrency
        // limit, and the large one starts alone once they are done.
        assert!(admits(0, 0, 16 * MIB));
        assert!(admits(7, 7 * 30 * 1024, 30 * 1024));
        assert!(!admits(SNIPPET_BLOB_CONCURRENCY, 0, 1));
        assert!(!admits(3, 90 * 1024, 16 * MIB));
        assert!(!admits(1, 16 * MIB, 1));
        assert!(admits(2, 2 * MIB, 8 * MIB));
    }

    #[test]
    fn oversized_messages_cost_at_most_the_budget() {
        let entry = |size| SnippetEntry::Fetch {
            snippet: SearchSnippet {
                email_id: Id::new(1),
                subject: None,
                preview: None,
            },
            blob_hash: BlobHash::default(),
            size,
        };
        assert_eq!(entry(30 * MIB).cost(), SNIPPET_PARALLEL_MAX_BYTES);
        assert_eq!(entry(1000).cost(), 1000);
    }
}
