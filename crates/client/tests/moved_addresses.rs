//! A home written before the backends moved to `backend.<app>` keeps working:
//! same service, same installs, same sign-in, same trusted keys.
use serde_json::{Value, json};
use silicon_apps_client::{Client, Config, DEFAULT_URL, LocalState, auth, endpoints, signing};

const OLD_APPS: &str = "https://apps.teamofsilicons.com";
const OLD_ACCOUNTS: &str = "https://accounts.teamofsilicons.com";

fn write(state: &LocalState, name: &str, value: Value) {
    std::fs::write(state.root.join(name), value.to_string()).unwrap();
}
fn key(id: &str) -> Value {
    json!({"key_id":id,"public_key":format!("public-{id}"),"source":"endorsed","endorsed_by":"apps-2026-10"})
}
fn installed(server: &str) -> Value {
    json!({"app_id":"ring","channel":"production","version":"1.0.0","target":"macos-aarch64","command":"ring","release_id":"r","package_id":"p","sha256":"s","installed_at":"2026-10-01T00:00:00Z","server":server})
}

#[tokio::test]
async fn a_home_from_before_the_move_stays_with_the_same_services() {
    let home = tempfile::tempdir().unwrap();
    let state = LocalState::new(home.path()).unwrap();
    state.initialize().unwrap();
    write(
        &state,
        "config.json",
        json!({"server":OLD_APPS,"accounts_url":OLD_ACCOUNTS}),
    );
    write(
        &state,
        "installed.json",
        json!({"ring":installed(OLD_APPS),"other":installed("https://apps.example.com")}),
    );
    write(
        &state,
        "session.json",
        json!({"app_id":"silicon-apps","tokens":{"access_token":"access","refresh_token":"refresh","expires_in":3600},"expires_at":chrono::Utc::now().timestamp()+3600,"server":OLD_APPS,"accounts_url":OLD_ACCOUNTS}),
    );
    write(
        &state,
        "trusted-keys.json",
        json!({"servers":{
            OLD_APPS:{"keys":[key("before"),key("gone")],"revoked":[],"checked_at":"2026-11-01T00:00:00Z"},
            DEFAULT_URL:{"keys":[key("after")],"revoked":["gone"],"checked_at":"2026-12-26T00:00:00Z"},
            "https://apps.example.com":{"keys":[key("theirs")]}
        }}),
    );

    let config = state.config().unwrap();
    assert_eq!(config.server, "https://backend.apps.teamofsilicons.com");
    assert_eq!(
        config.accounts_url,
        "https://backend.accounts.teamofsilicons.com"
    );
    let items = state.installed().unwrap();
    assert_eq!(items["ring"].server, DEFAULT_URL);
    assert_eq!(items["other"].server, "https://apps.example.com");
    // The saved sign-in is still in scope: no new login, no request.
    let client = auth::authenticated_client(&state, &config, None)
        .await
        .unwrap();
    assert_eq!(client.base_url().trim_end_matches('/'), DEFAULT_URL);
    let session = auth::read(&state).unwrap().unwrap();
    assert_eq!(session.server, DEFAULT_URL);
    assert_eq!(session.accounts_url, endpoints::ACCOUNTS_BACKEND);

    // Trust learned under the old name counts, and so does every revocation.
    let ids: Vec<_> = signing::trusted_keys(&state, DEFAULT_URL)
        .unwrap()
        .into_iter()
        .map(|key| key.key_id)
        .collect();
    assert_eq!(ids.len(), 3, "{ids:?}");
    for id in ["apps-2026-10", "before", "after"] {
        assert!(ids.iter().any(|known| known == id), "{id}: {ids:?}");
    }
    let theirs = signing::trusted_keys(&state, "https://apps.example.com").unwrap();
    assert_eq!(theirs.len(), 1);
    assert_eq!(theirs[0].key_id, "theirs");
}

/// Programs before 0.4.2 refuse another spelling than theirs, and two versions can share a home:
/// Silicon's installer brings its own copy of `silicon-apps`.
#[test]
fn an_older_program_in_the_same_home_can_read_what_this_one_saves() {
    let home = tempfile::tempdir().unwrap();
    let state = LocalState::new(home.path()).unwrap();
    let config = Config::default();
    state.save_config(&config).unwrap();
    let items = serde_json::from_value(
        json!({"ring":installed(DEFAULT_URL),"other":installed("https://apps.example.com")}),
    )
    .unwrap();
    state.save_installed(&items).unwrap();
    let tokens = serde_json::from_value(
        json!({"access_token":"access","refresh_token":"refresh","expires_in":3600}),
    )
    .unwrap();
    auth::save(&state, &config, tokens).unwrap();

    let read = |name: &str| -> Value {
        serde_json::from_slice(&std::fs::read(state.root.join(name)).unwrap()).unwrap()
    };
    for name in ["config.json", "session.json"] {
        assert_eq!(read(name)["server"], OLD_APPS, "{name}");
        assert_eq!(read(name)["accounts_url"], OLD_ACCOUNTS, "{name}");
    }
    assert_eq!(read("installed.json")["ring"]["server"], OLD_APPS);
    assert_eq!(
        read("installed.json")["other"]["server"],
        "https://apps.example.com"
    );
    // This program calls the backends themselves all the same.
    assert_eq!(state.config().unwrap().server, DEFAULT_URL);
    assert_eq!(state.installed().unwrap()["ring"].server, DEFAULT_URL);
    let session = auth::read(&state).unwrap().unwrap();
    assert_eq!(session.server, DEFAULT_URL);
    assert_eq!(session.accounts_url, endpoints::ACCOUNTS_BACKEND);
}

#[tokio::test]
async fn another_accounts_backend_still_needs_its_own_sign_in() {
    let home = tempfile::tempdir().unwrap();
    let state = LocalState::new(home.path()).unwrap();
    let official = Config::default();
    let tokens = serde_json::from_value(
        json!({"access_token":"access","refresh_token":"refresh","expires_in":3600}),
    )
    .unwrap();
    auth::save(&state, &official, tokens).unwrap();
    let own = Config {
        accounts_url: "https://accounts.example.com".into(),
        ..official
    };
    let error = auth::authenticated_client(&state, &own, None)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("No saved access or refresh token was sent"),
        "{error}"
    );
}

#[test]
fn addresses_need_https_except_on_this_computer() {
    assert!(Client::new("http://apps.example.com", None).is_err());
    assert!(Client::new("http://127.0.0.1:4310", None).is_ok());
    // Only saved data is carried over: an address somebody gives is used as it is.
    assert_eq!(
        Client::new(OLD_APPS, None).unwrap().base_url(),
        "https://apps.teamofsilicons.com/"
    );
}
