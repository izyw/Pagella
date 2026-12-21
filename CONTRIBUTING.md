# Contributing to Pagella

Thank you for your interest in Pagella! Bug reports, themes, plugins, documentation and translations are all welcome. (Issue and PR discussions can be in English or 简体中文.)

## Ways to contribute

- **Bug reports** — open an issue with the output of `pagella --version`, your environment (OS, Docker or bare metal, browser), reproduction steps, and any relevant log lines (redact secrets, tokens, passwords and user data).
- **Feature ideas** — open an issue and describe the use case before writing large patches.
- **Themes & plugins** — built-in themes live in `themes/`, sample plugins in `examples/`. See `docs/theme-dev.md` and `docs/plugin-dev.md` (Chinese). A standalone theme only needs a `theme.toml` and the 11 required templates — `parent` is optional; `examples/theme-mini/` is the smallest complete example.
- **Docs & translations** — the documentation is Simplified Chinese today; an English README exists (`README.en.md`) and further English docs/translations are very welcome.

## Ground rules

- Be respectful and constructive.
- **Do not open a public issue or PR for a security vulnerability** — follow `SECURITY.md` instead.
- Never paste credentials, private keys, cookies, database dumps or real user data into issues, PRs or screenshots.

## Development setup

You need a stable Rust toolchain and a Linux environment for the shell scripts (the e2e script and installers target Linux; macOS works for development, Windows for `cargo build` only).

```bash
cargo build --release --bin pagella        # binary at target/release/pagella
cargo test --workspace                     # unit tests
cargo clippy --workspace --all-targets -- -D warnings
bash scripts/e2e.sh                        # end-to-end smoke test (real process + curl); needs the release binary
```

CI (`.github/workflows/ci.yml`) runs the same commands on every push and pull request, so make sure they pass locally before opening a PR. `scripts/e2e.sh --docker` and `--oneclick` additionally exercise the Docker image and the one-command installers and are optional locally.

Release builds are cross-compiled for `x86_64-unknown-linux-gnu`; see `scripts/release.sh` (version bump, CHANGELOG check, cross build, packaging, release notes, optional Docker image / GitHub release). For a fully automated release run `bash scripts/release.sh <version> --ci`: it bumps/commits/tags and pushes `main` + the tag, then GitHub Actions `release.yml` runs tests, builds and packs, publishes the GitHub Release and pushes container images (GHCR `ghcr.io/izyw/pagella`, plus Docker Hub when the `DOCKERHUB_USERNAME` / `DOCKERHUB_TOKEN` secrets are configured).

## Code style

- The tree predates a `rustfmt` config, so `cargo fmt --check` is **not** enforced — match the surrounding style and keep diffs focused.
- Comments and doc strings in existing files are written in Chinese; keep that convention in files you touch.
- Prefer the existing modules and helper functions over new dependencies. The dependency list is kept deliberately small.
- Behaviour changes (routes, permissions, settings semantics, API shapes, CSP headers, cache policy) need tests: a unit test next to the code, or assertions in `scripts/e2e.sh`.
- Do not commit build artifacts (`target/`, `dist/`), local databases, `.env` files or credentials.

## Pull requests

1. One topic per PR; keep unrelated refactors out.
2. Describe **what**, **why**, and **how you tested** it (commands run, manual steps).
3. Update the documentation when you change behaviour or configuration: `CHANGELOG.md` (add an entry under the upcoming version or "Unreleased"), `docs/theme-dev.md` / `docs/plugin-dev.md` / `docs/api-dev.md`, and `UPGRADE.md` when upgrading requires an action.
4. Make sure `cargo test --workspace`, clippy and `bash scripts/e2e.sh` pass.
5. Commit messages are free-form; prefixes such as `feat:`, `fix:`, `docs:` are a useful convention but not enforced.

## Themes and plugins

If you are contributing a new built-in theme or plugin, follow the structure of the existing ones, run `pagella theme check <slug>` / the plugin smoke tests, and make sure no external network requests are introduced into themes (fonts, analytics, CDNs) — the bundled themes work fully offline.

## License

By contributing, you agree that your contributions are licensed under the GNU General Public License v3.0 (GPL-3.0-only), the license of this project.
