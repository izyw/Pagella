# Pagella

[简体中文](README.md) | English

[![CI](https://github.com/izyw/Pagella/actions/workflows/ci.yml/badge.svg)](https://github.com/izyw/Pagella/actions/workflows/ci.yml)

Pagella is a self-hosted, single-binary blogging engine written in Rust: one process serves the public site, the built-in admin panel and the JSON API, with SQLite (FTS5) as the only datastore. Pages are rendered on the server — there is no frontend build step and the bundled themes make zero external requests.

## Features

- **Writing**: Markdown, drafts, scheduled publishing, private posts, pinned posts, custom fields per post, revisions (up to 50 per post, restorable to any revision), site-wide or per-post custom permalinks.
- **Search & feeds**: full-text search backed by SQLite FTS5 with trigram tokenization (works well for Chinese), RSS / Atom feeds, sitemap with `lastmod`.
- **Comments**: threaded replies with moderation, honeypot + timestamp checks, optional arithmetic challenge.
- **Media**: upload pipeline with five thumbnail sizes, libwebp encoding, signed on-demand derivative URLs, four selectable compression modes (original / lossless / lossy Q90 / lossy Q80, with compression ratio and visual-quality notes shown in the admin settings), responsive `srcset` for in-article images, and `pagella derived gc` to clean unreferenced cached derivatives; GIF and SVG are stored as-is, and SVG gets no derivatives.
- **Accounts & security**: four roles (admin / editor / author / guest), TOTP two-factor (inline QR code on the setup page), WebAuthn security keys and passkeys, CSRF protection, CSP with per-response nonces, HSTS and other hardening headers.
- **API & import**: application tokens for the JSON API (see `docs/api-dev.md`); one-shot import from WordPress WXR, Typecho `.dat` and Markdown; link checker (`pagella check-links`).
- **Themes**: MiniJinja templates in a sandbox (whitelisted data functions only). Two built-in themes ship together — 「纸墨」 (`default`, single-column editorial look) and **Paper 2** (two-column, prefetch + PJAX client-side navigation, automatic generated covers for posts without one, responsive `srcset` cover sizing, sticky sidebar). Theme API 1 supports settings (incl. draggable ordered lists), child themes (`parent = "…"` with asset and settings inheritance), i18n files, shortcodes, render hooks and a `pagella theme new` scaffold. Write a standalone theme from scratch or extend a built-in one — `parent` is optional.
- **Plugins**: four built-in plugins; third-party plugins can be written in any language (run as external processes) or with the native plugin SDK.
- **Deployment**: one-command installers for Docker (app + Nginx + Brotli + HTTP/3 in one image, `izyw/pagella`) and bare-metal Linux (Nginx + systemd + Let's Encrypt + daily backups), plus a prebuilt Linux x86_64 static binary in every GitHub Release.

## Quick start

Docker (Linux, recommended):

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/docker/get.sh | sudo bash
```

Bare-metal Linux (Nginx + systemd, no Docker):

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/native/get-native.sh | sudo bash
```

Both installers are interactive: they ask for the domain, certificate e-mail, site name, admin credentials and timezone, then issue a Let's Encrypt certificate, enable HTTPS and schedule daily database backups. Run them again at any time to upgrade in place.

Manual installation, configuration reference and upgrade notes are in the Chinese documentation: [README.md](README.md) · [UPGRADE.md](UPGRADE.md).

## Documentation

The documentation is currently written in Simplified Chinese (English translations are very welcome — see [CONTRIBUTING.md](CONTRIBUTING.md)):

| Document | Contents |
| --- | --- |
| [README.md](README.md) | Overview, installation, configuration, CLI, backup & upgrade |
| [docs/theme-dev.md](docs/theme-dev.md) | Theme authoring & porting from WordPress / Typecho |
| [docs/plugin-dev.md](docs/plugin-dev.md) | Plugin authoring (process plugins, callbacks, native SDK) |
| [docs/api-dev.md](docs/api-dev.md) | JSON API guide |
| [UPGRADE.md](UPGRADE.md) | Version-to-version upgrade notes |
| [CHANGELOG.md](CHANGELOG.md) | Release history (Chinese) |

## Build & test

The workspace has seven crates: `core`, `render`, `theme`, `plugin`, `plugin-sdk`, `web`, `cli`. From the repository root:

```bash
cargo build --release --bin pagella   # binary at target/release/pagella
cargo test --workspace                # unit tests
cargo clippy --workspace --all-targets -- -D warnings
bash scripts/e2e.sh                   # end-to-end smoke test (real process + curl)
```

`cargo build --release --bin pagella` on a non-x86_64 host only builds a native binary for local testing and e2e; release artifacts are cross-compiled for `x86_64-unknown-linux-gnu` (see `scripts/release.sh`).

## Contributing

Issues and pull requests are welcome — bug reports, themes, plugins and documentation (including English translations) all help. Please read [CONTRIBUTING.md](CONTRIBUTING.md) first. For security reports, see [SECURITY.md](SECURITY.md).

## License

Copyright (c) 2026 Zime. Licensed under the GNU General Public License v3.0 (GPL-3.0-only) — see [LICENSE](LICENSE). Third-party components and their licenses are listed at the end of [README.md](README.md) and in `Cargo.lock`.
