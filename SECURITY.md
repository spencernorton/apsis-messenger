# Security policy

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub:
**[Report a vulnerability](https://github.com/spencernorton/apsis-messenger/security/advisories/new)**.
Do not open a public issue, and do not include real credentials, Telegram API hashes,
session databases, phone numbers, proxy secrets, or personal paths in the report — a
description and a minimal reproduction are enough.

There is no e-mail address for security reports; the advisory form is the
only channel, and it is the one that is monitored. You will get an
acknowledgement within a week. Fixes ship as a tagged release; the advisory
is published once the release is out, and credits you unless you ask
otherwise.

## Supported versions

Only the latest tagged release is supported. Apsis Messenger has no LTS line.

## Scope

In scope: this repository's code and the artefacts it ships.
Out of scope: Telegram's own servers and TDLib upstream protocol issues,
third-party services Apsis Messenger connects to, and deployments the
maintainer does not operate.

## What Apsis Messenger does with credentials and data

Understanding the trust model helps you judge what is and is not a finding:

- **Personal Telegram API credentials** live on this machine only in
  `~/.config/apsis-messenger/api.env` (mode `0600`) and are never uploaded
  anywhere. Environment variables `TG_API_ID` and `TG_API_HASH` are stripped
  at startup so child processes (browsers, ffmpeg, WebKit, ssh) never inherit them.
- **Direct Telegram connectivity** — all chat traffic goes directly to
  Telegram's servers (or through a proxy, bridge, or Tor route you explicitly
  configure). No NorviTech server sits in the middle, and no telemetry is sent anywhere.
- **App passcode lock is a local UI shield**, not full-disk encryption: anyone
  with access to your Linux user account can read TDLib's local database under
  `~/.local/share/apsis-messenger/`. The passcode is a screen lock only: its
  salted PBKDF2-HMAC-SHA256 record (600 000 rounds for new passcodes, the round
  count is stored with the hash so older 100 000-round records still verify) is
  kept in the user-writable GSettings store, so a process running as you can
  replace or remove it. Protect the host with disk encryption and screen lock.
- **Local state** lives under `~/.local/share/apsis-messenger/` (TDLib databases,
  Tor data, `0600` call recordings) and `~/.config/apsis-messenger/` (`0600`
  `api.env`, bridge configs, snippets, custom GIF repos).
