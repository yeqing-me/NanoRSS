# Security policy

## Supported versions

| Version | Supported |
|---|---|
| Latest `vX.Y.Z` release and `edge` | Yes |
| Older releases | No; upgrade first |

## Reporting a vulnerability

Please report privately through GitHub:
**Security → Report a vulnerability** on <https://github.com/DejavuMoe/NanoRSS/security/advisories/new>.
Do not open a public issue or pull request for a suspected vulnerability.

Include the version (`nanorss --version` or Settings → System), how to reproduce, and the impact you expect. You can
expect an acknowledgement within a week. Fixes are released as a patch version, with credit in the changelog unless
you prefer otherwise.

## Scope

In scope: the `nanorss` binary and container image, including proxy bypass, HTML sanitising, authentication,
CSRF, session handling, secret storage and the public page.

Out of scope: findings that need a compromised host or an administrator account, denial of service by the
authenticated owner, and issues in a reverse proxy or `warpsocks` you run in front of or beside NanoRSS.

The design and its security rules are in [`docs/design.md`](docs/design.md) (§5.4 outbound HTTP, §8 authentication and secrets, §14 security baseline).
