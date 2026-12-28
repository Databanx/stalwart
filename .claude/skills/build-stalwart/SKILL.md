---
name: build-stalwart
description: Use when building, releasing, or testing the Databanx fork of stalwart for production. Covers the production feature set, the local Docker ARM64 build environment, the binary distribution to mx1, the in-place swap procedure on the 1.0 unit (stalwart-v1), and the `vX.Y.Z-databanx-N` tag convention. Trigger phrases include "build the fork", "compile stalwart", "make a databanx tag", "deploy the patches", "ship to the mx servers", "test the binary on the server".
version: 3.0.0
---

# Building the Databanx fork of stalwart

The build is **slow and expensive to redo** — get the feature set right the first time. A cold build in the local Docker builder takes ~13 min (18 cores); the LTO fat + codegen-units=1 link step alone is several minutes. A version bump touches every workspace crate, so even with the cache warm expect ~15–17 min (v0.16.23: 14m46s; v0.16.26: 17m11s; v0.16.27: 17m39s). The 1.0.0 build took 15m39s cold and 12m12s warm; 1.0.1 took 28m59s and 1.1.0 16m03s.

## Hosts

- **Dev workstation** (Apple Silicon Mac, OrbStack) — **the build host**. Release binaries are produced in a local Linux ARM64 container (see "Docker build environment"). Native macOS builds are NOT release artifacts; macOS `cargo check -p <crate>` is fine for fast patch validation.
- **`mx1`** — the only production host. **It has no toolchain.** Always copy the built binary in, never try to build there. `mx2`/`mx3` were TERMINATED on 2026-10-23 (only `mx1` had been active since 2026-10-13). Check the `localmail-server-ops` skill for the current topology.

> **History (2026-06-11):** mx1 used to be the build host (`~/stalwart-build`). The Oracle downsize to 2 vCPU / 8 GB wiped `~/stalwart-build` and `~/.cargo`/`~/.rustup`. The FDB client libs (7.4.6) are still installed on mx1, but do not rebuild the toolchain there — the build now lives in Docker on the workstation, which is faster and doesn't compete with production for CPU.

**Production runs Stalwart 1.0 since 2026-10-27 05:57 UTC** (`v1.0.0-databanx-1`, after the `stalwart-migrate` cutover from 0.16.27) and **`v1.0.1-databanx-1` since 2026-10-29 17:04 UTC** (sha256 `92de7588…`), then **`v1.1.0-databanx-1` since 2026-11-12 00:49 UTC** (sha256 `10f956ff…f73a0fa`, 84,067,840 bytes; backup `stalwart.bak-v1.0.1-databanx-1-20261112-004908`), then **`v1.2.1-databanx-1` since 2026-11-28 22:12 UTC** (native FDB client, sha256 `63c92ecb…11d9c0`, 86,034,136 bytes; backup `stalwart.bak-v1.1.0-databanx-1-20261128-221225`), then **`v1.2.1-databanx-2` since 2026-12-02 01:04 UTC** (PRs #32 + #33 on top of `-1`, sha256 `d7eaea90…ee9ef`, 86,099,672 bytes; backup `stalwart.bak-v1.2.1-databanx-1-20261202-010438`), then **`v1.2.1-databanx-3` since 2026-12-03 12:17 UTC** (sha256 `3d7e7995…`; backup `stalwart.bak-v1.2.1-databanx-2-20261203-121754`), then **`v1.2.4-databanx-1` since 2026-12-09 01:16 UTC** (sha256 `53bd6150…35bb`, 89,442,232 bytes; backup `stalwart.bak-v1.2.1-databanx-3-20261209-011559`; `v1.2.3-databanx-1` was skipped). Confirm what is running before a bump (`/opt/stalwart-v1/bin/stalwart --version` and `sha256sum` against the tag message) instead of trusting this line:

- systemd unit `stalwart-v1`, binary `/opt/stalwart-v1/bin/stalwart` (`stalwart:stalwart`), bootstrap config `/etc/stalwart-v1/config.json` (data store only), plus the unit's env file. Everything else lives in the registry, stored in the FDB cluster `fdb-v1` (`/etc/foundationdb-v1/fdb.cluster`), and is read and changed over JMAP (`x:*` objects) or `stalwart-cli` ≥ 1.0.14.
- The unit only starts while the marker `/etc/stalwart-v1/VIRADA-AUTORIZADA` exists (`ConditionPathExists`), and `ExecStartPre=/opt/stalwart-v1/bin/guard.sh stalwart.service` refuses to start while the 0.16 unit is active.
- The 0.16 unit `stalwart` (`/opt/stalwart/bin/stalwart`, `/opt/stalwart/etc/config.toml`) is stopped and disabled, and its drop-in `stalwart.service.d/no-v1.conf` keeps it from starting while the marker exists. The old FDB cluster (`foundationdb`, `/etc/foundationdb/fdb.cluster`) is stopped with its data kept.
- Listeners: 25 / 465 / 587 / 993 / 995 / 4190 / 8080 (7 `network.listen-start` on boot).

## Production feature set

The upstream `default = ["rocks", "enterprise"]` in `crates/main/Cargo.toml` is **wrong for this deployment** — RocksDB is not used. Production (verified against the 1.0 registry on `mx1`, 2026-10-27) uses **only**:

| Component | Backend | Feature |
|---|---|---|
| Data store + lookup + `directory.internal` | FoundationDB | `foundationdb` (native Rust client since 1.2.0; `foundationdb-c` is the `libfdb_c` fallback) |
| Blob store | R2 (S3-compatible) | `s3` |
| Coordinator + in-memory (`x:Coordinator`, `x:InMemoryStore`) | Redis | `redis` |
| Search index | FoundationDB (`SearchStore` = Default) since the 1.0 cutover | — |
| Enterprise features | — | `enterprise` |

Meilisearch (the FTS backend on 0.16) is no longer used. Its client is compiled in regardless of features, so it still shows up in the `strings` check below.

So the build is:

```
cargo build --release -p stalwart \
    --no-default-features \
    --features "foundationdb s3 redis enterprise"
```

`-p stalwart` is required since v1.2.3: the optional dependencies of `store` became `dep:` entries, so `--features foundationdb` at the workspace root fails with `package store does not have feature foundationdb`. Upstream's changelog says the root form used to link `libfdb_c` as well (through `store`'s implicit `foundationdb` feature); our v1.2.1 binaries showed 0 `libfdb_c` strings, so check `ldd`/`strings` if that ever matters.

(`JEMALLOC_SYS_WITH_LG_PAGE=16` must be in the environment — the builder image sets it; see below.)

**Reference size**: the stripped aarch64 binary grows slowly with upstream (v0.16.8: ~63 MB; v0.16.20: 69.6 MB; v0.16.22: 70.1 MB; v0.16.23: 70.3 MB; v0.16.26: 70.4 MB; v0.16.27: 70.6 MB; v1.0.0: 82.5 MB, i.e. 82,494,656 bytes, an upstream jump with the same backends; v1.0.1: 82,430,080 bytes; v1.1.0: 84,067,840 bytes, +1.6 MB from the new `crypto` crate, encryption gateway and passkeys, same backend counts; v1.2.1: 86,034,136 bytes, +2 MB mostly from the native FDB client crate `fdb`, FoundationDB string count 10). Compare against the previous release's size in its tag message, not against a fixed number. A jump of several MB from one release to the next means someone re-added a backend — check the rustc invocation for `--cfg feature="rocks"` etc. The backend `strings` check below is the real test.

**Do not add `rocks`, `sqlite`, `postgres`, `mysql`, `nats`, `azure`, `zenoh`, or `kafka`** unless you have first verified the production config actually references that backend. Each one drags in a heavy dependency that bloats the binary and lengthens the build with zero runtime benefit. If a future config change adds a backend, update the feature list *and* this table — don't preemptively pad it.

**Symptom of a missing feature**: the server boots and immediately exits with `Startup failed: Binary was not compiled with the selected data store backend` (or analogous for blob/coordinator). If you see this, the binary is wrong — the config is fine.

## Docker build environment

Image `stalwart-builder-arm64`: Ubuntu 24.04 (same glibc as the mx hosts) + FDB client 7.4.6 (same as the cluster) + rustup stable + `JEMALLOC_SYS_WITH_LG_PAGE=16` baked in (the Oracle ARM64 kernels use 16 KiB pages; without it jemalloc panics at **runtime**, not build time). Since 1.2.0 the `foundationdb` feature is a native Rust client and the FDB client package is unused (harmless); it is only needed if you fall back to `foundationdb-c`.

