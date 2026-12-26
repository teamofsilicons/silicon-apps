use serde_json::json;
use silicon_apps_server::{
    AppState,
    config::{Config, retired_variables, threads},
    error::{ApiError, Result},
    log, serve,
};

const USAGE: &str = "Usage: apps-server [serve | migrate | signing-key generate | ting-register | apply-catalog-presentation-2026-11]";

/// Most threads for work that blocks, which is mostly looking up host names.
/// They exist only while they are needed. This is twice what one round of
/// webhooks can take, so slow names of receivers never hold up a sign-in.
const MOST_WAITING_THREADS: usize = 32;

fn main() {
    let runtime = threads(|name| std::env::var(name).ok()).and_then(|threads| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(threads)
            .max_blocking_threads(MOST_WAITING_THREADS)
            .enable_all()
            .build()
            .map_err(|e| ApiError::unavailable(format!("Could not start threads: {e}")))
    });
    match runtime {
        Ok(runtime) => {
            runtime.block_on(command());
            // A host name that nobody answers for must not hold up the end.
            runtime.shutdown_background();
        }
        Err(e) => fail(&e),
    }
}
/// Say why the program can't go on, and end it.
fn fail(e: &ApiError) -> ! {
    log::error(&e.message, json!({"code":e.code,"hint":e.hint}));
    std::process::exit(1)
}
async fn command() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["signing-key", rest @ ..] => std::process::exit(signing_key(rest)),
        [] | ["serve"] => run().await,
        ["migrate"] => migrate().await,
        ["ting-register"] => ting_register().await,
        ["apply-catalog-presentation-2026-11"] => presentation().await,
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        fail(&e)
    }
}
async fn migrate() -> Result<()> {
    silicon_apps_server::migrate(&Config::from_env()?).await
}
async fn ting_register() -> Result<()> {
    silicon_apps_server::ting::register_type(&Config::from_env()?).await?;
    println!("Registered {}.", silicon_apps_server::ting::EVENT_TYPE);
    Ok(())
}
async fn presentation() -> Result<()> {
    let state = AppState::new(Config::from_env()?).await?;
    println!(
        "{}",
        silicon_apps_server::catalog_presentation::apply(&state.store).await?
    );
    Ok(())
}
async fn run() -> Result<()> {
    let config = Config::from_env()?;
    let retired = retired_variables(|name| std::env::var_os(name).is_some());
    if !retired.is_empty() {
        log::info(
            "Ignoring retired settings. Silicon Apps records no telemetry; remove them from the environment.",
            json!({"settings":retired}),
        );
    }
    if !config.historical_app_ids.is_empty() {
        log::info(
            "Historical app IDs, each creatable only by its configured owner",
            json!({"app_ids":config.historical_app_ids.ids()}),
        );
    }
    let bind = config.bind;
    let development_sign_in = config.dev_auth;
    let state = AppState::new(config).await?;
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .map_err(|e| ApiError::unavailable(format!("Could not bind {bind}: {e}")))?;
    log::info(
        "Silicon Apps is listening",
        json!({"address":bind.to_string(),"development_sign_in":development_sign_in}),
    );
    serve(state, listener, stop()).await
}
/// Ctrl-C, or the signal with which Docker and Kubernetes stop a program.
async fn stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = terminate.recv() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// `apps-server signing-key generate [--key-id ID]`: print a new release
/// signing key for APPS_SIGNING_KEYS and the public key to pin in the CLI.
fn signing_key(args: &[&str]) -> i32 {
    let usage = "Usage: apps-server signing-key generate [--key-id ID]\n\nPrints a new Ed25519 release signing key. Put `env` first in APPS_SIGNING_KEYS (keep older keys after it, comma separated) and pin `public_key` under `key_id` in the CLI.";
    let mut key_id = format!("apps-{}", chrono::Utc::now().format("%Y-%m-%d"));
    match args {
        ["generate"] => {}
        ["generate", "--key-id", id] => key_id = (*id).to_owned(),
        _ => {
            eprintln!("{usage}");
            return 2;
        }
    }
    let (entry, public_key) = silicon_apps_server::signing::generate(&key_id);
    // Check the ID the same way the server will when it loads the key.
    if let Err(e) = silicon_apps_server::signing::Keyring::parse(&entry, &[]) {
        eprintln!("{}: {}\n{}", e.code, e.message, e.hint);
        return 2;
    }
    println!(
        "{}",
        serde_json::json!({
            "key_id": key_id,
            "algorithm": "ed25519",
            "public_key": public_key,
            "env": format!("APPS_SIGNING_KEYS={entry}"),
            "note": "The env value is a secret. Store it only in the runtime secret."
        })
    );
    0
}
