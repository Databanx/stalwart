# Crates patched by the Databanx fork

`Cargo.toml` replaces these crates.io crates through `[patch.crates-io]`:

| Crate | Version | crates.io tarball sha256 |
|---|---|---|
| `encodify` | 1.0.3 | `ab7f638cb35e10aa08efd439d11ddcbeef7d52dd987c4956a6ff2cc1061020f3` |
| `mail-parser` | 1.0.6 | `6379255df2007202a5aa9999f2fccbff6d74607e04a5692d708eda01c366a1c7` |

The commits `vendor: pristine encodify 1.0.3 and mail-parser 1.0.2 from crates.io`, `vendor: pristine mail-parser 1.0.4 from crates.io` (the v1.2.3 bump) and `vendor: pristine mail-parser 1.0.6 from crates.io` (the v1.3.2 bump) hold the tarballs unchanged (only cargo's `.cargo-ok` marker left out). Every fork change comes after the last one, so `git diff <the 1.0.6 commit> -- patches` shows the whole patch. Code changes are marked `Databanx fork`; the JSON fixtures `mail-parser/resources/eml/regressions/header-views*.json` cannot carry a comment and changed without one.

## Raw 8-bit headers read as Windows-1252

Header bytes that are not UTF-8 used to become U+FFFD. A `Subject` sent in Latin-1 without RFC 2047 (`Solicita\xE7\xE3o de Cota\xE7\xE3o`) was stored as `Solicita��o de Cota��o`, and searching for `cotação` did not find it.

The patched crates keep every valid UTF-8 run and read each byte outside them as Windows-1252, as browsers and Thunderbird do. Windows-1252 contains Latin-1, and the five bytes it leaves undefined (0x81, 0x8D, 0x8F, 0x90, 0x9D) stay U+FFFD, as in mail-parser's own Windows-1252 table.

- `encodify` `src/rfc2047/mod.rs`, `PushUtf8Lossy` (+ `windows_1252`): text outside encoded words in `decode_text`, used for folded unstructured fields and fields with encoded words.
- `mail-parser` `src/fields/mod.rs`, `push_utf8_lossy`: every other header form, including unstructured fields on one line, address display names, parameters such as `filename`, lists, Message-IDs and header names.
- The rest of the diff updates tests that expected U+FFFD and adds `reads_raw_8bit_*` tests.

`crates/email/src/message/jmap/header.rs` (`lossy_text`) applies the same rule to the JMAP Raw form and to the header names in `headers`. Its `raw_8bit_tests` fail if these patches stop being applied.

The fallback is always Windows-1252, never the charset the message declares. That is right for ISO-8859-1 and Windows-1252 senders. A raw ISO-8859-15 `€` (0xA4) reads `¤`, and raw headers in other legacy charsets (ISO-8859-2, KOI8-R, Shift_JIS) come out as Latin mojibake instead of U+FFFD.

Charsets that are declared but wrong are not covered. In Stalwart an encoded word such as `=?utf-8?q?Cota=E7=E3o?=` still gives U+FFFD, because mail-parser decodes encoded words with its own charset decoders. encodify's public `rfc2047::utf8_charset` does fall back to Windows-1252 now, but nothing in the workspace calls it. A body labelled UTF-8 that is really Latin-1 is not covered either.

## Tests

The crates are excluded from the workspace (`exclude = ["patches"]`). Run their suites from a copy outside the repository, because a worktree nested in another checkout makes cargo climb into the outer workspace. mail-parser's own `Cargo.lock` pins encodify 1.0.0, so move it to the patched one first:

```
cp -R patches /tmp/patches-test && cd /tmp/patches-test
(cd encodify && cargo test --lib)
cd mail-parser
P='patch.crates-io.encodify.path="/tmp/patches-test/encodify"'
cargo update -p encodify@1.0.0 --precise 1.0.3 --config "$P"
cargo test --features full_encoding --config "$P"
```

From the workspace: `cargo test -p email --lib raw_8bit`.

## When upstream moves

If an upstream bump requires a newer `mail-parser` or `encodify` than the copy here, or a `cargo update` moves `Cargo.lock` to a newer crates.io release, the patch stops being used. Cargo only prints a warning (`Patch ... was not used in the crate graph`), builds with the crates.io version and the fix is silently gone. A patched crate shows in `Cargo.lock` without `source` and `checksum` lines. `cargo test -p email --lib raw_8bit` catches it. To move to a new version, vendor the new tarball in a commit of its own, re-apply the hunks marked `Databanx fork`, run both suites and the `email` tests. Drop the patch once an upstream release decodes raw 8-bit headers this way.
