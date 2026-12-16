# AGENTS.md

- Branch from master, squash merge, validate through CI (ci-ok).
- UI design changes and X.Y.Z release tags require user approval first.
- Never weaken security invariants (SSRF/safehttp, HTML sanitization, secret redaction) without updating docs/design.md.
- Stored HTML always keeps image `referrerpolicy="no-referrer"`; the `referrer_whitelist` setting only rewrites rendered output to `origin` (docs/design.md §5.5).
- Code/comments/commits in English; docs/design.md in Chinese; README and CHANGELOG.md bilingual.
