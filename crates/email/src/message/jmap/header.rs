/*
 * SPDX-FileCopyrightText: 2020 Stalwart Labs LLC <hello@stalw.art>
 *
 * SPDX-License-Identifier: AGPL-3.0-only OR LicenseRef-SEL
 */

use super::{JmapValue, date_value};
use crate::message::metadata::{HeaderId, HeaderList, HeaderView, RawMessage};
use jmap_proto::object::email::{EmailProperty, HeaderForm, HeaderProperty};
use jmap_tools::{Map, Value};
use mail_parser::{
    AddressList, Charset, HeaderForm as ParseForm, HeaderValue, Mailbox, ParsedValue,
};
use std::{borrow::Cow, ops::Range, str::from_utf8};

/// Databanx fork: header bytes as text, keeping the valid UTF-8 runs and
/// reading every other byte as Windows-1252, the rule the patched
/// mail-parser applies to the parsed forms (patches/README.md), so the Raw
/// and Text forms show the same characters. RFC 8621 section 4.1.2.1 asks
/// for U+FFFD in the Raw form, as a SHOULD.
fn lossy_text(bytes: &[u8]) -> Cow<'_, str> {
    match from_utf8(bytes) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => {
            let mut text = String::with_capacity(bytes.len() * 2);
            for chunk in bytes.utf8_chunks() {
                text.push_str(chunk.valid());
                Charset::Windows1252.decode_append(chunk.invalid(), &mut text);
            }
            Cow::Owned(text)
        }
    }
}

pub trait FieldSource<'s>: Copy {
    fn field(self, range: Range<usize>) -> Option<&'s [u8]>;
}

#[derive(Debug, Clone, Copy)]
pub struct HeaderBytes<'s>(pub &'s [u8]);

impl<'s> FieldSource<'s> for &'s [u8] {
    #[inline]
    fn field(self, range: Range<usize>) -> Option<&'s [u8]> {
        self.get(range)
    }
}

impl<'s> FieldSource<'s> for RawMessage<'s> {
    #[inline]
    fn field(self, range: Range<usize>) -> Option<&'s [u8]> {
        self.contiguous(range)
    }
}

impl HeaderList<'_> {
    pub fn jmap_value<'s>(
        &self,
        property: &EmailProperty,
        source: impl FieldSource<'s>,
    ) -> JmapValue<'s> {
        match property {
            EmailProperty::Header(header) => self.jmap_header(header, source),
            EmailProperty::Headers => self.jmap_headers(source),
            _ => Value::Null,
        }
    }

    pub fn jmap_header<'s>(
        &self,
        header: &HeaderProperty,
        source: impl FieldSource<'s>,
    ) -> JmapValue<'s> {
        let id = HeaderId::parse(header.header.as_bytes());
        let name = header.header.as_bytes();
        let lookup = |view: HeaderView<'_>| -> Option<JmapValue<'s>> {
            if id.is_known() {
                (view.id() == id).then(|| {
                    source
                        .field(view.value_range())
                        .map_or(Value::Null, |raw| HeaderBytes(raw).jmap_value(header.form))
                })
            } else if view.id() == HeaderId::OTHER {
                let field = source.field(view.field_range())?;
                view.raw_name_in(field)
                    .eq_ignore_ascii_case(name)
                    .then(|| HeaderBytes(view.raw_value_in(field)).jmap_value(header.form))
            } else {
                None
            }
        };
        if header.all {
            Value::Array(self.iter().filter_map(lookup).collect())
        } else {
            self.iter().rev().find_map(lookup).unwrap_or(Value::Null)
        }
    }

    pub fn jmap_headers<'s>(&self, source: impl FieldSource<'s>) -> JmapValue<'s> {
        Value::Array(
            self.iter()
                .map(|header| {
                    let field = source.field(header.field_range()).unwrap_or_default();
                    Value::Object(
                        Map::with_capacity(2)
                            .with_key_value(
                                EmailProperty::Name,
                                lossy_text(header.raw_name_in(field)),
                            )
                            .with_key_value(
                                EmailProperty::Value,
                                HeaderBytes(header.raw_value_in(field)).raw_text(),
                            ),
                    )
                })
                .collect(),
        )
    }
}

