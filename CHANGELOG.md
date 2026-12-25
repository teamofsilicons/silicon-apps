# Changelog

## CLI and client 0.4.1, package library 0.2.3

- Clears RUSTSEC-2026-0620 (`curve25519-dalek`) and RUSTSEC-2026-0387 (`crypto-bigint`): `silicon-accounts-client`
  0.9.1 from crates.io and `ed25519-dalek` 3. Saved sign-ins, author keys and release signatures work as before.
- The package library counts the directories an archive implies towards its entry limit.
