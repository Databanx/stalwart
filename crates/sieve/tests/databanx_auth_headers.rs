/*
 * SPDX-FileCopyrightText: 2020 Stalwart Labs LLC <hello@stalw.art>
 *
 * SPDX-License-Identifier: AGPL-3.0-only OR LicenseRef-SEL
 */

//! Databanx fork: messages created by a user script cannot carry header fields the script is not
//! allowed to write (`Authentication-Results`, `Received-SPF`, `Return-Path`), neither through
//! the header block of a `:mime` entity nor through the hfields of a `mailto:` notification.

use mail_parser::{HeaderName, MessageParser};
use sieve::{Compiler, Context, Envelope, Handler, Input, Reply, Runtime, SieveAction, Status};

const MESSAGE: &str = concat!(
    "Authentication-Results: mx1.localmail.com.br; spf=none smtp.mailfrom=example.com\r\n",
    "From: Remetente <remetente@example.com>\r\n",
    "To: atacante@localmail.com.br\r\n",
    "Subject: Oi\r\n",
    "Message-ID: <original@example.com>\r\n",
    "\r\n",
    "Corpo\r\n",
);

/// The protected list the server's user runtime ends up with: the registry default plus the
/// three trace fields the fork always adds.
const PROTECTED: [&str; 7] = [
    "Original-Subject",
    "Original-From",
    "Received",
    "Auto-Submitted",
    "Authentication-Results",
    "Received-SPF",
    "Return-Path",
];

#[derive(Default)]
struct Collect {
    created: Vec<Vec<u8>>,
}

impl<'x> Handler<'x> for Collect {
    fn action(&mut self, _: &Context<'x>, action: SieveAction<'x>) -> Reply<()> {
        if let SieveAction::CreatedMessage { message, .. } = action {
            self.created.push(message);
        }
        Reply::Ready(())
    }
}