impl<'s> HeaderBytes<'s> {
    pub fn message_ids(self) -> JmapValue<'s> {
        self.ids(ParseForm::MessageIds.parse(self.0).value())
    }

    pub fn jmap_value(self, form: HeaderForm) -> JmapValue<'s> {
        let parse_form = match form {
            HeaderForm::Raw => {
                return Value::Str(self.raw_text());
            }
            HeaderForm::Text => ParseForm::Text,
            HeaderForm::Addresses | HeaderForm::GroupedAddresses | HeaderForm::URLs => {
                ParseForm::Addresses
            }
            HeaderForm::MessageIds => ParseForm::MessageIds,
            HeaderForm::Date => ParseForm::Date,
        };
        self.form(&parse_form.parse(self.0), form)
    }

    pub fn raw_text(self) -> Cow<'s, str> {
        let raw = self.0.trim_ascii_end();
        if raw.contains(&0) {
            let kept: Vec<u8> = raw.iter().copied().filter(|&byte| byte != 0).collect();
            Cow::Owned(
                String::from_utf8(kept)
                    .unwrap_or_else(|err| lossy_text(err.as_bytes()).into_owned()),
            )
        } else {
            lossy_text(raw)
        }
    }

    fn form(self, parsed: &ParsedValue<'_>, form: HeaderForm) -> JmapValue<'s> {
        match (parsed.value(), form) {
            (HeaderValue::Text(text), HeaderForm::Raw | HeaderForm::Text) => {
                Value::Str(self.borrow(text))
            }
            (HeaderValue::TextList(list), HeaderForm::Raw | HeaderForm::Text) => {
                let mut joined = String::new();
                for (pos, item) in list.iter().enumerate() {
                    if pos > 0 {
                        joined.push_str(", ");
                    }
                    joined.push_str(item);
                }
                Value::Str(Cow::Owned(joined))
            }
            (HeaderValue::Text(text), HeaderForm::MessageIds) => {
                Value::Array(vec![Value::Str(self.borrow(text))])
            }
            (value @ HeaderValue::TextList(_), HeaderForm::MessageIds) => self.ids(value),
            (HeaderValue::DateTime(date), HeaderForm::Date) => date_value(&date),
            (HeaderValue::Address(list), HeaderForm::URLs) if !list.has_groups() => Value::Array(
                list.mailboxes()
                    .filter_map(|mailbox| {
                        mailbox
                            .address()
                            .filter(|address| address.contains(':'))
                            .map(|address| Value::Str(self.borrow(address)))
                    })
                    .collect(),
            ),
            (HeaderValue::Address(list), HeaderForm::Addresses) => Value::Array(
                list.mailboxes()
                    .map(|mailbox| self.mailbox(mailbox))
                    .collect(),
            ),
            (HeaderValue::Address(list), HeaderForm::GroupedAddresses) => self.grouped(list),
            _ => Value::Null,
        }
    }

    fn grouped(self, list: AddressList<'_>) -> JmapValue<'s> {
        let group = |name: JmapValue<'s>, addresses: Vec<JmapValue<'s>>| {
            Value::Object(
                Map::with_capacity(2)
                    .with_key_value(EmailProperty::Name, name)
                    .with_key_value(EmailProperty::Addresses, Value::Array(addresses)),
            )
        };
        if !list.has_groups() {
            return Value::Array(vec![group(
                Value::Null,
                list.mailboxes()
                    .map(|mailbox| self.mailbox(mailbox))
                    .collect(),
            )]);
        }
        Value::Array(
            list.groups()
                .map(|(name, members)| {
                    group(
                        name.map_or(Value::Null, |name| Value::Str(self.borrow(name))),
                        members.map(|mailbox| self.mailbox(mailbox)).collect(),
                    )
                })
                .collect(),
        )
    }

    fn mailbox(self, mailbox: Mailbox<'_>) -> JmapValue<'s> {
        Value::Object(
            Map::with_capacity(2)
                .with_key_value(
                    EmailProperty::Name,
                    mailbox
                        .name()
                        .map_or(Value::Null, |name| Value::Str(self.borrow(name))),
                )
                .with_key_value(
                    EmailProperty::Email,
                    Value::Str(self.borrow(mailbox.address().unwrap_or_default())),
                ),
        )
    }

    fn ids(self, value: HeaderValue<'_>) -> JmapValue<'s> {
        match value {
            HeaderValue::TextList(list) => Value::Array(
                list.iter()
                    .map(|item| Value::Str(self.borrow(item)))
                    .collect(),
            ),
            HeaderValue::Text(text) => Value::Array(vec![Value::Str(self.borrow(text))]),
            _ => Value::Null,
        }
    }

    fn borrow(self, text: &str) -> Cow<'s, str> {
        let start = text.as_ptr().addr();
        let base = self.0.as_ptr().addr();
        start
            .checked_sub(base)
            .and_then(|offset| self.0.get(offset..offset + text.len()))
            .and_then(|bytes| from_utf8(bytes).ok())
            .filter(|borrowed| *borrowed == text)
            .map_or_else(|| Cow::Owned(text.to_owned()), Cow::Borrowed)
    }
}

/// Databanx fork: raw 8-bit headers that are not UTF-8 read as Windows-1252
/// in the stored envelope and in every JMAP header form. Fails if the
/// `[patch.crates-io]` entries for mail-parser and encodify are dropped.
#[cfg(test)]
mod raw_8bit_tests {
    use super::HeaderBytes;
    use crate::message::metadata::{ExtraHeaders, MessageMetadata, Str};
    use jmap_proto::object::email::{EmailProperty, HeaderForm};
    use jmap_tools::Key;
    use mail_parser::MessageParser;
    use types::blob_hash::BlobHash;

    const MESSAGE: &[u8] = b"From: Jo\xe3o Ara\xfajo <joao@example.com>\r\n\
        Subject: Solicita\xe7\xe3o de Cota\xe7\xe3o\r\n\
        X-Ref: \x93Proposta\x94 \x96 revis\xe3o\r\n \x97 \x80 1.200\r\n\
        Content-Type: text/plain; charset=iso-8859-1\r\n\
        \r\n\
        Segue a cota\xe7\xe3o.\r\n";

    fn field(name: &str) -> &'static [u8] {
        let start = MESSAGE
            .windows(name.len() + 1)
            .position(|window| window.strip_suffix(b":") == Some(name.as_bytes()))
            .expect("header present")
            + name.len()
            + 1;
        let end = MESSAGE[start..]
            .windows(3)
            .position(|window| window[..2] == *b"\r\n" && window[2] != b' ')
            .expect("header end")
            + start
            + 2;
        &MESSAGE[start..end]
    }

    fn text(form: HeaderForm, name: &str) -> String {
        HeaderBytes(field(name))
            .jmap_value(form)
            .into_string()
            .expect("string value")
            .into_owned()
    }

    #[test]
    fn stored_envelope_reads_latin1_subject_and_name() {
        let message = MessageParser::new().parse(MESSAGE).expect("parses");
        let built = MessageMetadata::build(&message, &ExtraHeaders::default(), BlobHash::default());
        let metadata = &built.metadata;
        let pooled = |text: Str| -> &str {
            let start = text.start as usize;
            &metadata.strings[start..start + text.len as usize]
        };
        let envelope = &metadata.messages[0].envelope;
        assert_eq!(pooled(envelope.subject), "Solicitação de Cotação");
        let from = &metadata.addresses[envelope.from.entries.start as usize];
        assert_eq!(pooled(from.name), "João Araújo");
        assert_eq!(pooled(from.address), "joao@example.com");
    }

    #[test]
    fn jmap_header_forms_read_windows_1252() {
        assert_eq!(text(HeaderForm::Text, "Subject"), "Solicitação de Cotação");
        assert_eq!(text(HeaderForm::Raw, "Subject"), " Solicitação de Cotação");
        assert_eq!(
            text(HeaderForm::Text, "X-Ref"),
            "\u{201c}Proposta\u{201d} \u{2013} revisão \u{2014} \u{20ac} 1.200"
        );
        assert_eq!(
            text(HeaderForm::Raw, "X-Ref"),
            " \u{201c}Proposta\u{201d} \u{2013} revisão\r\n \u{2014} \u{20ac} 1.200"
        );
        let addresses = HeaderBytes(field("From")).jmap_value(HeaderForm::Addresses);
        let sender = &addresses.as_array().expect("address list")[0];
        let name = sender
            .as_object_and_get(&Key::Property(EmailProperty::Name))
            .and_then(|name| name.as_str())
            .expect("display name");
        assert_eq!(name, "João Araújo");
        assert_eq!(
            HeaderBytes(b" caf\xc3\xa9 \x00e \xe9\x81").raw_text(),
            " café e é\u{fffd}"
        );
    }
}
