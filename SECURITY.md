# Security Policy

## Supported Versions

Security fixes are applied to `main` and shipped in the latest release.

| Version | Supported |
| --- | --- |
| Latest release / `main` | Yes |
| Older releases | No |

## Reporting a Vulnerability

**Do not report security vulnerabilities through public GitHub issues.**

Use [GitHub Private Vulnerability Reporting](https://github.com/marcinmatyjasek/quickmote/security/advisories/new) to submit a confidential report. Include:

- A clear description of the issue and its impact.
- Affected platform(s) and Quickmote version or commit SHA.
- Reproduction steps or a minimal proof of concept.

Please redact private Tailscale IP addresses, `*.ts.net` hostnames, device IDs, pairing codes or links, and local home paths when they are not required to reproduce the issue.

## Security Model and Scope

Quickmote is designed for peer-to-peer remote desktop sessions over Tailscale:

- **Transport and identity:** Sessions use QUIC with mutual TLS (mTLS) and pinned peer certificates. There is no central relay account service or telemetry.
- **Pairing:** Pairing codes are single-use, expire after five minutes, are invalidated when a new code is generated, and require explicit host approval before becoming active.
- **Access control:** Hosts control incoming access, per-device permissions, and device revocation. Viewers support portable mode so guest sessions do not persist client credentials to disk.

### In Scope

- Bypassing pairing, host approval, mTLS verification, or per-device permission checks.
- Unauthorized remote code execution, input injection, or privilege escalation.
- Exposure of private keys, pairing secrets, or clipboard/screen data to untrusted peers.
- Memory safety bugs or remotely triggerable crashes from unauthenticated or untrusted peers.

### Out of Scope

- Attacks that require already holding an active, host-approved pairing code or an already-trusted client certificate with full control permissions.
- Physical access to an unlocked host or compromise of the user's Tailscale account or OS user session.
