# Security policy

## Supported versions

| Version | Supported |
| --- | --- |
| 0.1.x | yes |

## Reporting a vulnerability

Do not open a public issue for a security problem. Open a private security
advisory on GitHub:

<https://github.com/Matheotaku4/epicdl-quarked/security/advisories/new>

Include the affected version, a short description, reproduction steps and the
impact. Do not include Epic tokens, session files or save data. You will get an
answer as soon as possible; a fix is prepared privately and released with a
security note.

## Sensitive data

`epicdl` stores an Epic OAuth session in `~/.config/epicdl/session.json`
(mode `0600`) and short-lived ownership token files in the cache directory. It
never stores an Epic password. A leaked session file allows account access until
the refresh token is revoked from Epic's account page; run
`epicdl auth logout` and revoke the active session on Epic's website.

The `launch --json` output contains a short-lived exchange code. Do not paste it
into issues, logs or screenshots.
