# Security Policy

## Supported versions

Security fixes are provided for the latest published release line (currently **0.9.x**). Older releases are not maintained — please upgrade before reporting.

## Reporting a vulnerability

**Please do not open public GitHub issues, pull requests or discussions for security problems.**

Use GitHub's private vulnerability reporting instead:

1. Go to the repository's **Security** tab → **Report a vulnerability** (direct link: <https://github.com/izyw/Pagella/security/advisories/new>).
2. Describe the issue with enough detail to reproduce it.

If private reporting is unavailable to you, contact the maintainer privately through their GitHub profile (<https://github.com/izyw>) and ask for a secure channel before sending details.

### What to include

- Affected version (`pagella --version`) and deployment type (Docker image or bare metal).
- The component involved (server, renderer, theme sandbox, plugin host, admin panel, JSON API, installer…).
- Reproduction steps or a proof of concept; expected vs. actual impact.
- Optional: suggested fix or patch.

Please do not include real credentials, tokens, private keys or personal data from third-party sites in the report.

## What to expect

Reports are reviewed on a best-effort basis (this is a volunteer-maintained project); you should usually get an acknowledgement within a few days. If the issue is confirmed, a fix is prepared and released together with a GitHub security advisory, and reporters are credited unless they prefer otherwise. Please allow a reasonable window for a fix before any public disclosure.

## Scope

**In scope** — code in this repository: the HTTP server and routing, Markdown rendering and HTML sanitisation, the MiniJinja theme sandbox and whitelisted data functions, the plugin host and plugin SDK, authentication (password hashing, sessions, TOTP, WebAuthn), CSRF/CSP/hardening headers, the admin panel and JSON API, file uploads/media handling, backup/restore and the installers in `deploy/`.

**Out of scope** — vulnerabilities in third-party themes or plugins not maintained in this repository; issues that require an already-compromised administrator account or direct filesystem/database access; missing features that are documented limitations (e.g. no sandbox for process plugins); report-only findings about missing DNS/registrar/Cloudflare configuration on your own deployment; self-inflicted denial of service (for example, flooding your own instance).

## Hardening tips for operators

- Keep Pagella up to date, and subscribe to this repository's security advisories.
- Always serve the site over HTTPS (both official installers configure Let's Encrypt and redirect HTTP → HTTPS).
- Use a long, unique administrator password and enable TOTP or a WebAuthn security key in the admin panel.
- Keep backups of `blog.db` off the server (the installers schedule a daily `pagella backup`; prune old copies).
- Never expose the SQLite database file, the data directory or the admin port directly to the public internet.
- Review plugins and themes before enabling them: process plugins run with the privileges of the Pagella service user and have no sandbox.
