use serde_json::{Value, json};
use silicon_apps_client::{LocalState, install::Installed};
use std::collections::BTreeMap;
use tokio::process::Command;

fn apps(home: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_silicon-apps"));
    command.args(["--json", "--home"]).arg(home);
    for name in [
        "APPS_TOKEN",
        "SILICON_APPS_BACKEND_URL",
        "APPS_URL",
        "SILICON_ACCOUNTS_BACKEND_URL",
        "ACCOUNTS_URL",
        "SILICON_HOME",
    ] {
        command.env_remove(name);
    }
    command
}

#[tokio::test]
async fn malformed_arguments_return_actionable_json_and_nonzero_status() {
    let home = tempfile::tempdir().unwrap();
    let output = apps(home.path()).arg("install").output().await.unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "invalid_arguments");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("<APP>")
    );
}

#[tokio::test]
async fn docs_are_bundled_machine_readable_and_include_the_traversable_command_tree() {
    let home = tempfile::tempdir().unwrap();
    for topic in [
        "start", "publish", "manifest", "install", "auth", "storage", "why", "tree",
    ] {
        let output = apps(home.path())
            .args(["docs", topic])
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "docs {topic} exited {}: stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["topic"], topic);
        let content = value["content"].as_str().unwrap();
        assert!(content.len() > 100);
        assert!(!content.contains("--allow-install-script"));
        if topic == "start" || topic == "auth" {
            assert!(content.contains("silicon-apps login --slt TOKEN"));
            assert!(!content.contains("SILICON_STK"));
        }
        if topic == "tree" {
            assert!(content.contains("silicon-apps authors invite"));
            assert!(content.contains("silicon-apps config accounts"));
            assert!(!content.to_lowercase().contains("telemetry"));
            assert!(content.contains("--idempotency-key"));
        } else {
            assert_eq!(content, silicon_apps_client::docs::guide(topic));
        }
    }
    assert!(
        !home.path().join(".apps").exists(),
        "reading docs created local state"
    );
}

#[tokio::test]
async fn retired_telemetry_command_and_variables_change_nothing() {
    const REMOVED: &str =
        "Telemetry was removed from Silicon Apps; there is nothing to turn on or off.";
    let home = tempfile::tempdir().unwrap();
    for args in [
        &["config", "telemetry"][..],
        &["config", "telemetry", "off"],
        &["config", "telemetry", "on"],
    ] {
        let output = apps(home.path()).args(args).output().await.unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["message"], REMOVED, "{args:?}");
    }
    let output = Command::new(env!("CARGO_BIN_EXE_silicon-apps"))
        .arg("--home")
        .arg(home.path())
        .args(["config", "telemetry", "off"])
        .env_remove("SILICON_HOME")
        .output()
        .await
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim_end(),
        REMOVED
    );
    assert!(output.stderr.is_empty());
    assert!(
        !home.path().join(".apps").exists(),
        "the retired command wrote local state"
    );

    // Packagers' release environments may still set the old variables.
    let package = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sample-package");
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("hello-apps.tar.gz");
    let output = apps(home.path())
        .args(["pack"])
        .arg(&package)
        .arg("--output")
        .arg(&archive)
        .env("APPS_TELEMETRY", "0")
        .env("APPS_TELEMETRY_ENABLED", "false")
        .env("APPS_TELEMETRY_KEY", "retired")
        .env("APPS_TELEMETRY_TABLE_KEY", "retired")
        .env("SPACE_STATION_URL", "http://127.0.0.1:9")
        .env("SPACE_STATION_HOME", out.path())
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        value["sha256"],
        silicon_apps_client::package::sha256(&std::fs::read(&archive).unwrap())
    );
    assert_eq!(
        std::fs::read_dir(out.path()).unwrap().count(),
        1,
        "only the archive was written"
    );
}

