# Working in this repo

This repository is public. Anything committed here, including tests, comments, commit messages and PR descriptions, can be read by anyone.

- Use made-up example data: `example.com` hosts, IPs from the documentation ranges (`192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`) or private ranges, and invented barn, project and user names.
- Never use real server addresses, hostnames, machine names, project or client names, or people's names, even in test fixtures.
- Describe changes in neutral terms in commits and PRs. Explain what changed and why in the code, not where or for whom it was found.
- Tests that pin a value derived from a name (colours, session-name hashes, HMACs) need the pinned value updated when the example name changes.
