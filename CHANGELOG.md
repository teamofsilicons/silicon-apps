# Changelog

## Store website and backend, not released yet

- `https://apps.teamofsilicons.com` is only the website. CLI versions up to 0.4.1 call the API there and now get an error
  that says to update: run the installer again. They no longer update themselves. Versions from 0.4.2 on call the backend.
- Everybody has to sign in to the store website once more.
- `/health` only says that the API is up. The version is in `/v1/capabilities`.

## CLI 0.4.3

- The Linux programs also start on older systems: Debian 12, Ubuntu 22.04, Amazon Linux 2023 and everything else with
  glibc 2.34 or newer. Up to 0.4.2 they needed glibc 2.38. Nothing else changes.

## CLI and client 0.4.2, package library 0.2.4

- Calls the services at their own addresses, `backend.apps.teamofsilicons.com` and `backend.accounts.teamofsilicons.com`.
  Saved sign-ins, installs and trusted keys carry over.
- The options `--server` and `--accounts-url` are now called `--apps-backend-url` and `--accounts-backend-url`, the settings
  `server` and `accounts` are `apps-backend-url` and `accounts-backend-url`, and the variables `APPS_URL` and `ACCOUNTS_URL` are
  `SILICON_APPS_BACKEND_URL` and `SILICON_ACCOUNTS_BACKEND_URL`. Updaters and installers released before still work.
- The updater asks once for all installed apps, and waits longer after each failed update, up to 6 hours.
- A sign-in that Silicon Accounts no longer renews doesn't stop updates any more. The updater, `search`, `install` and other
  commands go on without it and say that a new `silicon-apps login` is needed.
- A renewal whose answer got lost is sent again under the same name. With a server that passes the name on, it no longer ends
  the sign-in.
- Two versions can use the same home folder: saved sign-ins, installs and settings keep the earlier spelling of the official
  addresses, which every version understands.
- `silicon-accounts-client` 0.10.0 from crates.io.

## CLI and client 0.4.1, package library 0.2.3

- Clears RUSTSEC-2026-0620 (`curve25519-dalek`) and RUSTSEC-2026-0387 (`crypto-bigint`): `silicon-accounts-client`
  0.9.1 from crates.io and `ed25519-dalek` 3. Saved sign-ins, author keys and release signatures work as before.
- The package library counts the directories an archive implies towards its entry limit.
