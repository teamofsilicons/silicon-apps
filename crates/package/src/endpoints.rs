//! Every teamofsilicons.com address the server, the client library and the CLI
//! call or link to. `backend.<app>` is a service; `<app>` is its website.
//!
//! All of them can be changed without a new build. The order is: command-line
//! flag, environment variable, saved setting, then the default here.

pub const APPS_BACKEND: &str = "https://backend.apps.teamofsilicons.com";
pub const APPS_PAGES: &str = "https://apps.teamofsilicons.com";
pub const ACCOUNTS_BACKEND: &str = "https://backend.accounts.teamofsilicons.com";
pub const ACCOUNTS_PAGES: &str = "https://accounts.teamofsilicons.com";
pub const ORGANIZATIONS_BACKEND: &str = "https://backend.organizations.teamofsilicons.com";
pub const DOCS: &str = "https://developers.teamofsilicons.com/docs/apps";
pub const COMPANY: &str = "https://teamofsilicons.com";

/// The current address of a backend named in saved data. Until 2026-12 the
/// official backends shared their website's address, so installs, sign-ins and
/// trusted keys saved before then name it; without this they would be stranded.
/// Only for reading what is on disk: an address somebody types is used as it is.
pub fn from_saved(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    match url {
        APPS_PAGES => APPS_BACKEND.into(),
        ACCOUNTS_PAGES => ACCOUNTS_BACKEND.into(),
        _ => url.into(),
    }
}
/// The spelling to write to disk: for the official backends the earlier one, see [`from_saved`].
/// Two versions can share one home, because Silicon's installer brings its own copy, and programs
/// before 0.4.2 refuse sign-ins and installs that name another address than theirs.
pub fn to_saved(url: &str) -> String {
    match url.trim().trim_end_matches('/') {
        APPS_BACKEND => APPS_PAGES.into(),
        ACCOUNTS_BACKEND => ACCOUNTS_PAGES.into(),
        _ => url.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_data_names_the_official_backends_as_every_version_knows_them() {
        assert_eq!(to_saved(APPS_BACKEND), "https://apps.teamofsilicons.com");
        assert_eq!(
            to_saved("https://backend.accounts.teamofsilicons.com/"),
            "https://accounts.teamofsilicons.com"
        );
        for official in [APPS_BACKEND, ACCOUNTS_BACKEND] {
            assert_eq!(from_saved(&to_saved(official)), official);
        }
        for other in [
            "https://apps.example.com/tenant/",
            "http://127.0.0.1:4310",
            "",
        ] {
            assert_eq!(to_saved(other), other);
        }
    }

    #[test]
    fn only_the_earlier_official_addresses_become_the_new_ones() {
        assert_eq!(from_saved("https://apps.teamofsilicons.com/"), APPS_BACKEND);
        assert_eq!(from_saved(ACCOUNTS_PAGES), ACCOUNTS_BACKEND);
        assert_eq!(from_saved(APPS_BACKEND), APPS_BACKEND);
        for other in [
            "https://apps.example.com",
            "http://apps.teamofsilicons.com",
            "https://apps.teamofsilicons.com.example.com",
            "https://apps.teamofsilicons.com/tenant",
            "http://127.0.0.1:4310",
            "",
        ] {
            assert_eq!(from_saved(other), other);
        }
    }
}
