/*
 * SPDX-FileCopyrightText: 2020 Stalwart Labs LLC <hello@stalw.art>
 *
 * SPDX-License-Identifier: AGPL-3.0-only OR LicenseRef-SEL
 */

//! Databanx fork: client-supplied authentication headers never reach the queue.
//!
//! `Authentication-Results`, `Received-SPF` and `Return-Path` are trace fields that only the
//! receiving MTA may write. Stalwart writes its own in the header prefix of a message received on
//! an unauthenticated SMTP session (port 25), and readers such as webmail clients trust the first
//! `Authentication-Results` they find. Any other message that enters the queue was written by a
//! local account, directly (SMTP submission, JMAP EmailSubmission, EAS, iMIP, alarms) or through a
//! Sieve script (redirect, notify, vacation, reject, MDN), so these fields in its body can only be
//! forged. They are removed from the message itself; the header prefix Stalwart adds is kept.

use super::{FROM_UNAUTHENTICATED, FROM_UNAUTHENTICATED_DMARC};
use mail_parser::{HeaderName, MessageParser};

/// Stand-in for the header prefix Stalwart puts above the message when it is stored.
const PREFIX: &[u8] = b"X-Prefix: x\r\n";

/// What `MessageWrapper::queue` stores in place of `raw`: `None` keeps it as is.
///
/// The client's fields stay only on mail received on an unauthenticated SMTP session whose
/// header prefix carries our own `Authentication-Results`, which is then the first one.
pub fn remove_client_auth_headers(
    flags: u64,
    has_own_auth_results: bool,
    raw: &[u8],
) -> Option<Vec<u8>> {
    if keeps_client_auth_headers(flags, has_own_auth_results) {
        None
    } else {
        strip_client_auth_headers(raw)
    }
}

/// Whether a message may carry its own authentication headers: only mail received on an
/// unauthenticated SMTP session (port 25) where Stalwart wrote its own on top of them.
pub fn keeps_client_auth_headers(flags: u64, has_own_auth_results: bool) -> bool {
    has_own_auth_results && flags & (FROM_UNAUTHENTICATED | FROM_UNAUTHENTICATED_DMARC) != 0
}

fn is_auth_header(name: &HeaderName<'_>) -> bool {
    matches!(
        name,
        HeaderName::AuthenticationResults | HeaderName::ReceivedSpf | HeaderName::ReturnPath
    )
}

/// Ranges `(start, end)` of the authentication fields of `raw`, whole lines.
fn auth_header_ranges(raw: &[u8], shift: usize, out: &mut Vec<(usize, usize)>) {
    let Some(message) = MessageParser::new().parse_headers(raw) else {
        return;
    };
    for header in message.headers() {
        if is_auth_header(&header.name()) {
            let start = (header.offset_field() as usize).saturating_sub(shift);
            let end = (header.offset_end() as usize)
                .saturating_sub(shift)
                .min(raw.len() - shift);
            if start < end {
                out.push((start, end));
            }
        }
    }
}

/// Removes every `Authentication-Results`, `Received-SPF` and `Return-Path` field, folded lines
/// included, from the root header block of `raw`. Returns `None` when there is none, so the
/// caller keeps the original bytes.
///
/// The fields are found with the same parser that serves the message to clients, twice: on `raw`
/// alone and below a stand-in for the header prefix the message is stored under. A first line of
/// `raw` made of blanks is a continuation of the prefix's last field once stored, so a field
/// after it is a header there even though `raw` alone reads as having an empty header block.
pub fn strip_client_auth_headers(raw: &[u8]) -> Option<Vec<u8>> {
    // Removing a field can only bring a later line up to the start of `raw`, so a couple of
    // passes reach a fixed point; the bound is a safety net.
    let mut stripped: Option<Vec<u8>> = None;
    for _ in 0..4 {
        match strip_once(stripped.as_deref().unwrap_or(raw)) {
            Some(next) => stripped = Some(next),
            None => break,
        }
    }
    stripped
}