#[tokio::test]
async fn daemon_once_exits_unsuccessfully_when_an_app_cannot_be_updated() {
    let home = tempfile::tempdir().unwrap();
    let state = LocalState::new(home.path()).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let item = Installed {
        mcp: None,
        app_id: "fixture".into(),
        channel: "production".into(),
        version: "1.0.0".into(),
        target: silicon_apps_client::package::current_target()
            .unwrap()
            .into(),
        command: "fixture".into(),
        release_id: "release-1".into(),
        package_id: "package-1".into(),
        sha256: "0".repeat(64),
        installed_at: "2026-01-01T00:00:00Z".into(),
        server: server.clone(),
        signature_key_id: None,
        author_key_id: None,
        signed_by: None,
        install_script: None,
    };
    state
        .save_installed(&BTreeMap::from([("fixture".into(), item)]))
        .unwrap();
    let output = apps(home.path())
        .args(["--apps-backend-url", &server, "daemon", "run", "--once"])
        .output()
        .await
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["result"]["items"][0]["status"], "failed");
    assert!(
        value["result"]["items"][0]["error"]
            .as_str()
            .unwrap()
            .contains("could not reach")
    );
    assert_eq!(
        value,
        serde_json::from_slice::<Value>(&std::fs::read(state.root.join("updater.json")).unwrap())
            .unwrap()
    );
}

