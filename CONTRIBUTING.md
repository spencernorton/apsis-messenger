# Contributing to Apsis Messenger

Thanks for your interest. Apsis Messenger is a small project with one maintainer, so
the process is deliberately light — but a few things are fixed.

## How changes land

Development happens in this repository. Pull requests target `main`; once
CI passes, an accepted pull request is squash-merged, so it lands as one
commit credited to you. A release is a `vX.Y.Z` tag on `main`: the Release
workflow builds the package and publishes it with the tagged source, and
[CHANGELOG.md](CHANGELOG.md) says what changed.

- Keep a pull request to one change, and rebase it onto `main` only.

## Before you start

- **Bugs** — open a [bug report](https://github.com/spencernorton/apsis-messenger/issues/new/choose).
  A report with reproduction steps, `apsis-messenger --doctor` output (scrubbed),
  and versions is usually fixed faster than a pull request that arrives without one.
- **Features** — open a feature request first. Apsis Messenger has strong opinions
  about native GTK4/Libadwaita ergonomics, zero telemetry, direct-to-Telegram
  networking, and zero bundled API keys (see the README); an idea that cuts
  across them needs a conversation before code.
- **Security** — never in a public issue. Use
  [private vulnerability reporting](https://github.com/spencernorton/apsis-messenger/security/advisories/new);
  see [SECURITY.md](SECURITY.md).

## Working on the code

```bash
scripts/build-native.sh --apt
cargo test
meson test -C build validate-desktop validate-gschema
```

- Pure logic modules (proxy parsing, formatting, link previews, migration, API credential validation) must remain unit-testable with `cargo test` without requiring a display server.
- Keep a change to one concern. A pull request that fixes a bug and
  reformats a file is two pull requests.
- Tests: a bug fix carries a regression test; a feature carries the smallest
  test that fails without it.
- Commits carry a `Signed-off-by:` line (`git commit -s`, the Developer
  Certificate of Origin). There is no CLA.
- No secrets, Telegram API keys, hostnames, personal data, or screenshots of a
  real desktop in the diff — the privacy gate rejects them and the pull request
  will be sent back.

## Out of scope

So nobody wastes an evening on it, Apsis Messenger will not accept:

- Telemetry, analytics, crash-upload endpoints, or third-party relay servers of any kind
- Bundled shared Telegram API keys or credentials inside the repository or release builds
- Sponsored-message ad injection or monetisation clutter

## Pull request checklist

The template asks for what changed, why, and how it was tested, plus a
confirmation that the diff carries no secrets, machine names, or personal
paths. Fill it in — it is what the reviewer reads first.

## Licence

By contributing you agree that your contribution is licensed under the
[GPL-3.0-or-later](COPYING) licence that covers the project.