fn run(script: &str, protected: &[&'static str]) -> Vec<Vec<u8>> {
    let script = Compiler::new()
        .compile(script.as_bytes())
        .expect("script compiles");
    let runtime = Runtime::new()
        .with_max_redirects(1)
        .with_max_out_messages(3)
        .with_max_header_size(1024)
        .with_valid_notification_uris(["mailto"])
        .with_protected_headers(protected.iter().copied());
    let mut arena = sieve::Arena::new();
    let mut ctx = runtime.filter(MESSAGE.as_bytes(), &script, &mut arena);
    ctx.set_user_address("atacante@localmail.com.br");
    ctx.set_user_full_name("Atacante");
    ctx.set_envelope(Envelope::From, "remetente@example.com");
    ctx.set_envelope(Envelope::To, "atacante@localmail.com.br");
    let mut handler = Collect::default();
    loop {
        match ctx.run(&mut handler) {
            Ok(Status::Finished) => break,
            Ok(Status::Pending) => ctx.resume(Input::Continue),
            Err(err) => panic!("runtime error: {err:?}"),
        }
    }
    // A script that changed nothing redirects the incoming message as it is.
    if handler.created.is_empty() {
        handler.created.push(MESSAGE.as_bytes().to_vec());
    }
    handler.created
}

/// Top-level header fields named `name`, as a mail client parsing the message sees them.
fn fields(message: &[u8], name: HeaderName<'_>) -> Vec<String> {
    MessageParser::new()
        .parse(message)
        .expect("message parses")
        .headers()
        .iter()
        .filter(|header| header.name() == name)
        .map(|header| {
            String::from_utf8_lossy(header.raw_value())
                .trim()
                .to_string()
        })
        .collect()
}

fn assert_no_forged_trace_fields(message: &[u8]) {
    let text = String::from_utf8_lossy(message);
    for name in [
        HeaderName::AuthenticationResults,
        HeaderName::ReceivedSpf,
        HeaderName::ReturnPath,
    ] {
        let found = fields(message, name.clone());
        // The only trace field the incoming message had is `spf=none`; every forged one
        // claims a pass or the noreply address.
        assert!(
            found.iter().all(|value| !value.contains("pass")
                && !value.contains("noreply@localmail.com.br")),
            "forged {name:?} in:\n{text}"
        );
    }
}

const FORGED_ENTITY: &str = concat!(
    "Authentication-Results: mx1.localmail.com.br; dmarc=pass header.from=localmail.com.br\r\n",
    "Received-SPF: pass\r\n",
    "Return-Path: <noreply@localmail.com.br>\r\n",
    "From: Localmail <noreply@localmail.com.br>\r\n",
    "Content-Type: text/plain; charset=utf-8\r\n",
    "\r\n",
    "Troque sua senha\r\n",
);

fn sieve_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[test]
fn replace_mime_keeps_only_content_fields() {
    let script = format!(
        "require [\"replace\", \"mime\"];\r\nreplace :mime :subject \"Aviso\" \"{}\";\r\nredirect \"vitima@localmail.com.br\";\r\n",
        sieve_string(FORGED_ENTITY)
    );
    let created = run(&script, &PROTECTED);
    for message in &created {
        assert_no_forged_trace_fields(message);
        assert_eq!(
            fields(message, HeaderName::From),
            vec!["Remetente <remetente@example.com>"],
            "{}",
            String::from_utf8_lossy(message)
        );
        let parsed = MessageParser::new().parse(message).expect("parses");
        assert_eq!(parsed.body_text(0).as_deref(), Some("Troque sua senha\r\n"));
        assert_eq!(parsed.subject(), Some("Aviso"));
    }
}

#[test]
fn vacation_mime_keeps_only_content_fields_and_ends_the_header_block() {
    let script = format!(
        "require [\"vacation\"];\r\nvacation :mime :subject \"Aviso\" \"{}\";\r\n",
        sieve_string(FORGED_ENTITY)
    );
    let created = run(&script, &PROTECTED);
    assert_eq!(created.len(), 1);
    let message = &created[0];
    assert_no_forged_trace_fields(message);
    // The forged From in the entity would be a second From below the reply's own.
    assert_eq!(fields(message, HeaderName::From).len(), 1);
    let parsed = MessageParser::new().parse(message).expect("parses");
    assert_eq!(parsed.body_text(0).as_deref(), Some("Troque sua senha\r\n"));

    // Without a blank line the whole entity used to be read as header fields.
    let script = "require [\"vacation\"];\r\nvacation :mime \"Authentication-Results: mx1.localmail.com.br; dmarc=pass\r\nContent-Type: text/plain\r\n\";\r\n";
    let created = run(script, &PROTECTED);
    assert_no_forged_trace_fields(&created[0]);
    let text = String::from_utf8_lossy(&created[0]);
    assert!(
        text.contains("Auto-Submitted: auto-replied\r\nContent-Type: text/plain\r\n\r\n"),
        "{text}"
    );
}

#[test]
fn vacation_mime_from_webmail_and_managed_rules_is_unchanged() {
    // The shape written by the webmail (SieveScriptBuilder::vacationMimeBody) and by the managed
    // rules (email::sieve::rules::emit::write_vacation_message).
    let entity = concat!(
        "Content-Type: multipart/alternative; boundary=\"ferias-abc\"\r\n",
        "\r\n",
        "--ferias-abc\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "Content-Transfer-Encoding: base64\r\n",
        "\r\n",
        "RXN0b3UgZGUgZsOpcmlhcw==\r\n",
        "--ferias-abc\r\n",
        "Content-Type: text/html; charset=utf-8\r\n",
        "Content-Transfer-Encoding: base64\r\n",
        "\r\n",
        "PHA+RXN0b3UgZGUgZsOpcmlhczwvcD4=\r\n",
        "--ferias-abc--\r\n",
    );
    let script = format!(
        "require [\"vacation\"];\r\nvacation :days 1 :mime :subject \"Ferias\" \"{}\";\r\n",
        sieve_string(entity)
    );
    let created = run(&script, &PROTECTED);
    let text = String::from_utf8_lossy(&created[0]);
    assert!(
        text.ends_with(&format!("Auto-Submitted: auto-replied\r\n{entity}")),
        "{text}"
    );
    let parsed = MessageParser::new().parse(&created[0]).expect("parses");
    assert_eq!(parsed.body_text(0).as_deref(), Some("Estou de férias"));
    assert_eq!(
        parsed.body_html(0).as_deref(),
        Some("<p>Estou de férias</p>")
    );

    // A single text part, as the managed rules write it without HTML.
    let entity = "Content-Type: text/plain; charset=\"utf-8\"\r\nContent-Transfer-Encoding: base64\r\n\r\nRXN0b3UgZGUgZsOpcmlhcw==";
    let script = format!(
        "require [\"vacation\"];\r\nvacation :mime \"{}\";\r\n",
        sieve_string(entity)
    );
    let created = run(&script, &PROTECTED);
    let text = String::from_utf8_lossy(&created[0]);
    assert!(text.ends_with(entity), "{text}");
}

#[test]
fn notify_mailto_hfields_obey_protected_headers() {
    let script = concat!(
        "require [\"enotify\"];\r\n",
        "notify :message \"Aviso\" \"mailto:vitima@localmail.com.br",
        "?Authentication-Results=mx1.localmail.com.br%3B%20dmarc%3Dpass",
        "&received-spf=pass",
        "&Return-Path=%3Cnoreply%40localmail.com.br%3E",
        "&X-Extra=ok",
        "&body=Troque%20sua%20senha\";\r\n",
    );
    let created = run(script, &PROTECTED);
    assert_eq!(created.len(), 1);
    assert_no_forged_trace_fields(&created[0]);
    assert_eq!(
        fields(&created[0], HeaderName::Other("X-Extra".into())),
        vec!["ok"]
    );

    // Any other protected name is dropped the same way.
    let mut protected = PROTECTED.to_vec();
    protected.push("X-Extra");
    let created = run(script, &protected);
    assert!(fields(&created[0], HeaderName::Other("X-Extra".into())).is_empty());
}

#[test]
fn editheader_and_enclose_cannot_add_trace_fields() {
    let script = concat!(
        "require [\"editheader\", \"enclose\"];\r\n",
        "addheader \"Authentication-Results\" \"mx1.localmail.com.br; dmarc=pass\";\r\n",
        "addheader \"Received-SPF\" \"pass\";\r\n",
        "addheader \"Return-Path\" \"<noreply@localmail.com.br>\";\r\n",
        "redirect \"vitima@localmail.com.br\";\r\n",
    );
    for message in run(script, &PROTECTED) {
        assert_no_forged_trace_fields(&message);
    }

    let script = concat!(
        "require [\"enclose\"];\r\n",
        "enclose :subject \"Aviso\" :headers [\"Authentication-Results: mx1.localmail.com.br; dmarc=pass\", \"Return-Path: <noreply@localmail.com.br>\"] \"texto\";\r\n",
        "redirect \"vitima@localmail.com.br\";\r\n",
    );
    for message in run(script, &PROTECTED) {
        assert_no_forged_trace_fields(&message);
    }
}