Stalwart 1.0 needs **rustc ≥ 1.98**. The image was recreated on 2026-10-27 (`sha256:aa09b143…`, rustc 1.99.1) after the previous one vanished from OrbStack; an image older than that may carry a stable toolchain that is too old — check `rustc --version` inside it before a long build.

Dockerfile (recreate at `/tmp/stalwart-builder/Dockerfile` if the image is gone):

```dockerfile
FROM ubuntu:24.04

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential clang libclang-dev pkg-config libssl-dev \
    curl ca-certificates git adduser \
    && rm -rf /var/lib/apt/lists/*

# FoundationDB client 7.4.6 (same as mx1).
# NOTE: the release asset is _aarch64.deb, NOT _arm64.deb.
# `adduser` above is a hard dep of this package on minimal images.
RUN curl -fsSL -o /tmp/fdb-clients.deb \
    https://github.com/apple/foundationdb/releases/download/7.4.6/foundationdb-clients_7.4.6-1_aarch64.deb \
    && dpkg -i /tmp/fdb-clients.deb && rm /tmp/fdb-clients.deb

RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --default-toolchain stable --profile minimal
ENV PATH=/root/.cargo/bin:$PATH

# 16 KiB-page ARM64 kernels on the Oracle hosts
ENV JEMALLOC_SYS_WITH_LG_PAGE=16

WORKDIR /src
```

```
docker build -t stalwart-builder-arm64 /tmp/stalwart-builder
```

### Standard build flow

Run it from inside the worktree you are building (branch `update/<version>` with the fork patches applied), so `/src` is that tree:

```
SRC=$(git rev-parse --show-toplevel)
docker run --rm --name stalwart-build \
  -v "$SRC":/src \
  -v stalwart-cargo-registry:/root/.cargo/registry \
  -v stalwart-cargo-git:/root/.cargo/git \
  -v stalwart-target:/target \
  -e CARGO_TARGET_DIR=/target \
  stalwart-builder-arm64 \
  bash -xc 'cargo build --release -p stalwart --no-default-features --features "foundationdb s3 redis enterprise"'
```

The `bash -x` wrapper echoes the cargo command into the build log, so the review gate can confirm the feature set from the log instead of inferring it from the compiled crates (the v0.16.27 review had to infer it).

The named volumes (`stalwart-cargo-registry`, `stalwart-cargo-git`, `stalwart-target`) keep the cargo cache off the slow macOS bind mount and survive OrbStack restarts. Build time: ~13 min cold on 0.16, 15m39s cold on 1.0.0, a few minutes warm. Do not `docker volume rm` them casually.

Extract the binary and smoke-test it **inside the container** (it is a Linux aarch64 ELF; up to 1.1.0 it also linked `libfdb_c.so`, since 1.2.0 `ldd` must show no `libfdb_c`):

```
docker run --rm -v stalwart-target:/target -v /tmp/stalwart-out:/out \
  stalwart-builder-arm64 bash -c 'cp /target/release/stalwart /out/ && /out/stalwart --version'
```

If OrbStack is memory-capped (`orb config show` → `memory_mib`), 16 GB is enough but tight for the LTO link; it was raised to 65536 on 2026-06-11. Changing it requires `orb stop` / `orb start` (kills running builds; the volumes preserve the cache).

### Verifying linked backends in the stripped binary

The release profile sets `strip = true`, so Rust module paths are gone — grep for **library-level markers** that survive stripping:

```
BIN=/tmp/stalwart-out/stalwart

# wanted backends — each count should be >= 1
# (Meilisearch is unused since 1.0 but always compiled in; v1.0.0-databanx-1: FoundationDB 7, x-amz 1, redis-rs 1, Meilisearch 4)
for m in "FoundationDB" "x-amz-content-sha256" "redis-rs" "Meilisearch"; do
    echo -n "$m: "; strings $BIN | grep -c "$m"
done

# should all be zero
for m in librocksdb tokio_postgres mysql_async rusqlite async_nats; do
    echo -n "$m: "; strings $BIN | grep -c "$m"
done
```

## Workstation shell gotchas (read this first)

- **SSH to the mx hosts can hang on a dead agent socket** in non-interactive harness shells (`ssh-add -l` itself hangs). Use `ssh -o IdentityAgent=none mx1 ...` — the `~/.ssh/databanx` key works without the agent. Symptom of the trap: the ssh process sits forever with no output and no error.
- **`git commit` / `git tag -a` hang on SSH commit signing** without a TTY (`ssh-keygen -Y sign` waits for a passphrase prompt that never comes). Use `git -c commit.gpgsign=false ...` / `git -c tag.gpgsign=false ...` for commits and tags made from the harness. Symptom: git sits silently; `ps` shows an `ssh-keygen -Y sign` child.
- **Pass long messages by file, never by `$(cat <<EOF...)` HEREDOC.** This applies to both `git tag -a` and `gh pr create --body` — the HEREDOC form has hung silently from the shell harness multiple times. Write the file with the `Write` tool, then pass it via `-F` / `--body-file`:

  ```
  git -c tag.gpgsign=false tag -a v0.16.8-databanx-1 -F /tmp/tag-msg.txt
  gh pr create --repo Databanx/stalwart --base main --head update/v0.16.8 \
      --title "Update to v0.16.8 with fork patches" --body-file /tmp/pr-body.md
  ```

  If you do hit the hang, `kill <pid>` clears it; verify with `git ls-remote --tags origin` / `gh pr list` before retrying — the resource may already have been created.

## Update flow (new upstream version)