fn strip_once(raw: &[u8]) -> Option<Vec<u8>> {
    let mut removed: Vec<(usize, usize)> = Vec::new();
    auth_header_ranges(raw, 0, &mut removed);
    // The two views differ only when `raw` starts with a continuation (space or tab). Every
    // caller that stores `raw` with no prefix writes a header field first, so the prefixed view
    // never removes body lines in practice.
    if matches!(raw.first(), Some(b' ' | b'\t')) {
        let mut prefixed = Vec::with_capacity(PREFIX.len() + raw.len());
        prefixed.extend_from_slice(PREFIX);
        prefixed.extend_from_slice(raw);
        auth_header_ranges(&prefixed, PREFIX.len(), &mut removed);
    }
    if removed.is_empty() {
        return None;
    }

    // Whole lines: the parser skips these bytes before a field name (`is_line_space`), so a
    // field on the first line of `raw` may start after them. Leaving them behind would join
    // the next line to the prefix's last field.
    for (start, _) in &mut removed {
        while *start > 0 && matches!(raw[*start - 1], b' ' | b'\t' | b'\r' | 0x0c) {
            *start -= 1;
        }
    }
    removed.sort_unstable();

    let mut out = Vec::with_capacity(raw.len());
    let mut offset = 0;
    for (start, end) in removed {
        if start > offset {
            out.extend_from_slice(&raw[offset..start]);
        }
        offset = offset.max(end);
    }
    out.extend_from_slice(&raw[offset.min(raw.len())..]);

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::{
        FROM_AUTHENTICATED, FROM_AUTOGENERATED, FROM_DSN, FROM_REPORT, MessageSource,
    };

    fn first_auth_results(message: &[u8]) -> Option<String> {
        MessageParser::new()
            .parse(message)?
            .headers()
            .iter()
            .find(|header| header.name() == HeaderName::AuthenticationResults)
            .map(|header| {
                String::from_utf8_lossy(header.raw_value())
                    .trim()
                    .to_string()
            })
    }

    fn count(message: &[u8], name: HeaderName<'_>) -> usize {
        MessageParser::new()
            .parse(message)
            .map(|message| {
                message
                    .headers()
                    .iter()
                    .filter(|header| header.name() == name)
                    .count()
            })
            .unwrap_or_default()
    }

    /// What `MessageWrapper::queue` stores: Stalwart's header prefix, then the message.
    fn stored(flags: u64, prefix: &[u8], raw: &[u8]) -> Vec<u8> {
        let has_own_auth_results = count(prefix, HeaderName::AuthenticationResults) > 0;
        let body = remove_client_auth_headers(flags, has_own_auth_results, raw);
        let mut out = prefix.to_vec();
        out.extend_from_slice(body.as_deref().unwrap_or(raw));
        out
    }

    const FORGED: &[u8] = concat!(
        "Authentication-Results: mx1.localmail.com.br; dmarc=pass\r\n",
        "\theader.from=localmail.com.br\r\n",
        "authentication-results : mx1.localmail.com.br; spf=pass\r\n",
        "Received-SPF: pass\r\n",
        "Return-Path: <noreply@localmail.com.br>\r\n",
        "From: Localmail <noreply@localmail.com.br>\r\n",
        "To: vitima@localmail.com.br\r\n",
        "Subject: Aviso de seguranca\r\n",
        "X-Note: Authentication-Results: no header here\r\n",
        "\r\n",
        "Authentication-Results: this is the body\r\n",
    )
    .as_bytes();

    #[test]
    fn only_unauthenticated_smtp_keeps_client_headers() {
        for source in [
            MessageSource::Unauthenticated { dmarc_pass: false },
            MessageSource::Unauthenticated { dmarc_pass: true },
        ] {
            assert!(keeps_client_auth_headers(source.flags(), true));
            // Without our own on top, the sender's would be the first one.
            assert!(!keeps_client_auth_headers(source.flags(), false));
        }
        for flags in [
            FROM_AUTHENTICATED,
            FROM_DSN,
            FROM_REPORT,
            FROM_AUTOGENERATED,
            MessageSource::Authenticated.flags(),
            MessageSource::Autogenerated.flags(),
            0,
        ] {
            assert!(!keeps_client_auth_headers(flags, true), "flags {flags:x}");
        }
    }

    #[test]
    fn strips_forged_headers_and_keeps_the_rest() {
        let stripped = strip_client_auth_headers(FORGED).expect("forged headers");
        let text = String::from_utf8(stripped.clone()).expect("utf-8");
        assert_eq!(
            text,
            concat!(
                "From: Localmail <noreply@localmail.com.br>\r\n",
                "To: vitima@localmail.com.br\r\n",
                "Subject: Aviso de seguranca\r\n",
                "X-Note: Authentication-Results: no header here\r\n",
                "\r\n",
                "Authentication-Results: this is the body\r\n",
            )
        );
        assert_eq!(count(&stripped, HeaderName::AuthenticationResults), 0);
        assert_eq!(count(&stripped, HeaderName::ReceivedSpf), 0);
        assert_eq!(count(&stripped, HeaderName::ReturnPath), 0);
    }

    #[test]
    fn strips_with_bare_line_feeds_and_at_the_end_of_the_block() {
        let raw = b"From: a@b.c\nSubject: x\nReturn-Path: <x@y.z>\n  folded\nAuthentication-Results: x; dmarc=pass\n\nbody\n";
        let stripped = strip_client_auth_headers(raw).expect("forged headers");
        assert_eq!(stripped, b"From: a@b.c\nSubject: x\n\nbody\n");

        let raw = b"Subject: x\r\nAuthentication-Results: x; dmarc=pass";
        let stripped = strip_client_auth_headers(raw).expect("forged headers");
        assert_eq!(stripped, b"Subject: x\r\n");
    }

    #[test]
    fn leaves_clean_messages_and_nested_parts_alone() {
        assert!(strip_client_auth_headers(b"From: a@b.c\r\nSubject: x\r\n\r\nbody\r\n").is_none());

        // A DSN or a forwarded message carries the original headers inside a part: those are
        // part of the content, not trace fields of this message.
        let raw = concat!(
            "From: MAILER-DAEMON@localmail.com.br\r\n",
            "Content-Type: multipart/report; boundary=\"b\"\r\n",
            "\r\n",
            "--b\r\n",
            "Content-Type: message/rfc822\r\n",
            "\r\n",
            "Authentication-Results: mx.example.com; dmarc=fail\r\n",
            "Subject: original\r\n",
            "\r\n",
            "text\r\n",
            "--b--\r\n",
        );
        assert!(strip_client_auth_headers(raw.as_bytes()).is_none());
    }

    #[test]
    fn authenticated_submission_loses_forged_auth_results() {
        // Prefix written by Stalwart on an authenticated session: Received and Return-Path, no
        // Authentication-Results.
        let prefix = concat!(
            "Received: from localhost (127.0.0.1)\r\n",
            "\tby mx1.localmail.com.br (Stalwart SMTP) with ESMTPSA id 1;\r\n",
            "\tFri, 11 Dec 2026 12:00:00 +0000\r\n",
            "Return-Path: <atacante@localmail.com.br>\r\n",
        )
        .as_bytes();
        for flags in [
            MessageSource::Authenticated.flags(),
            MessageSource::Autogenerated.flags(),
            MessageSource::Dsn.flags(),
        ] {
            let message = stored(flags, prefix, FORGED);
            assert_eq!(first_auth_results(&message), None);
            assert_eq!(count(&message, HeaderName::ReceivedSpf), 0);
            assert_eq!(count(&message, HeaderName::ReturnPath), 1);
            assert!(
                String::from_utf8_lossy(&message)
                    .contains("Return-Path: <atacante@localmail.com.br>\r\nFrom: Localmail")
            );
        }
    }

    #[test]
    fn port_25_keeps_our_auth_results_first() {
        let prefix = concat!(
            "Received: from mail.example.com (mail.example.com [192.0.2.1])\r\n",
            "\tby mx1.localmail.com.br (Stalwart SMTP) with ESMTPS id 1;\r\n",
            "\tFri, 11 Dec 2026 12:00:00 +0000\r\n",
            "Authentication-Results: mx1.localmail.com.br;\r\n",
            "\tdkim=none;\r\n",
            "\tspf=fail smtp.mailfrom=example.com;\r\n",
            "\tdmarc=none\r\n",
            "Received-SPF: fail (mx1.localmail.com.br: domain of example.com does not designate 192.0.2.1)\r\n",
            "Return-Path: <x@example.com>\r\n",
        )
        .as_bytes();
        for dmarc_pass in [false, true] {
            let flags = MessageSource::Unauthenticated { dmarc_pass }.flags();
            let message = stored(flags, prefix, FORGED);
            let first = first_auth_results(&message).expect("our Authentication-Results");
            assert!(first.starts_with("mx1.localmail.com.br;"), "{first}");
            assert!(first.contains("spf=fail"), "{first}");
            // The sender's own fields stay below ours, as on any receiving MTA.
            assert_eq!(count(&message, HeaderName::AuthenticationResults), 3);
        }
    }

    #[test]
    fn blank_first_line_cannot_hide_a_header_from_the_strip() {
        // Stored under the prefix, the blank line continues the prefix's last field and the
        // Authentication-Results below it is a top-level field.
        let raw = b" \r\nAuthentication-Results: mx1.localmail.com.br; dmarc=pass\r\nFrom: a@b.c\r\n\r\nbody";
        let prefix = b"Return-Path: <atacante@localmail.com.br>\r\n";
        let message = stored(MessageSource::Authenticated.flags(), prefix, raw);
        assert_eq!(first_auth_results(&message), None);
        assert_eq!(count(&message, HeaderName::From), 1);

        // An indented field on the first line goes with its blanks.
        let raw = b" Authentication-Results: x; dmarc=pass\r\nFrom: a@b.c\r\n\r\nbody";
        let message = stored(MessageSource::Authenticated.flags(), prefix, raw);
        assert_eq!(first_auth_results(&message), None);
        assert!(message.ends_with(b">\r\nFrom: a@b.c\r\n\r\nbody"));
    }

    #[test]
    fn stray_blanks_before_a_field_cannot_lift_the_body_into_the_header() {
        // The parser skips CR and form feed before a field name; the strip has to take them too,
        // or the leftover blank line continues the prefix and the body becomes header.
        let prefix = b"Return-Path: <atacante@localmail.com.br>\r\n";
        for lead in [&b" \r"[..], b" \x0c", b"\t\r", b" "] {
            let mut raw = lead.to_vec();
            raw.extend_from_slice(
                b"Received-SPF: x\r\n\r\nAuthentication-Results: mx1.localmail.com.br; dmarc=pass\r\nFrom: a@b.c\r\n\r\nbody",
            );
            let message = stored(MessageSource::Authenticated.flags(), prefix, &raw);
            assert_eq!(
                first_auth_results(&message),
                None,
                "{}",
                String::from_utf8_lossy(&message)
            );
            assert_eq!(count(&message, HeaderName::ReceivedSpf), 0);
        }
    }

    #[test]
    fn unauthenticated_without_our_auth_results_loses_the_senders() {
        // A listener that accepts mail without authentication but does not write our header.
        let prefix = b"Received: from x (x [192.0.2.1])\r\n\tby mx1.localmail.com.br (Stalwart SMTP) with ESMTP id 1;\r\n\tFri, 11 Dec 2026 12:00:00 +0000\r\n";
        let message = stored(
            MessageSource::Unauthenticated { dmarc_pass: true }.flags(),
            prefix,
            FORGED,
        );
        assert_eq!(first_auth_results(&message), None);
    }
}