#[tokio::test]
async fn an_ended_sign_in_stops_neither_public_commands_nor_updates() {
    use axum::{Json, Router, http::StatusCode, routing};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let renewals = Arc::new(AtomicUsize::new(0));
    let asked = renewals.clone();
    let app = Router::new()
        .route(
            "/v1/auth/refresh",
            routing::post(move || {
                asked.fetch_add(1, Ordering::SeqCst);
                async {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error":{"code":"accounts_error","message":"Used before.","hint":""}})),
                    )
                }
            }),
        )
        .route(
            "/v1/apps",
            routing::get(|headers: axum::http::HeaderMap| async move {
                assert!(!headers.contains_key("Authorization"));
                Json(json!({"items":[{"app_id":"briefcase"}]}))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let home = tempfile::tempdir().unwrap();
    let state = LocalState::new(home.path()).unwrap();
    let config = silicon_apps_client::Config {
        server: server.clone(),
        ..Default::default()
    };
    silicon_apps_client::auth::save(
        &state,
        &config,
        serde_json::from_value(json!({"access_token":"old","refresh_token":"used","expires_in":0}))
            .unwrap(),
    )
    .unwrap();
    let run = async |arguments: &[&str]| {
        apps(home.path())
            .args(["--apps-backend-url", &server])
            .args(arguments)
            .output()
            .await
            .unwrap()
    };
    let updater = run(&["daemon", "run", "--once"]).await;
    assert_eq!(updater.status.code(), Some(0));
    let updater: Value = serde_json::from_slice(&updater.stdout).unwrap();
    assert_eq!(updater["result"]["items"], json!([]));
    assert!(
        updater["sign_in"]
            .as_str()
            .unwrap()
            .contains("silicon-apps login")
    );
    let search = run(&["search", "briefcase"]).await;
    assert_eq!(search.status.code(), Some(0));
    let search: Value = serde_json::from_slice(&search.stdout).unwrap();
    assert_eq!(search["items"][0]["app_id"], "briefcase");
    let status = run(&["login", "status"]).await;
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["authenticated"], false);
    assert_eq!(renewals.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn validation_returns_all_schema_and_semantic_errors_together() {
    let home = tempfile::tempdir().unwrap();
    let package = tempfile::tempdir().unwrap();
    std::fs::write(package.path().join("apps.yaml"), "app_id: []\nversion: invalid\nunknown: true\ntargets:\n  linux-x86_64:\n    binary: missing\n    install_script: 17\n").unwrap();
    let output = apps(home.path())
        .arg("validate")
        .arg(package.path())
        .output()
        .await
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["valid"], false);
    let errors = report["errors"].as_array().unwrap();
    for name in [
        "app_id:",
        "version:",
        "command:",
        "unknown",
        "install_script:",
        "existing regular file",
    ] {
        assert!(
            errors
                .iter()
                .any(|error| error.as_str().unwrap().contains(name)),
            "missing {name}: {report}"
        );
    }
    assert_ne!(report, json!({"valid": true}));
}

/// A `silicon-apps` package for this computer whose command is `script`.
#[cfg(unix)]
fn archive(version: &str, script: &str) -> Vec<u8> {
    use silicon_apps_client::package;
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("apps.yaml"), format!("app_id: silicon-apps\nversion: {version}\ncommand: apps\ntargets:\n  {}:\n    binary: apps\n", package::current_target().unwrap())).unwrap();
    fs::write(dir.path().join("apps"), script).unwrap();
    fs::set_permissions(dir.path().join("apps"), fs::Permissions::from_mode(0o755)).unwrap();
    package::pack_directory(dir.path()).unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn unix_daemon_self_update_executes_new_binary_with_same_supervised_pid() {
    use axum::{
        Json, Router,
        routing::{get, post},
    };
    use silicon_apps_client::{Config, install, package};
    use std::{fs, time::Duration};

    let updated = archive(
        "2.0.0",
        "#!/bin/sh\nprintf '%s\\n%s\\n' \"$$\" \"$*\" > \"$APPS_HANDOFF_MARKER\"\n",
    );
    let mut resolution = json!({
        "app_id":"silicon-apps",
        "release":{"id":"release-2","app_id":"silicon-apps","channel":"production","version":"2.0.0","package_ids":["package-2"]},
        "package":{"id":"package-2","target":package::current_target().unwrap(),"sha256":package::sha256(&updated),"size":updated.len(),"command":"apps"},
        "download_path":"/package"
    });
    // The service signs what it serves; this fixture signs the same way.
    let ring = silicon_apps_server::signing::Keyring::parse(
        &silicon_apps_server::signing::generate("fixture").0,
        &[],
    )
    .unwrap();
    let message = silicon_apps_server::signing::release_message(
        &silicon_apps_server::signing::ReleaseFields {
            app_id: "silicon-apps",
            target: package::current_target().unwrap(),
            version: "2.0.0",
            channel: "production",
            sha256: &package::sha256(&updated),
            size: updated.len() as u64,
            release_id: "release-2",
            install_script_sha256: None,
        },
    );
    let (key_id, signature) = ring.sign(&message);
    resolution["signature"] = json!({"key_id":key_id,"algorithm":"ed25519","signature":signature});
    let keys = json!({"keys":[{"key_id":key_id,"public_key":ring.active_public_key(),"status":"active","endorsements":[]}],"revoked":[]});
    let router = Router::new()
        .route(
            "/.well-known/silicon-apps-keys.json",
            get(move || {
                let keys = keys.clone();
                async move { Json(keys) }
            }),
        )
        .route(
            "/v1/apps/silicon-apps/resolve",
            get(move || {
                let value = resolution.clone();
                async move { Json(value) }
            }),
        )
        .route(
            "/package",
            get(move || {
                let bytes = updated.clone();
                async move { bytes }
            }),
        )
        .route(
            "/v1/apps/silicon-apps/installs",
            post(|| async { Json(json!({"installs":1})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let home = tempfile::tempdir().unwrap();
    let state = LocalState::new(home.path()).unwrap();
    let config = Config {
        server: server_url.clone(),
        ..Config::default()
    };
    state.save_config(&config).unwrap();
    let original = archive("1.0.0", "#!/bin/sh\nexit 1\n");
    install::install_local(
        &state,
        &config,
        &"silicon-apps".parse().unwrap(),
        install::LocalArchive {
            sha256: package::sha256(&original),
            bytes: original,
        },
        false,
    )
    .await
    .unwrap();
    let marker = home.path().join("new-updater-started");
    let mut child = apps(home.path())
        .args(["daemon", "run"])
        .env("APPS_HANDOFF_MARKER", &marker)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let original_pid = child.id().unwrap();
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
    let receipt = fs::read_to_string(marker).unwrap();
    let mut lines = receipt.lines();
    assert_eq!(lines.next().unwrap().parse::<u32>().unwrap(), original_pid);
    let arguments = lines.next().unwrap();
    assert!(arguments.contains(&format!("--apps-backend-url {server_url}")));
    assert!(arguments.ends_with("daemon run"));
    assert_eq!(state.installed().unwrap()["silicon-apps"].version, "2.0.0");
    assert_eq!(
        silicon_apps_client::updater::status(&state).unwrap()["running"],
        false
    );
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn complete_help_tree_fits_the_windows_default_process_stack() {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new("sh")
        .args([
            "-c",
            "ulimit -s 1024; exec \"$1\" --json docs tree",
            "apps-small-stack",
        ])
        .arg(env!("CARGO_BIN_EXE_silicon-apps"))
        .env("SILICON_HOME", home.path())
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "help tree failed on 1 MiB stack: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let guide: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(guide["topic"], "tree");
    assert!(
        guide["content"]
            .as_str()
            .unwrap()
            .contains("silicon-apps authors invite")
    );
}

/// Flag, then environment, then the saved setting, then the
/// built-in address. Earlier names are not read.
#[tokio::test]
async fn backend_addresses_can_be_changed_without_a_new_build() {
    let home = tempfile::tempdir().unwrap();
    let show = async |env: &[(&str, &str)], flags: &[&str]| -> (String, String) {
        let mut command = apps(home.path());
        let output = command
            .envs(env.iter().copied())
            .args(flags)
            .args(["config", "show", "--json"])
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        (
            value["config"]["server"].as_str().unwrap().to_owned(),
            value["config"]["accounts_url"].as_str().unwrap().to_owned(),
        )
    };
    let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
    let official = pair(
        "https://backend.apps.teamofsilicons.com",
        "https://backend.accounts.teamofsilicons.com",
    );
    assert_eq!(show(&[], &[]).await, official);
    // The names from before 2026-12 change nothing.
    let old = [
        ("APPS_URL", "https://old.example.com"),
        ("ACCOUNTS_URL", "https://accounts.old.example.com"),
    ];
    assert_eq!(show(&old, &[]).await, official);
    for (name, address) in [
        ("apps-backend-url", "https://saved.example.com"),
        ("accounts-backend-url", "https://accounts.saved.example.com"),
    ] {
        let output = apps(home.path())
            .args(["config", name, address])
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(
        show(&[], &[]).await,
        pair(
            "https://saved.example.com",
            "https://accounts.saved.example.com"
        )
    );
    let environment = [
        ("SILICON_APPS_BACKEND_URL", "https://env.example.com"),
        (
            "SILICON_ACCOUNTS_BACKEND_URL",
            "https://accounts.env.example.com",
        ),
    ];
    assert_eq!(
        show(&environment, &[]).await,
        pair(
            "https://env.example.com",
            "https://accounts.env.example.com"
        )
    );
    assert_eq!(
        show(
            &environment,
            &[
                "--apps-backend-url",
                "https://flag.example.com",
                "--accounts-backend-url",
                "https://accounts.flag.example.com"
            ]
        )
        .await,
        pair(
            "https://flag.example.com",
            "https://accounts.flag.example.com"
        )
    );
}

/// The updater up to 0.4.0 starts the release it installed with these exact
/// arguments. Released installers pass `--server` to `install`.
#[cfg(unix)]
#[tokio::test]
async fn an_earlier_updater_and_installer_can_start_this_release() {
    use silicon_apps_client::package;
    // Nothing is installed yet, so the updater's one pass calls nobody.
    let server_url = "http://127.0.0.1:1";
    let home = tempfile::tempdir().unwrap();
    let output = apps(home.path())
        .args([
            "--server",
            server_url,
            "--accounts-url",
            "https://accounts.teamofsilicons.com",
            "daemon",
            "run",
            "--once",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let bytes = archive("1.0.0", "#!/bin/sh\nexit 0\n");
    let file = home.path().join("apps.tar.gz");
    std::fs::write(&file, &bytes).unwrap();
    let output = apps(home.path())
        .env("SILICON_APPS_NO_DAEMON", "1")
        .args(["--server", "https://apps.teamofsilicons.com"])
        .args(["install", "silicon-apps", "--archive"])
        .arg(&file)
        .args(["--sha256", &package::sha256(&bytes)])
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let state = LocalState::new(home.path()).unwrap();
    assert_eq!(
        state.installed().unwrap()["silicon-apps"].server,
        "https://backend.apps.teamofsilicons.com"
    );

    // Nobody else can use them.
    let output = apps(home.path())
        .args(["--server", server_url, "installed"])
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--apps-backend-url"));
}