This flow covers 1.x point releases (and, as history, 0.16.x). The 0.16 → 1.0 move was **not a bump**: new database layout, no in-place upgrade, data copied to a new store with `stalwart-migrate`, which reads only from 0.16.27 (https://stalw.art/docs/migration/upgrade-0-16/, read on 2026-10-26), registry schema renamed and renumbered, fork patches rewritten. That migration is documented in `localmail-server/docs/stalwart-v1/` (private repo). A 1.x point release is a normal bump again: same store, binary swap.

1. `git fetch upstream --tags` and compare with the fork's latest `vX.Y.Z-databanx-N` tag. Read the new `CHANGELOG.md` entries and check which ones touch our backends (FoundationDB, Redis, S3, the FDB search store, OIDC) — that is the case for bumping.
2. `git checkout -b update/vX.Y.Z vX.Y.Z` (the upstream tag).
3. Cherry-pick the fork commits from the previous release, oldest first. List them in two parts: the bump branch itself (`git log --reverse --no-merges --oneline vPREV..vPREV-databanx-1`), then whatever landed on `main` after it (`git log --reverse --no-merges --ancestry-path --oneline vPREV-databanx-1..origin/main`). Do **not** use `upstream..origin/main`, which also lists every stale copy from older bumps (and, since the 1.0 merge, every 0.16 patch), and do not use `--first-parent` from a later `-databanx-N` tag: when that release was cut from a branch off `main` (v0.16.26-databanx-2), first-parent walks `main`'s own history and lists stale copies too. The hashes change on every bump (they are cherry-picks), so identify the commits by subject; the hashes below are the ones on `update/v1.1.0`. As of v1.1.0 (10 commits) they were the list below; on v1.2.1 the OIDC commit was retired (see its entry) and the `allowed-pr-authors.txt` removal was folded into the workflows commit while resolving its conflict:
   - `c74772233 ci: remove os workflows do upstream na v1.0.0` — conflicts whenever upstream touches `.github/` (v1.1.0: modify/delete on `workflows/ci.yml`). Resolution: `git rm` every upstream workflow (1.0 has no `tests/`, so `test.yml` goes too) and keep the fork's `dependabot.yml` (cargo only), then `git -c core.editor=true cherry-pick --continue`.
   - `90ccaed96 ci: remove .github/allowed-pr-authors.txt do upstream na v1.0.1` — a commit of its own since v1.0.1-databanx-1, because the workflows commit does not remove that file. It comes last in the list; after the cherry-picks, `git ls-tree -r --name-only HEAD .github` must show only the templates, `README.md` and `dependabot.yml`.
   - `e0b35ee0e docs: traz a skill build-stalwart e docs/databanx do main para a v1.0.0` + `786fa7b05 docs: traz o .github/README.md citado pelo dependabot do fork` + `3ce3ac17f docs: update build-stalwart skill for the 1.0 production`, plus the docs-only commits made on `main` after the previous tag, so the branch carries the current skill.
   - `0f2434371 fix: count OIDC password attempts towards fail2ban` (rewritten for 1.0: `Basic` against an external OIDC directory now emits `AuthEvent::Failed` with `AccountName`; two unit tests in the same crate, run with `cargo test -p directory basic_credentials`). Was needed up to v1.1.0. **Retired on v1.2.1**: upstream `OpenIdDirectory::authenticate` now returns `AuthEvent::Failed` (CHANGELOG 1.2.1, "Auth"), and `Server::auth_failure` counts it with the request's username, so the auto-ban works the same; the only loss was `AccountName` on that error's log line, and v1.2.3 puts it back (`auth.failed` from OIDC, LDAP and SQL directories carries the account name). Do not bring it back.
   - `662a52044`, `757c8b520`, `0fb082399`, `47233f47e` + the follow-up that budgets bytes — SearchSnippet/get fetches blobs concurrently (`crates/jmap/src/email/snippet.rs`): up to `SNIPPET_BLOB_CONCURRENCY` = 8 in flight, admitted while the bytes of the downloads in flight plus the next one's size (capped at the budget) fit `SNIPPET_PARALLEL_MAX_BYTES` (16 MiB; `admits()`), because 1.0 reserves read memory per download. Messages above `SNIPPET_MAX_MESSAGE_BYTES` (8 MiB) are not downloaded: their snippet has the subject match only. **Constants, no registry property**, so there is no discriminant to collide anymore.
   - `search: walk phrase searches window by window` — a quoted phrase on the internal index is answered by the `WindowedWalk` of `Email/query` (`crates/jmap/src/email/query.rs` `phrase_total_bound`, `query/window.rs`, `SearchStore::supports_windowed_phrases` and `filter_candidates` in `crates/store/src/dispatch/search.rs`, `Store::query_account_candidates` in `crates/store/src/search/query.rs`, `QueryFilter::has_phrase` in `crates/email/src/message/query/filter.rs`): the phrase is verified only in the window of messages being walked, in `receivedAt` order, and the walk stops when the page is full. With `calculateTotal` and more than `PHRASE_EXACT_TOTAL_ROWS` (2048) candidates the total is the number of messages that have all the words (an upper bound, a deliberate deviation from RFC 8620). If `WindowedWalk::of`, `TextWindow::new` or `filter_candidates` change upstream, re-check this patch.
   - `Search: ignore diacritics in the internal index (locacao = locação)` + `Search: review follow-ups (reaccent stem only as stem*, calendar exact word)` (PR #32).
     - **What it does:** the internal index also writes position-less accent-folded terms (`folded`, `folded_stem`) next to the normal ones, so `locacao` finds `locação`. The Standard term group grew from 4 to 8 terms. Quoted phrases stay accent-sensitive.
     - **Files:** `crates/nlp/src/fold.rs` (+ `pub mod fold` in `crates/nlp/src/lib.rs`), `crates/store/src/search/tokenize.rs`, `term.rs` and `leaf.rs`; snippets in `crates/nlp/src/language/search_snippet.rs`, the stemmer in `stemmer.rs`, the calendar filter in `crates/groupware/src/calendar/instance_filter.rs`. New dependency `unicode-normalization = "0.1.26"` in `crates/nlp/Cargo.toml` and `Cargo.lock`; `Cargo.lock` is the likeliest conflict on a cherry-pick.
     - **Reindex and rollback:** the folded terms only exist for documents indexed by a binary with this patch. Old documents keep matching as before until `StoreMaintenance` `reindexAccounts`. Document encoding and key layout are unchanged, so rolling back to a binary without it is safe.
     - **When to re-check it:** if upstream changes the tokenizer, the term groups in `leaf.rs`, the indexer in `term.rs` (`AccountIndexer`), `search_snippet.rs` or the stemmer.
   - `vendor: pristine encodify 1.0.3 and mail-parser 1.0.2 from crates.io` + `vendor: pristine mail-parser 1.0.4 from crates.io` (v1.2.3 bump) + `vendor: pristine mail-parser 1.0.6 from crates.io` (v1.3.2 bump) + `fix: read raw 8-bit header bytes as Windows-1252 instead of U+FFFD`. When upstream moves mail-parser again, add another pristine-vendor commit before the fix, as the 1.0.4 and 1.0.6 ones do.
     - **What it does:** header bytes that are not UTF-8 are read as Windows-1252 instead of U+FFFD, so a Latin-1 `Subject` sent without RFC 2047 reads "Solicitação", not "Solicita��o". This applies to the stored envelope, the JMAP and IMAP forms, Sieve, the spam filter's subject rules, threading and the subject and address terms of the search index. Header fields indexed without a form (`key_value` in `index/search.rs`) still index nothing when the value is not UTF-8.
     - **Trade-off:** the fallback is always Windows-1252, never the charset the message declares. For Brazilian senders (ISO-8859-1 / Windows-1252) that is right; a raw ISO-8859-15 `€` (0xA4) shows as `¤`, and raw headers in other legacy charsets (ISO-8859-2, KOI8-R, Shift_JIS) come out as Latin mojibake. The webmail's own repair (`RawSubjectDecoder`, webmail PR #695) only runs on subjects with U+FFFD, so it stops seeing new mail of that kind; keep it for the mail stored before this patch.
     - **Files:** the two crates are copied into `patches/` and wired with `[patch.crates-io]` and `workspace.exclude` in `Cargo.toml`. In `Cargo.lock` they have no `source`/`checksum`. The fork hunks are marked `Databanx fork`, and `patches/README.md` has the provenance and how to run their suites. `crates/email/src/message/jmap/header.rs` (`lossy_text`) applies the same rule to the JMAP Raw form.
     - **Check at every bump:** `cargo test -p email --lib raw_8bit` must pass. If upstream requires a newer `mail-parser`/`encodify`, cargo only warns `Patch ... was not used` and the fix is gone. Re-vendor the new tarball in a commit of its own and re-apply the hunks (`patches/README.md`). The fork has no CI and the release build runs no tests, so also check the build itself: the log must show `Compiling encodify v1.0.3 (/src/patches/encodify)` and `Compiling mail-parser v1.0.6 (/src/patches/mail-parser)` (the vendored version), and `strings $BIN | grep -c 'patches/mail-parser'` must be at least 1.
     - **Already stored mail:** the envelope (`subject`, address names) is built at ingestion and keeps the U+FFFD. Only the `header:*:as*` forms, re-parsed on read, change. `AccountMaintenance` `reindex` fixes searching by subject (the indexer re-parses the raw header), but not by sender or recipient name, which the indexer reads from the envelope. No task rebuilds the metadata.
     - **Threading across the swap:** a thread is looked up by the hash of the stored subject (`ingest.rs`), and so is the SMTP duplicate check. A raw 8-bit reply to a message stored before the swap hashes the decoded subject, misses the old hash and starts a new thread; a re-delivered old message is no longer recognised as a duplicate. New conversations thread better than before, because a reply sent from the webmail with the correct subject now matches the original.
     - **Validated end to end (2026-12-02):** A/B on the workstation, patched binary on FDB 7.4.6 against the official `stalwartlabs/stalwart:v1.2.1` image, same 6 messages over SMTP. With the patch the subject, display names and attachment name come out right in the JMAP envelope, the Text and Raw forms and the IMAP ENVELOPE. A Sieve rule `header :contains "subject" "Cotação"` matches, the reply joins the original thread, and `subject:`/`from:` search finds the message. The only spam-score change was `SUBJECT_HAS_CURRENCY` once the `€` became visible. The 5 undefined bytes still give U+FFFD.

   Use `git -c commit.gpgsign=false cherry-pick ...`. Not ported to 1.0, don't bring them back: the `receivedAt` sort fixes (PR #25; 1.0 sorts from the message cache), the `SnippetConcurrency` property and its discriminant moves, `fix: correct total count with collapseThreads` (upstream fixed it in v0.16.12) and the rust-s3 pin (upstream moved to rust-s3 0.38.0 in v0.16.26).
4. **0.16 only (history): validate the `Property` enum.** On 0.16 the SearchSnippet patch added `Property::SnippetConcurrency` with a hardcoded discriminant, and upstream variants in the same range auto-merged into **two variants with the same number** without any conflict marker. The 1.x patch has no property, so skip this step on 1.x; on 1.x, check instead that `SNIPPET_BLOB_CONCURRENCY` / `SNIPPET_PARALLEL_MAX_BYTES` / `SNIPPET_MAX_MESSAGE_BYTES` survived the cherry-pick and that upstream did not change the per-download memory reservation they are sized against. The 0.16 check was:

   ```
   python3 -c "
   import re; src=open('crates/registry/src/schema/properties.rs').read()
   body=re.search(r'pub enum Property \{(.*?)\n\}', src, re.S).group(1)
   v=[int(x) for x in re.findall(r'^\s+\w+ = (\d+),', body, re.M)]
   print(len(v), min(v), max(v), 'dup:', [x for x in set(v) if v.count(x)>1])"
   grep -n 'const COUNT' crates/registry/src/schema/properties_impl.rs
   ```

   Expected: `len == max+1`, `min == 0`, `dup: []`, and the `Property` `const COUNT` equal to `len`. On a collision, move `SnippetConcurrency` to the first free number and fix the reverse-parse arm (`NNN => Some(Property::SnippetConcurrency)` in `properties_impl.rs`) and `const COUNT`. In `structs_impl.rs`, keep `snippet_concurrency` **last** in pickle/unpickle and adjust `Map::with_capacity` (upstream value + 1). It has collided on most bumps (v0.16.26: upstream `ServerId = 934` → moved to 935).
5. Validate: `cargo check -p registry -p jmap -p directory` (native macOS is fine for this). The unused-import warnings in `common`/`jmap`/`services` come from feature flags upstream — not ours.
6. Push the branch, build in Docker, verify backends, tag.
7. **Review gate — mandatory before opening the PR.** Launch a review agent (see "Review gate" below) and fix what it finds. Only then open the PR to `main` (merge commit, like the previous `update/*` PRs), with the review verdict in the PR body.
8. **Review gate again before swapping production** if anything changed after the first review (merge of `origin/main` into the branch, conflict resolution, rebuilt binary). Do not touch `/opt/stalwart-v1/bin/stalwart` without an approved review of the exact tree and binary being deployed.

### Deploy notes for v1.0.2 → v1.1.0 (from the upstream CHANGELOG, read on 2026-11-09)

The bump after `v1.0.1-databanx-1` goes straight to v1.1.0, so the upgrade notes of three releases apply to one swap. None is a store migration, but **the binary rollback to 1.0.1 only works while 1.1.0 has not written new enum variants to the registry** (see "Rollback"). Check each before the swap:

- **New permissions on the default roles (1.0.2, 1.0.3, 1.1.0).** Default roles are only created on a fresh install, so an upgraded server lacks the new permissions (encryption settings, external public keys, S/MIME trust anchors, `sysPasskey*`). Upstream's fix is to start once with `STALWART_UPDATE_ROLE_PERMISSIONS=true` in the unit's env file, then remove it and restart. **Do not do this on the swap itself**: it writes `Permission` ids 643–666 into the default roles, and 1.0.1 (max id 642) cannot deserialize a role that carries them, so after a rollback every account on the default User and System Administrator roles fails to log in. Export the roles first (`x:Role/get`), run the variable only after the observation period, once rollback to 1.0.1 is off the table.
- **`firstParty` is gone from `OAuthClient` (1.0.3, not in the CHANGELOG).** A client is first-party only when its client id belongs to an `x:Application`; any other registered client gets just the scopes it requests. List `x:OAuthClient` before the swap and check for clients that relied on `firstParty: true`.
- **Stalwart OAuth scopes (1.0.3).** Third-party apps (not the WebUI) that manage app passwords, API keys or account settings need `urn:stalwart:oauth:scope:security`, `urn:stalwart:oauth:scope:settings` or `urn:stalwart:oauth:scope:full`. With an external OpenID Connect provider the scopes are created in the provider and assigned to the apps. Check which Databanx apps call those APIs with a provider token before the swap.
- **Encryption at rest (1.0.2).** Accounts that had it enabled are set to `Disabled` on upgrade until the key is selected again, and `Email.encryptAtRest` became `atRestEnable` in the new `Encryption` settings (enabled by default). Check whether any account uses it.
- **Passkeys (1.1.0)** are for the internal directory only and use the public URL host as relying party ID; nothing to do with the external OIDC directory.

**Result of the v1.1.0-databanx-1 swap (2026-11-12 00:49:10 UTC).** About 1 s between `stop` and `start`, 7 listeners 3 s later. The boot logged the usual single `registry.build-warning` (DnsResolver) and no ERROR or `auth.error`; in the first 21 minutes mail was sent and received (also tested by hand from the webmail) and the queue kept draining. Checked on `mx1` right before the swap: 0 `x:OAuthGrant`, one `x:OAuthClient` (`localdrive-sync`, `firstParty: false`), no account with encryption at rest, compression `lz4`; the four roles were identical before and after. Webmail sign-in through the external OIDC provider creates no grant, so the grant count stayed at 0 after the swap. **Was pending, done on 2026-11-29 (see the v1.2.1-databanx-1 swap):** start once with `STALWART_UPDATE_ROLE_PERMISSIONS=true` after the observation period (it ends the rollback to 1.0.1), then set `PRIOR_TAG` below to `v1.1.0-databanx-1` for the next bump.

**A "high" outbound queue around 00:00–03:00 UTC is the daily DMARC aggregate report batch, not a delivery problem.** Stalwart queues 30–80 reports at midnight UTC (queue `report`, return path at `databanx.com.br`, received from `127.0.0.1`, status `Scheduled`, `retryCount` 0) and spreads their delivery over the next three hours. Before blaming a swap, list `x:QueuedMessage` and group by `queueName` and recipient status; user mail stuck in the queue shows as `TemporaryFailure` with a `retryCount` above 0. The queue lives in FoundationDB and survives the restart.

### Deploy notes for v1.1.1 → v1.2.1 (from the upstream CHANGELOG, read on 2026-11-28)

- **Native FoundationDB client.** The `foundationdb` feature now builds the Rust client in `crates/fdb` (no `libfdb_c`, protocol `Negotiate`, FDB 7.1–8.0). The review gate checked that the key/value layout matches the `foundationdb_c` backend (chunking, blobs, counters) and ran a Docker test against FDB 7.4.6: data written by 1.0.1 (C client) read by 1.2.1 and back, identical hashes. Fallback if it misbehaves: rebuild with `foundationdb-c` instead of `foundationdb`.
- **`config.json` format.** The 1.2 schema replaced `clusterFile` with `cluster: {File: {path}}` plus `tls` and `protocol`. `parse_data_store` (`crates/store/src/registry/local.rs`) still accepts the old `clusterFile` and does not rewrite the file. Before the swap: `jq . /etc/stalwart-v1/config.json` must show `clusterFile` = `/etc/foundationdb-v1/fdb.cluster`, and back the file up next to the binary backup. The native client ignores `FDB_CLUSTER_FILE` and `FDB_NETWORK_OPTION_*`, so without `clusterFile` it would fall back to `/etc/foundationdb/fdb.cluster` (the stopped 0.16 cluster). Without a reachable FDB the boot now fails after ~10 s (`Restart=on-failure` covers it).
- **New permissions (1.2.0):** `sysMailRule*`, `sysBlockedSender*`, `sysSafeSender*`, `sysCalendarSettings*`, admin `sysExchangeGet`/`sysExchangeUpdate` (`Permission` 667–683). Same rule as before: **not** on the swap; `STALWART_UPDATE_ROLE_PERMISSIONS` once after the observation period, and it writes 643–683 in one go.
- **WebUI 2.1.1.** The `.../releases/download/v2/webui.zip` asset already tracks 2.1.1 (checked 2026-11-28), so run `UpdateApps` after the swap; no URL change.
- **Exchange** (EWS/MAPI/ActiveSync) is a default feature we leave out with `--no-default-features`.

**Result of the v1.2.1-databanx-1 swap (2026-11-28 22:12:26 UTC).**
- **Downtime and boot:** about 1.3 s between `stop` and `start`, 7 listeners 2 s later, `NRestarts=0`. The boot logged `store.foundationdb-cluster-opened` with `path = "/etc/foundationdb-v1/fdb.cluster"`, read from the legacy `clusterFile` in `config.json`, which was not rewritten. The only WARN was the usual `registry.build-warning` (DnsResolver); there was no ERROR and no `auth.error`.
- **Traffic:** `auth.success` and `auth.failed` were both logged within minutes. The first inbound delivery was at 22:16:11 UTC (`message-ingest.ham`, a test from Gmail).
- **WebUI:** `UpdateApps` logged `resource.application-updated` from the `v2` URL.
- **Checked on `mx1` right before the swap:**
  - the `config.json` keys;
  - the unit's `.env` has only the backup `FDB_*` variables, none read by the client;
  - 0 `x:OAuthGrant`;
  - roles unchanged (User 235, Admin 641), so `STALWART_UPDATE_ROLE_PERMISSIONS` never ran, not on 1.1.0 either.
- **Saved under `/opt/stalwart-v1/bkp-v1.2.1-swap-20261128-221206/`:** the `config.json` and the `x:Role/get` export.
- **Done 2026-11-29 11:37 UTC:** started once with `STALWART_UPDATE_ROLE_PERMISSIONS=true` (User 235 → 255, Admin 641 → 681, checked again on 2026-12-09), which ended the rollback to 1.1.0. On 1.2.4 the same variable would write ids up to 690 and end the rollback to 1.2.1 too; see the v1.2.4 deploy notes. `PRIOR_TAG` below names `v1.2.4-databanx-1` since 2026-12-09.

**Result of the v1.2.1-databanx-2 swap (2026-12-02 01:04:40 UTC).**
- **Build and review:**
  - Tree `0f95c9d88` is `v1.2.1-databanx-1` plus PRs #32 and #33. `git diff v1.2.1-databanx-1 0f95c9d88 -- crates Cargo.toml Cargo.lock resources .cargo` shows only their 16 files.
  - Docker `stalwart-builder-arm64`, 14m39s.
  - Review gate: **approve** (2026-12-02, independent agent).
- **Downtime and boot:** 4.2 s from `stop` to 7 listeners, `NRestarts=0`. The only WARN was the usual `registry.build-warning`; the `store.blob-missing-marker` lines that follow come from indexing legacy blobs.
- **Settings:** `x:Search.defaultLanguage` was already `pt-BR`.
- **Reindex:**
  - Started at 01:05:59 UTC with `x:Task/set` `{"@type":"StoreMaintenance","maintenanceType":"reindexAccounts"}`, one task per account spread over 300 s.
  - The old index stays in place while documents are re-queued, so search keeps working; documents not yet reprocessed just lack the folded terms.
  - Mail that arrives meanwhile goes to the end of its account's queue: the queue key is (index, account, document id, `created_at`), read in ascending order within an account, so in a large account it is searchable only once that account is done.
- **Reindex speed:**
  - With the default `x:Search.maxConcurrentIndexTasks` = 5: about 6 batches of 100 per minute, the time spent waiting on R2 with the CPU idle.
  - Raised to 15 at 10:05 UTC: about 16 batches per minute. **The index queue manager reads this value only at startup** (`spawn_index_queue_manager`), so the change needed a restart (3.1 s).
  - `stalwart_search_index_pending_email` never goes much past 250,000: the scan stops after reading 250,000 queue entries (`MAX_PENDING_SCAN`), and entries are not distinct emails, so a value near 250,000 means the cap was hit. `stalwart_search_index_batch_indexed_total` resets on every restart.
- **Measured in production** (account with ~350k messages, through the webmail):
  - Quoted `"nota fiscal"` went from 13–17 s and 503 to 313–366 ms.
  - With the webmail's "unread first" sort (`hasKeyword $seen` before `receivedAt`) it is still 12.9–15 s and 503, because `Plan::walk_order` only takes an empty sort or `[receivedAt]`. The fix goes in the webmail (no unread-first sort when the search has text).
- **`STALWART_UPDATE_ROLE_PERMISSIONS`:** already ran on 2026-11-29 (see above).

**Result of the v1.2.1-databanx-3 swap (2026-12-03 12:17:55 UTC).**
- **Build and review:** tag `v1.2.1-databanx-3` on tree `b34105b63` (`v1.2.1-databanx-2` plus PR #35, the raw 8-bit header patch). Docker `stalwart-builder-arm64`, 17m09s, sha256 `3d7e7995…`. Review gate: **approve** (2026-12-02, independent agent). The code is identical to the merge on `main` (`6044ca246`), and the binary on `mx1` matched the tag message.
- **Downtime and boot:** 1.1 s between `stop` and `start`, 7 listeners 3 s later, `NRestarts=0`. The only WARN was the usual `registry.build-warning`, with no ERROR and no `auth.error`. Within the first minute the log showed `auth.success`, `message-ingest.ham` and `jmap-append`; the webmail `/up` returned 200.
- **Checked in production without touching mail:** a test message was uploaded to the admin account `d333333` and run through `Email/parse`, which stores no Email. A Latin-1 subject came back as `Solicitação de Cotação`, and display names and the attachment name came out right; a folded Windows-1252 subject came back with curly quotes, dashes and `€`.
- **Backup:** `/opt/stalwart-v1/bin/stalwart.bak-v1.2.1-databanx-2-20261203-121754`. Rolling back to `-databanx-2` is a plain binary swap (same version, no registry change).
- **Not done:** no reindex. Old mail keeps U+FFFD in its envelope, and only subject search would improve with an `AccountMaintenance` `reindex` of the affected accounts.

### Deploy notes for v1.2.1 → v1.2.3 (from the upstream CHANGELOG, read on 2026-12-07)

- **Build:** `-p stalwart` is required (see "Production feature set"). mail-parser moved to 1.0.4, so the fork vendors it again (`vendor: pristine mail-parser 1.0.4 from crates.io`); the build log must show `Compiling mail-parser v1.0.4 (/src/patches/mail-parser)`.
- **Spam filter rules (1.2.2):** after the swap run an `x:Task` `SpamFilterMaintenance` with `maintenanceType: updateRules` (rules 3.0.5+), so the new QR code tags are scored. QR decoding (`rxing`) is new CPU and memory per message with images: watch CPU on `mx1` after the swap.
- **Relay routes (1.2.2):** `authUsername`/`authSecret` are not carried over; credentials go into the new `auth` setting. Check whether any relay route uses them before the swap. A route saved by 1.2.3 writes an empty secret in the old slot, so after re-entering credentials a rollback to 1.2.1 leaves that route without a password.
- **`STALWART_RECOVERY_ADMIN` (1.2.2):** the boot prints a warning when it is set outside recovery mode. The unit's env has it, so the warning is expected, not a regression.
- **OIDC errors (1.2.3, `crates/directory/src/backend/oidc/lookup.rs`):** a UserInfo HTTP 400 is now `AuthEvent::Failed` and counts towards the auto-ban (before it was `AuthEvent::Error`, which did not); provider down, 5xx and 429 become the new `auth.unavailable`, which does not count. Before the swap count `UserInfo returned HTTP 400` in the current log; after it, watch `auth.failed` and `security.authentication-ban`, and check that no alert relies on `auth.error` for "OIDC provider down".
- **Archiving (1.2.3):** `archiveDeletedItemsFor` is renamed `archiveDeletedEmailsFor` and covers email only. Stored values are kept; JSON or scripts using the old name must change.
- **Rollback to v1.2.1-databanx-3:** no new `Permission` (max id 683 on both), registry blocks are length-prefixed, and the new enums (`MtaRelayAuthType`, `DkimRsaKeySize`, `BlobStoreType::Mirrored`, backup tasks, `TlsClient*`) are only written if those features are configured. Do not use the new features during the observation window.

### Deploy notes for v1.2.1 → v1.2.4 (read on 2026-12-08)

v1.2.3-databanx-1 was built and merged but never deployed: v1.2.4 came out the same day and replaced it. Everything in the v1.2.3 notes above still applies, except the relay route item:

- **Relay routes — the reason we skipped 1.2.3:** production sends **all** outbound mail through the relay route `ses` (`x:MtaOutboundStrategy` `route` → `else 'ses'`, ~1,000 deliveries a day), and on 1.2.1 it stores `authUsername`/`authSecret`. 1.2.3 drops those fields when reading the route, so SES would answer 5xx and the queue would **bounce** mail (permanent failure, not a retry). The secret cannot be read back over JMAP (`x:MtaRoute/get` returns a 4-character mask). 1.2.4 adds a one-time configuration migration at startup (`crates/common/src/manager/migrate/v1.rs`, `relay_auth`) that moves a complete legacy username + secret into `auth: Basic`, guarded by a cluster lock and stamped with `CONFIG_VERSION = 1`. After the swap, check `x:MtaRoute/get` shows `auth.@type = Basic` for `ses` and that the log has the `Configuration migrated from version 0 to 1` line and SES deliveries (`email-smtp.sa-east-1`) succeed.
- **The rest of the 1.2.4 migration** moves Enterprise/tenant/domain logos to branding and drops the calendar `emailTemplate`/`template`/`httpRsvpTemplate` overrides. Production has no logos (11 tenants, 20 domains, Enterprise all empty) and the templates are null, so only the `ses` route is rewritten.
- **Permissions:** `Permission` grows from 683 to 690 (branding, messaging gateways). Do **not** set `STALWART_UPDATE_ROLE_PERMISSIONS` unless the branding/alert features are wanted; without it the roles are not touched and a rollback stays clean.
- **WebUI 2.2.0** is only needed for the branding settings; not a deploy blocker.
- **Boot order and failure modes (second review, 2026-12-08):** the migration runs in `crates/common/src/manager/boot.rs` right after `Storage::parse` and before `Core::parse` and the queue, so no delivery happens before the route is rewritten. A migration error (Redis down for the lease, FDB write error) aborts the boot and systemd restarts it in a loop; telemetry is not up yet, so the message (`Configuration migration failed: ...`) is in the **journal**, not in `/opt/stalwart/logs`. Silent path: if the legacy or the migrated route fails 1.2.4 validation the boot continues with `auth: None` and a `registry.build-warning` mentioning "Configuration migration" — include it in the post-boot grep. The lease (`KV_LOCK_CONFIG_MIGRATION`, Redis, 60 s) is only needed on the first boot.
- **Guard for the first boot:** block Stalwart's outbound 587 while the new binary first boots, so a silent `auth: None` defers instead of bouncing (connection refused is a temporary failure): `sudo iptables -I OUTPUT -p tcp --dport 587 -m owner --uid-owner stalwart -j REJECT --reject-with tcp-reset`; remove it (`-D` with the same arguments) once `x:MtaRoute/get` shows `auth.@type = Basic` for `ses`.
- **Rollback to v1.2.1-databanx-3:** after the migration the `ses` route is stored in the new format, so 1.2.1 reads it **without a password** and outbound mail bounces. Keep the SES SMTP secret in a root-only file on `mx1` for the observation window (it cannot be read from the registry).
  - `PauseMtaQueue` does **not** help: the pause is in memory only and 1.2.1 boots with the queue running. Either boot 1.2.1 once with `STALWART_RECOVERY_MODE=true` (no queue; recovery HTTP listener only — set `STALWART_RECOVERY_MODE_PORT` to a port outside Caddy, the default is 8080 on `[::]`), re-enter `authUsername`/`authSecret` with `x:MtaRoute/set`, stop, drop the variable and start normally; or use the iptables guard above around the swap, re-enter the credentials, `ReloadSettings`, then remove the rule.
  - Re-enter the credentials even when 1.2.4 failed to boot: `relay_auth` is the first migration step and the route may already be rewritten without the version stamp.
  - **Going forward again after a rollback does not re-migrate:** `ConfigVersion = 1` stays in FDB and 1.2.1 drops the `auth` slot when it saves the route. Write `auth: Basic` with 1.2.4 before its queue runs (1.2.4 recovery mode, or the iptables guard).
  - Groupware claim keys (folder names, UIDs, DAV resource names) written by 1.2.4 are ignored by 1.2.1, but not released: after going forward again, creating a name deleted or renamed during the 1.2.1 period can fail with "Unique key is held by another document".
  - Do not run `UpdateApps` during the window: WebUI 2.2 against a rolled-back 1.2.1 is untested.

**Result of the v1.2.4-databanx-1 swap (2026-12-09 01:16:00 UTC).**
- **Build and review:** tag `v1.2.4-databanx-1` (PR #38, merge `a94bcd821`; the code on `main` is identical to the tag). Docker `stalwart-builder-arm64`, 15m06s, sha256 `53bd6150a0eafaac88a9cb8319914823588dd44040d6e804acf354e5a4db35bb`, matched on `mx1` before the swap. Review gate: **approve** (2026-12-08, independent agent, with a 1.2.1 → 1.2.4 → 1.2.1 pickle round trip of the `ses` route).
- **SES credential first (2026-12-09 01:12 UTC):** the SES SMTP secret could not be recovered (JMAP masks it; a password found in old notes was refused, `curl` exit 67), so a new access key `AKIAXLXEBWOH6FYASJJC` was created for IAM user `localmail-server-ses-smtp`, the SMTP password derived from it straight into `/root/ses-smtp-secret` (username in `/root/ses-smtp-user`, both 600 root), tested with `curl` (exit 0), written to the `ses` route on 1.2.1 (`x:MtaRoute/set` + `ReloadSettings`) and confirmed with a delivery. The old key `AKIAXLXEBWOHX3R6EWUM` is **Inactive** (not deleted).
- **Swap:** a one-off script on `mx1` (`/tmp/swap-v124.sh`, not kept) that ran the "In-place swap on mx1" block plus the iptables guard from the v1.2.4 deploy notes: pre-checks (sha256, running version, marker, SES secret file), backup, guard on outbound 587 for uid `stalwart`, swap, start, wait for 7 listeners. About 1 s between `stop` and `start`, 7 listeners, `NRestarts=0`. Boot: `server.startup` with `details = "Configuration migrated from version 0 to 1"`, `server.licensing`, `cluster.publisher-start`/`subscriber-start`, `queue.started`, 7 `network.listen-start`, **no WARN or ERROR at all** (the usual DNSSEC `registry.build-warning` did not appear). The journal only has the expected `STALWART_RECOVERY_ADMIN` warning.
- **Relay route:** `x:MtaRoute/get` showed `auth.@type = Basic` with the new username before the iptables rule was removed; a test message to Gmail was delivered through `email-smtp.sa-east-1.amazonaws.com` at 01:18:35 UTC.
- **Spam rules:** `SpamFilterMaintenance` `updateRules` ran (`spam.rules-updated`); the custom `DATABANX_ROTSAT_REPORT` rule and tag (score −10) survived.
- **Not done (observation window):** `UpdateApps`/WebUI 2.2.0, branding and alert features, and `STALWART_UPDATE_ROLE_PERMISSIONS` (only if branding/alerts are wanted; see the v1.2.4 deploy notes). Keep `/root/ses-smtp-secret` and `/opt/stalwart-v1/bin/stalwart.bak-v1.2.1-databanx-3-20261209-011559` until the window closes; delete the inactive IAM key afterwards.

### Deploy notes for v1.2.4 → v1.3.2 (from the upstream CHANGELOG and code, read on 2026-12-28)

v1.4.0 came out the same day and was left for later: it rewrote parts of the search code (7 of our files conflict, the accent patch has to be redone), requires mail-parser 1.1, and moves the event owner in JMAP from `roles` to `isOwner` (`localmail-core` reads and writes `roles`). v1.3.2 took the fork commits with conflicts only in `.github/workflows` and `Cargo.lock`; the fork diff in `crates/` is identical to the one on v1.2.4.

- **Build:** mail-parser moved to 1.0.6 (header memory limits), vendored again. The builder image and the cargo volumes were gone from OrbStack and were recreated on 2026-12-28.
- **Store:** no migration (`DATABASE_SCHEMA_VERSION` 7 and `CONFIG_VERSION` 1 on both). The first boot writes one thing: `insert_public_link_key` (`crates/common/src/manager/defaults.rs`) saves a random `publicLinkKey` in the `x:CalendarScheduling` singleton.
- **Check in the registry before the swap (read only):**
  - `x:MtaStageData` `enableSpamFilter`: 1.3.2 also classifies authenticated sessions when the expression allows it; before, the code always skipped them. The default `is_empty(authenticated_as)` keeps outgoing mail out of the filter; an override such as `true` would start scoring users' own mail.
  - `x:Domain` with `enable: false`: the flag was ignored and now stops mail and sign-in for the domain.
  - `x:Directory` (Zitadel): `trustedProvider` is gone. It only matters for a directory with `memberTenantId`; one without a tenant stays trusted.
  - `x:CalendarScheduling` `httpRsvpUrl`: the setting is gone. RSVP links are now `/rsvp#i=...` (the old `/calendar/rsvp` works until it expires), and `/book`, `/poll`, `/video` and `/rsvp` are reserved paths: check that Caddy on `mx1` forwards them, plus `/ui-<hash>*` and `/api`, which the pages load. **Write down the `httpRsvpUrl` value first:** the first 1.3.2 boot rewrites the singleton without it, for good (see Rollback).
  - User Sieve scripts with `:regex`: look-around, back-references and atomic groups are refused now.
  - `x:OAuthClient`: a dynamically registered client that asks for full access can no longer use the device grant. Confirm no old `localmail-sync` depends on it.
- **Inbound mail:** unauthenticated messages without a `From` header, or without a valid author domain in it, are now rejected, and so are messages that reach mail-parser 1.0.6's header limits. Watch rejections after the swap. `Email.maxHeaderSize` above 1 MiB counts as 1 MiB and logs a `registry.build-warning`.
- **Spam scores:** `RCVD_VIA_SMTP_AUTH` is now set for authenticated hops, which changes some inbound scores; watch the ham/spam split and the `DATABANX_ROTSAT_REPORT` rule.
- **JMAP clients:** `EmailSubmission` `smtpReply` changes from `Code: 250, Enhanced code: 0.0.0, Message: ok` to `250 ok` (built on read, so old submissions change too), and a submission discarded by an MTA hook is reported as accepted.
- **ACME:** if Stalwart issues the 465/993 certificates, new keys are ECDSA P-384 from the next renewal.
- **Permissions:** ids grow from 690 to 731 (booking, polls, video providers). Do **not** set `STALWART_UPDATE_ROLE_PERMISSIONS` during the observation window. `bookingEnable` and `pollEnable` default to true, but publishing needs the new permissions.
- **WebUI 2.3.0** is only needed to manage booking pages, polls and video providers; not a deploy blocker.
- **Spam rules:** the `url-rewriters` list needs a rule set update (`SpamFilterMaintenance` `updateRules`).
- **Rollback to v1.2.4-databanx-1:** registry enums only gained values (`Permission` 691–731, `StorageQuota` 20–21, `TaskType` 20–22, `TenantStorageQuota` 11; nothing moved or removed), so the rollback is a binary swap as long as roles were not updated and no booking page, poll or video provider was created. The review gate ran 1.2.4 → 1.3.2 → 1.2.4 → 1.3.2 in Docker (FDB 7.4.6, relay with `auth: Basic`): mail, events, contacts, tasks and queued messages were read and delivered both ways. What does not survive:
  - `httpRsvpUrl` comes back `null`: set it again on 1.2.4.
  - Invitations sent by 1.3.2 carry `/rsvp#i=...` links, which 1.2.4 does not serve.
  - An `x:CalendarScheduling/set` on 1.2.4 drops `publicLinkKey`; 1.3.2 then generates another one and links signed with the old key stop working.

**Build and review of v1.3.2-databanx-1 (2026-12-28, not deployed).** Docker, cold cache, 20m16s; sha256 `96a63a4ab94f42e33ecbd71fb58ee9ee2f9347fbdb70d6e55a60d0fb68aa26d1`, 97,570,104 bytes. The +8.1 MB over v1.2.4 is upstream's: two copies of AWS-LC (`aws-lc-sys` 0.47 and 0.48), 3 MB more of embedded `resources/` (37 languages, booking and poll pages) and the new `scheduling` crate; the backend `strings` counts did not change. Review gate: **approve** (independent agent). Redis, R2, Zitadel, webhooks and the MTA hook were only compared in code (no change besides license headers in the backends), not exercised.

## Review gate (required before the PR and before production)

Decided 2026-10-15: every bump gets an **independent review agent** — the session that did the bump does not review its own work. Run it twice:

- **Before `gh pr create`** — reviews the branch as built.
- **Before the in-place swap** — confirms the tree being deployed is the reviewed one (re-review whatever changed since: merges from `origin/main`, conflict resolutions, a rebuild).

Launch it with the `Agent` tool (`subagent_type: "pr-review-toolkit:code-reviewer"`, or `general-purpose` if that type is missing) and give it the concrete inputs, not a vague "review the PR":

- **Fork diff vs upstream:** `git diff vX.Y.Z update/vX.Y.Z -- crates Cargo.toml Cargo.lock resources .cargo patches` — every hunk must belong to a known fork patch (list in step 3) or to a commit made in this bump; anything else is a mistake from a cherry-pick or conflict resolution.
- **Commits made in this bump** (discriminant moves, conflict resolutions, retired patches), with the reason for each.
- **SearchSnippet patch (1.x):** the constants (`SNIPPET_BLOB_CONCURRENCY`, `SNIPPET_PARALLEL_MAX_BYTES`, `SNIPPET_MAX_MESSAGE_BYTES`) and `admits()` are intact, and upstream did not change the per-download memory reservation in the same code path. (0.16 only: the `Property` enum check from step 4.)
- **Conflict resolutions:** for every file resolved with `--ours`/`--theirs`, confirm nothing upstream wanted was dropped (e.g. new upstream `[patch.crates-io]` entries, new dependencies in `Cargo.lock`).
- **Retired / kept patches:** evidence that a retired patch is really covered upstream (released crate version, test or changelog entry), and that kept patches still apply to the code they patch (e.g. upstream changed the same function).
- **Build provenance:** `git diff <tag> HEAD -- crates Cargo.toml Cargo.lock resources .cargo patches ':!patches/README.md'` must be empty (otherwise the binary is not the tagged tree; it embeds `resources/` through `include_bytes!`; `patches/README.md` is documentation outside both crates and is never compiled), binary sha256 = tag message = what was copied to the host, backend `strings` check results.
- **Changelog risk for our setup:** upstream changes that touch FoundationDB, Redis, S3/R2, the search store (FDB since 1.0), OIDC, the registry schema or the pickle format, and whether any need config or migration on deploy.

The agent returns a verdict (**approve** / **changes needed**) with findings. Act on every blocking finding, rerun the gate if code changed, and record the verdict (date, what was reviewed, sha256 reviewed) in the PR body or a PR comment. A pending or failed review blocks both the PR and the deploy — "the diff is small" is not an exemption.

## Tag and release convention

After a successful build that you intend to deploy, tag it on the **fork repo** (`Databanx/stalwart`) so we can map a binary to a specific source tree.

Format: `vX.Y.Z-databanx-N` — annotated tag on top of the upstream `vX.Y.Z` base, where `N` increments for each fork-specific build.

- Examples: `v0.16.5-databanx-1`, `v0.16.8-databanx-1`.
- Do **not** bump version strings in `Cargo.toml`. Crates stay pinned to the upstream version they branched from.
- The tag points at the commit whose tree produced the deployed binary. Docs-only commits after the tag (skill updates, a merge of `origin/main` resolved in favour of the branch) are fine as long as `git diff <tag> HEAD -- crates Cargo.toml Cargo.lock resources .cargo patches ':!patches/README.md'` stays empty; any code change after the tag needs a rebuild and a new `-databanx-N` tag.
- The annotated tag message should list the fork-specific commits (short hash + subject) and the binary sha256, so provenance is obvious from `git show <tag>` alone.
- Do not push `update/<version>` directly to `main` — open a PR for review.

## Distributing the binary to mx1

mx1 gets the binary from the workstation (it builds nothing):

```
scp -o IdentityAgent=none /tmp/stalwart-out/stalwart mx1:/tmp/stalwart.new
ssh -o IdentityAgent=none mx1 'sha256sum /tmp/stalwart.new'
sha256sum /tmp/stalwart-out/stalwart   # both sums must match (and the tag message)
```

## In-place swap on mx1 (1.0 unit)

With a single host, the swap takes e-mail down (SMTP/IMAP/JMAP) for the seconds between `stop` and the listeners coming back. Warn before doing it in business hours. Keep `/etc/stalwart-v1/VIRADA-AUTORIZADA` in place: without it `stalwart-v1` won't start (`ConditionPathExists`) and the 0.16 drop-in stops blocking `stalwart`.

```
# Run on mx1.
TS=$(date +%Y%m%d-%H%M%S)
PRIOR_TAG=v1.2.4-databanx-1   # whatever version you're replacing (the one in production)
BIN=/opt/stalwart-v1/bin/stalwart

sudo cp -p $BIN $BIN.bak-${PRIOR_TAG}-${TS}

sudo systemctl stop stalwart-v1
sudo mv /tmp/stalwart.new $BIN
sudo chown stalwart:stalwart $BIN
sudo chmod 755 $BIN
sudo systemctl start stalwart-v1

sleep 4
sudo systemctl is-active stalwart-v1         # expect: active
sudo ss -tlnp | grep -c '"stalwart"'          # 7 listeners (match by process name, not port pattern)
$BIN --version
timeout 5 bash -c 'exec 3<>/dev/tcp/127.0.0.1/25; head -1 <&3'      # 220 ... Stalwart ESMTP
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/healthz/live   # 200
curl -s -o /dev/null -w '%{http_code}\n' https://server.localmail.com.br/jmap/session   # 200 = Caddy and Stalwart up
```

If `start` does nothing, check `systemctl status stalwart-v1`: a failed `ExecStartPre` guard means the 0.16 unit is active; an unmet condition means the marker is missing.

**Server logs are NOT in the journal.** Stalwart (1.0 too) writes its own log to `/opt/stalwart/logs/stalwart.log.YYYY-MM-DD` (UTC, rotated daily); the journal (`journalctl -u stalwart-v1`) only has systemd's start/stop lines. A `journalctl | grep -E 'ERROR|WARN'` returning nothing proves nothing (this gave a false "clean boot" on the v0.16.23 rollout). Check the file:

```
F=/opt/stalwart/logs/stalwart.log.$(date -u +%F)
B=$(grep -n 'server.startup' $F | tail -1 | cut -d: -f1)       # line of the new boot
sed -n "${B},\$p" $F | grep -E ' (WARN|ERROR) ' | grep -oE '\([a-z0-9-]+\.[a-z0-9.-]+\)' | sort | uniq -c
```

Expected on the 1.0 boot (v1.0.0-databanx-1, 2026-10-27): `server.startup` with the new version, `server.licensing`, `cluster.startup` + `cluster.publisher-start` + `cluster.subscriber-start`, `queue.started`, 7 `network.listen-start`, and a single `registry.build-warning` (DnsResolver cannot validate DNSSEC, DANE disabled — pre-existing, not a regression). A burst of `store.blob-missing-marker` WARNs is pre-0.16 legacy blobs, not a regression (Databanx/stalwart#18). Steady-state noise that is not a regression: `smtp.invalid-ehlo` bursts from scanners and `security.ip-blocked`. `auth.failed` is Debug-level upstream, and production raises it to **Info** with an `x:EventTracingLevel` override (since the 2026-10-27 cutover), so failed logins show up in the log (~15/h of scanner brute force on 2026-10-27). `auth.error` is already Error-level upstream (`crates/trc/src/event/enums_impl.rs`) and runs at its default; after a swap, look for `(auth.error)` together with the WARN/ERROR grep. Compare the WARN/ERROR event counts against the same window before the swap rather than expecting zero.

A `resource.error` for the web UI on boot means the `x:Application` `resourceUrl` is wrong: the 05:57 cutover boot logged it because `releases/latest` of `stalwartlabs/webui` had no 1.0 manifest. Production points it at `https://github.com/stalwartlabs/webui/releases/download/v2/webui.zip` (then the `UpdateApps` action); if the error comes back, check that URL first.

The freshly scp'd binary in `/tmp/stalwart.new` arrives owned by `ubuntu:ubuntu`. The `chown` keeps the binary's owner consistent with the current install (`stalwart:stalwart`); it does not affect what the process can read or write, since the unit runs it as `User=stalwart` whoever owns the file. For future installs, `root:root 755` is the hardening recommendation (the service user then cannot overwrite its own binary); production has not been changed to it.

**Port bind can lag the `active` state by a few seconds** (observed on mx1 with 0.16: `active` with 0 listeners at +4 s, all listening at ~+15 s). If the listener count is 0 right after start, re-check before assuming failure — a real crash shows in the journal as a failed/restarting unit (`journalctl -u stalwart-v1 -n 20`, `systemctl show stalwart-v1 -p NRestarts`) and its cause in the log file above.

### Rollback

```
BIN=/opt/stalwart-v1/bin/stalwart
sudo systemctl stop stalwart-v1
sudo cp -p $BIN.bak-<prior-tag>-<ts> $BIN
sudo chown stalwart:stalwart $BIN
sudo systemctl start stalwart-v1
```

**A binary rollback is only safe while the newer version has not written registry values the older one cannot read.** Registry enums are pickled as a `u16` id and an unknown id fails the whole object (`crates/registry/src/pickle.rs`, `Self::from_id`), so the older binary cannot load an object that carries a variant added later. From 1.1.0 back to 1.0.1, clean up **while still on 1.1.0**, before swapping the binary back (the second review gate of the v1.1.0 bump traced each one in the code; none was exercised at runtime):

- **OAuth grants written by a WebUI login — this one needs no admin action.** On 1.1.0 every sign-in to `/admin` or `/account` stores an `x:OAuthGrant` with the `Full` scope (`OAuthScope` id 4; 1.0.1 knows 0–3), because `granted_scopes()` adds it for Application clients. On 1.0.1 that grant cannot be read, `prune_oauth_grants` fails on it and the account cannot complete any OAuth sign-in while the grant exists; 1.0.1 cannot destroy it either (the destroy reads it first). Before the rollback: `x:OAuthGrant/query` + `x:OAuthGrant/set` destroy of every grant created since the swap. If the binary is already back on 1.0.1, the way out is 1.1.0 again, clean up, roll back again. Mail flow is not affected: SMTP/IMAP and tokens from the external OIDC provider do not write grants.
- **Default roles updated with `STALWART_UPDATE_ROLE_PERMISSIONS`.** The User role gets ids 662–666 and the System Administrator role 643–666 (except 659), so users and admins both lose login on 1.0.1. Remove the new permissions with `x:Role/set`, or restore the exported roles.
- **OAuth clients with the `urn:stalwart:oauth:scope:*` scopes, and passkeys.** Remove them.
- **`zstd` blob compression or blob encryption keys.** Changing the setting back is not enough: 1.0.1 returns the raw bytes of such a blob without an error (corrupted mail). Run `BlobRecode` back to lz4 / unencrypted first.
- **Encryption at rest enabled by a user on 1.1.0** (`EncryptionAtRest::Enabled`) makes that Account unreadable on 1.0.1; in general, any object saved with an enum value added after 1.0.1.

**From 1.2.1 back to 1.1.0** (enums compared by the v1.2.1 review gate: only additions, schema version still 7, the 1.2.1 boot writes nothing new). Before swapping back, while still on 1.2.1:

- Remove `Permission` ids 667–683 (643–683 if `STALWART_UPDATE_ROLE_PERMISSIONS` ran on 1.2.1) from the roles, or restore the exported roles.
- Destroy any object of the new types: `x:MailRule`, `x:BlockedSender`, `x:SafeSender`, `x:CalendarSettings`, `x:Exchange` (`ObjectType` 125–129), accounts of type `Resource` (`AccountType` 2), and `DnsRecordType::Dkim2Policy` (12) in `publishRecords`.
- Restore the backed-up `/etc/stalwart-v1/config.json` if it changed: any `x:DataStore/set` (WebUI Data store page) rewrites it in the new format without `clusterFile`, and 1.1.0 would then open the default `/etc/foundationdb/fdb.cluster`, the stopped 0.16 cluster. Do not edit the DataStore while a rollback is still possible.

The 1.1.0 boot itself writes nothing 1.0.1 cannot read (no migration, no new singleton; roles are only touched with the variable set). At every bump, compare the enums in `crates/registry/src/schema/enums.rs` between the two tags before promising a rollback.

This rolls back a 1.x binary only. Going back to 0.16 is a data migration (`stalwart-migrate rollback`), not a binary swap — see `localmail-server/docs/stalwart-v1/`.

Backups accumulate — periodically prune old ones (`ls /opt/stalwart-v1/bin/stalwart.bak-*`) once you're confident in a release.

## Local validation on the workstation (not a release path)

For fast iteration on a patch before pushing:

```
cargo check -p jmap          # or whichever single crate the patch touches
cargo test -p <crate>        # unit tests live in the crates; 1.0 has no tests/ workspace crate
```

With the production feature set (no `rocks`), workspace checks avoid `librocksdb-sys` entirely. Per-crate `cargo check -p common` may surface unrelated `mail_auth::dkim::generate` import errors due to feature flags — these go away with the production feature set and are not regressions.

## Reporting fork fixes upstream

Upstream (`stalwartlabs/stalwart`) does not take issues or PRs from us directly:

- GitHub issues are **auto-closed** (`blank_issues_enabled: false`; the only template is "auto-closed"). Bugs go to **support.stalw.art** (GitHub login); a maintainer converts confirmed ones into issues.
- PRs are limited to **vouched contributors** (ask at support.stalw.art first), need the Fiduciary Contributor License Agreement, and the `CONTRIBUTING.md` bans AI-generated code.

So for a fork fix: write the bug report (symptom, cause with file paths, suggested fix in prose) and have the user post it on support.stalw.art under their own account — never post on their behalf. Keep the patch in the fork until an upstream release carries an equivalent fix, and re-check at every bump.

## What NOT to do

- Do not build on mx1 — no toolchain (it lost its build env in the 2026-06 downsize and is the only production host).
- Do not produce a release binary natively on macOS — it must be a Linux aarch64 ELF linked against the FDB client.
- Do not run `cargo build` without `--no-default-features` + the production feature list. The upstream default set (`rocks`, `enterprise`) boots and dies because the data store backend is wrong.
- Do not pad the feature list with backends prod doesn't use ("just in case").
- Do not `docker volume rm stalwart-target` / `stalwart-cargo-registry` casually — you'll pay the cold-build tax.
- Do not push `update/<version>` directly to `main`. Use a PR.
- Do not bump `version` fields in `Cargo.toml`. Use the `vX.Y.Z-databanx-N` git tag instead.
- Do not leave the new binary in `/opt/stalwart-v1/bin/` owned by `ubuntu`: `chown` it to match the install (`stalwart:stalwart` today; `root:root` is the hardening target for future installs).
- Do not swap the binary of the stopped 0.16 unit (`/opt/stalwart/bin/stalwart`) thinking it is production — production is `stalwart-v1`.
- Do not remove `/etc/stalwart-v1/VIRADA-AUTORIZADA` or the `no-v1.conf` drop-in: they keep 0.16 and 1.0 from running at the same time.
- Do not open the PR or swap the production binary without an approved review from an independent review agent (see "Review gate").
- Do not trust `journalctl` for server errors — Stalwart logs to `/opt/stalwart/logs/stalwart.log.YYYY-MM-DD`.
- Do not open issues or PRs on `stalwartlabs/stalwart` from the harness — see "Reporting fork fixes upstream".
