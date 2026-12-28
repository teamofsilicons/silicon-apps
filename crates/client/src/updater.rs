//! The sole updater: one locked process checks every installed channel once per minute.
use crate::{
    Client, Config, LocalState, MAX_UPDATE_ITEMS, UpdateItem, Updates, auth,
    install::{self, InstallSpec},
    state,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path, process::Stdio, time::Duration};

/// The longest wait between two tries of a release that does not install.
const LONGEST_RETRY_SECONDS: u64 = 6 * 60 * 60;
/// The longest wait between two checks while the server gives no answer.
const LONGEST_CHECK_SECONDS: u64 = 10 * 60;

/// A release that did not install. Each try loads the whole package again, so
/// the updater waits longer after every failure of the same release.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Failure {
    release_id: String,
    failures: u32,
    /// Unix seconds.
    retry_at: i64,
}
impl Failure {
    /// `chance` is between 0 and 1 and spreads the computers out.
    fn after(previous: Option<&Self>, release_id: &str, now: i64, chance: f64) -> Self {
        let failures = previous
            .filter(|p| p.release_id == release_id)
            .map_or(0, |p| p.failures)
            .saturating_add(1);
        let wait = longer(60, failures, LONGEST_RETRY_SECONDS);
        Self {
            release_id: release_id.into(),
            failures,
            retry_at: now + spread(wait, chance).as_secs() as i64,
        }
    }
    /// Whether this release has to wait. A newer release never does, and a
    /// clock that was set back cannot make the wait longer.
    fn waits(&self, release_id: &str, now: i64) -> bool {
        self.release_id == release_id
            && self.retry_at > now
            && self.retry_at - now <= 2 * LONGEST_RETRY_SECONDS as i64
    }
}
/// `seconds`, doubled for every failure, up to `longest`.
fn longer(seconds: u64, failures: u32, longest: u64) -> u64 {
    seconds
        .saturating_mul(1u64 << failures.min(20))
        .min(longest.max(seconds))
}
/// Up to a fifth shorter or longer, so that computers do not all ask together.
fn spread(seconds: u64, chance: f64) -> Duration {
    Duration::from_secs_f64(seconds as f64 * (0.8 + 0.4 * chance.clamp(0.0, 1.0)))
}
fn failures_file(state: &LocalState) -> std::path::PathBuf {
    state.root.join("update-failures.json")
}

/// Check now and install what is new, also releases that failed before.
pub async fn update(
    client: &Client,
    state: &LocalState,
    config: &Config,
    app: Option<&str>,
) -> Result<Value> {
    check(client, state, config, app, false).await
}
/// One question for all apps of this registry. `None`: the server is older and
/// answers one app at a time.
async fn ask(client: &Client, items: &[UpdateItem]) -> Result<Option<Updates>> {
    let mut all = Updates::default();
    for part in items.chunks(MAX_UPDATE_ITEMS) {
        let Some(answer) = client.updates(part).await? else {
            return Ok(None);
        };
        all.changed.extend(answer.changed);
        all.unavailable.extend(answer.unavailable);
    }
    Ok(Some(all))
}
async fn check(
    client: &Client,
    state: &LocalState,
    config: &Config,
    app: Option<&str>,
    automatic: bool,
) -> Result<Value> {
    install::flush_install_events(client, state).await?;
    let mut results = vec![];
    let items = state.installed()?;
    if let Some(app) = app {
        ensure!(items.contains_key(app), "{app} is not installed");
    }
    let scope = auth::service_scope(client.base_url())?;
    let question: Vec<UpdateItem> = items
        .values()
        .filter(|i| i.mcp.is_none() && i.server == scope)
        .map(|i| UpdateItem {
            app_id: i.app_id.clone(),
            channel: i.channel.clone(),
            target: i.target.clone(),
            release_id: i.release_id.clone(),
        })
        .collect();
    // One app is one question either way.
    let answer = if app.is_none() && question.len() > 1 {
        ask(client, &question).await?
    } else {
        None
    };
    // A damaged file only means trying again at once.
    let before: BTreeMap<String, Failure> =
        state::read_json(&failures_file(state)).unwrap_or_default();
    let mut failures = before.clone();
    failures.retain(|app, _| items.contains_key(app));
    for item in items
        .values()
        .filter(|i| app.is_none_or(|app| app == i.app_id))
    {
        // The release this pass tries to install, once it is known.
        let mut trying: Option<String> = None;
        let now = chrono::Utc::now().timestamp();
        let waiting = |release_id: &str| {
            before
                .get(&item.app_id)
                .filter(|f| automatic && f.waits(release_id, now))
                .map(|f| {
                    json!({"app_id":item.app_id,"status":"waiting","failures":f.failures,
                        "retry_at":chrono::DateTime::from_timestamp(f.retry_at, 0).map(|t| t.to_rfc3339()),
                        "notice":format!("The last update did not install, so the next try waits. To try now, run silicon-apps update {}.",item.app_id)})
                })
        };
        let spec = InstallSpec {
            app_id: item.app_id.clone(),
            channel: item.channel.clone(),
            version: None,
        };
        let result=async {
            ensure!(!item.server.is_empty(),"{} has an unscoped legacy installation. Explicitly reinstall from the intended server with --yes before automatic updates can resume.",item.app_id);
            ensure!(item.server==auth::service_scope(client.base_url())?,"{} is installed from {}; selected registry {} cannot update it. Use --apps-backend-url {} update {} or explicitly reinstall from another registry with --yes.",item.app_id,item.server,client.base_url(),item.server,item.app_id);
            if let Some(binding)=&item.mcp {
                // Preserve the selected variant even if a CLI appeared later.
                // Never send credentials to an endpoint that changed in the catalog.
                let resolved=client.resolve_variant(&spec,&item.target,"mcp").await?;
                ensure!(resolved["app_id"]==item.app_id && resolved["variant"]=="mcp" && resolved["target"]==item.target,"MCP endpoint unavailable");
                let listing:crate::package::McpListing=serde_json::from_value(resolved["mcp"].clone())?;
                listing.endpoint.validate()?;
                ensure!(binding.endpoint==listing.endpoint && listing.id==item.release_id,
                    "MCP endpoint changed. Review it with silicon-apps show {} then explicitly reinstall with --mcp.",item.app_id);
                // Full daemon passes already include the shared runtime once.
                if app.is_some(){crate::mcp::ensure_runtime(client,state,config).await?;}
                return Ok(json!({"app_id":item.app_id,"status":"current","variant":"mcp","command":item.command,"runtime":crate::mcp::RUNTIME}));
            }
            let current=||json!({"app_id":item.app_id,"status":"current","version":item.version});
            if let Some(answer)=&answer {
                let same=|app_id:&str,channel:&str,target:&str|app_id==item.app_id && channel==item.channel && target==item.target;
                if let Some(problem)=answer.unavailable.iter().find(|p|same(&p.app_id,&p.channel,&p.target)) {return Err(problem.error.clone().into());}
                let Some(change)=answer.changed.iter().find(|c|same(&c.app_id,&c.channel,&c.target)) else {return Ok(current());};
                if let Some(receipt)=waiting(&change.release_id){return Ok(receipt);}
            }
            let latest=client.resolve(&spec,&item.target).await?;
            if latest.release.id==item.release_id {return Ok(current());}
            if let Some(receipt)=waiting(&latest.release.id){return Ok(receipt);}
            trying=Some(latest.release.id.clone());
            // A withdrawn release is replaced by the latest good one on its
            // channel, even when that one has a lower version.
            let withdrawn=latest.withdrawn.iter().find(|w|w.release_id==item.release_id).cloned();
            if let Some(receipt)=defer_self_install(state,config,&spec,false)?{return Ok(receipt);}
            let outcome=install::install(client,state,config,&spec,false).await?;
            let mut result=json!({"app_id":item.app_id,"status":"updated","version":outcome.installed.version,"previous_version":item.version,"warning":outcome.warning,"notice":outcome.notice});
            if let Some(w)=withdrawn {
                result["status"]=json!("replaced_withdrawn");
                result["withdrawn"]=json!({"version":w.version,"reason":w.reason,"withdrawn_at":w.withdrawn_at});
                result["notice"]=json!(format!("{} {} was withdrawn by its authors ({}); moved to {}.",item.app_id,item.version,w.reason,outcome.installed.version));
                if let Some(script)=outcome.notice { result["install_script_notice"]=json!(script); }
            }
            Ok::<_,anyhow::Error>(result)
        }.await;
        match (&result, &trying) {
            (Ok(value), _) if value["status"] == "waiting" => {}
            (Ok(_), _) => {
                failures.remove(&item.app_id);
            }
            (Err(_), Some(release)) => {
                let failure =
                    Failure::after(before.get(&item.app_id), release, now, rand::random());
                failures.insert(item.app_id.clone(), failure);
            }
            // The server did not answer: nothing was downloaded.
            (Err(_), None) => {}
        }
        results.push(match result {
            Ok(value) => value,
            Err(error) => {
                json!({"app_id":item.app_id,"status":"failed","error":format!("{error:#}")})
            }
        });
    }
    if failures != before {
        state::atomic_json(&failures_file(state), &failures)?;
    }
    Ok(json!({"items":results}))
}
pub fn status(state: &LocalState) -> Result<Value> {
    let running = if state.root.join("locks/daemon").exists() {
        state.lock("daemon").is_err()
    } else {
        false
    };
    let last: Value = state::read_json(&state.root.join("updater.json"))?;
    Ok(
        json!({"running":running,"interval_seconds":state.config()?.update_interval_seconds,"last_run":last}),
    )
}
pub async fn run(state: &LocalState, once: bool) -> Result<Value> {
    run_with_overrides(state, once, None, None).await
}
pub async fn run_with_overrides(
    state: &LocalState,
    once: bool,
    server: Option<&str>,
    accounts_url: Option<&str>,
) -> Result<Value> {
    let _lock = state.lock("daemon")?;
    let stop = state.root.join("daemon-stop");
    if !once && stop.exists() {
        return Ok(json!({"status":"stopped"}));
    }
    state::atomic_json(
        &state.root.join("daemon.json"),
        &json!({"pid":std::process::id(),"started_at":chrono::Utc::now().to_rfc3339()}),
    )?;
    // Checks in a row without an answer from the server.
    let mut unanswered = 0u32;
    loop {
        let mut config = state.config()?;
        if let Some(url) = server {
            config.server = url.to_owned();
        }
        if let Some(url) = accounts_url {
            config.accounts_url = url.to_owned();
        }
        let mut client =
            auth::authenticated_client(state, &config, std::env::var("APPS_TOKEN").ok()).await;
        // An ended sign-in only stops what needs an account, never the updates of public apps.
        let ended = client
            .as_ref()
            .err()
            .filter(|error| error.is::<auth::SignInEnded>())
            .map(|error| error.to_string());
        if ended.is_some() {
            client = Client::new(&config.server, None);
        }
        let result = match client {
            Ok(client) => check(&client, state, &config, None, !once).await,
            Err(error) => Err(error),
        };
        unanswered = if result.is_ok() {
            0
        } else {
            unanswered.saturating_add(1)
        };
        let mut value = match result {
            Ok(value) => json!({"at":chrono::Utc::now().to_rfc3339(),"result":value}),
            Err(error) => {
                json!({"at":chrono::Utc::now().to_rfc3339(),"error":format!("{error:#}")})
            }
        };
        if let Some(ended) = ended {
            value["sign_in"] = json!(ended);
        }
        state::atomic_json(&state.root.join("updater.json"), &value)?;
        if !once && stop.exists() {
            return Ok(json!({"status":"stopped"}));
        }
        if !once
            && value["result"]["items"].as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item["app_id"] == crate::APP_ID && item["status"] == "updated")
            })
        {
            // A successful self-update must replace the updater's own running code too.
            drop(_lock);
            let executable = preferred_executable(state, &std::env::current_exe()?)?;
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                // Preserve the process ID and supervisor relationship on launchd/systemd.
                let error = std::process::Command::new(executable)
                    .arg("--home")
                    .arg(&state.home)
                    .arg("--apps-backend-url")
                    .arg(&config.server)
                    .arg("--accounts-backend-url")
                    .arg(&config.accounts_url)
                    .args(["daemon", "run"])
                    .exec();
                return Err(error).context("Apps updated, but its updater could not reload the new executable; restart it with silicon-apps daemon start");
            }
            #[cfg(not(unix))]
            return start_process_configured(state, &executable, &config).await;
        }
        if once {
            return Ok(value);
        }
        let interval = config.update_interval_seconds.max(10);
        let delay = tokio::time::sleep(spread(
            longer(interval, unanswered, LONGEST_CHECK_SECONDS),
            rand::random(),
        ));
        tokio::pin!(delay);
        loop {
            tokio::select! { _=&mut delay=>break, _=tokio::time::sleep(Duration::from_secs(1))=>{if stop.exists(){return Ok(json!({"status":"stopped"}));}}, _=tokio::signal::ctrl_c()=>return Ok(json!({"status":"stopped"})) }
        }
    }
}
pub async fn start(state: &LocalState, executable: &Path) -> Result<Value> {
    start_configured(state, executable, &state.config()?).await
}
pub async fn start_configured(
    state: &LocalState,
    executable: &Path,
    config: &Config,
) -> Result<Value> {
    state.initialize()?;
    state.save_config(config)?;
    clear_stop_request(state)?;
    if status(state)?["running"] == true {
        return Ok(json!({"status":"already_running"}));
    }
    if state.root.join("service.json").is_file() {
        activate_registered_service()?;
        return Ok(
            json!({"status":"starting","message":"The registered updater service is starting with its saved configuration."}),
        );
    }
    start_process_configured(state, executable, config).await
}

/// Start a detached process directly. Used by startup launchers without recursively starting
/// their own registered service; Windows copies the latest installed executable on every run.
pub async fn start_process_configured(
    state: &LocalState,
    executable: &Path,
    config: &Config,
) -> Result<Value> {
    state.initialize()?;
    state.save_config(config)?;
    clear_stop_request(state)?;
    if status(state)?["running"] == true {
        return Ok(json!({"status":"already_running"}));
    }
    let executable = runtime_executable(state, &preferred_executable(state, executable)?)?;
    let log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(state.root.join("updater.log"))?;
    let mut command = std::process::Command::new(&executable);
    command
        .arg("--home")
        .arg(&state.home)
        .args(["daemon", "run"])
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    detach_process(&mut command);
    command
        .spawn()
        .context("could not start Apps updater process")?;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if status(state)?["running"] == true {
            return Ok(json!({"status":"started"}));
        }
    }
    anyhow::bail!(
        "updater did not start; inspect {}",
        state.root.join("updater.log").display()
    )
}
pub async fn stop(state: &LocalState) -> Result<Value> {
    state::atomic_write(&state.root.join("daemon-stop"), b"stop")?;
    if status(state)?["running"] != true {
        return Ok(json!({"status":"not_running"}));
    }
    #[cfg(target_os = "macos")]
    if state.root.join("service.json").is_file() {
        ensure!(
            std::process::Command::new("launchctl")
                .arg("disable")
                .arg(launchd_label()?)
                .status()?
                .success(),
            "could not pause automatic launchd restarts; updater has not been stopped"
        );
    }
    for _ in 0..30 {
        // Old updaters clear the marker on exit. Reassert it so a supervisor
        // restarting the newly installed binary cannot undo the stop request.
        state::atomic_write(&state.root.join("daemon-stop"), b"stop")?;
        tokio::time::sleep(Duration::from_millis(100)).await;
        if status(state)?["running"] != true {
            return Ok(json!({"status":"stopped"}));
        }
    }
    Ok(
        json!({"status":"stop_requested","message":"Updater will stop after its current install finishes."}),
    )
}
/// Write a reviewed native service definition. Activating it is explicit CLI behavior.
pub fn service_definition(
    state: &LocalState,
    executable: &Path,
) -> Result<(std::path::PathBuf, String)> {
    #[cfg(target_os = "macos")]
    {
        let escaped = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;")
        };
        let path = dirs::home_dir()
            .context("home not found")?
            .join("Library/LaunchAgents/com.teamofsilicons.apps.plist");
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>Label</key><string>com.teamofsilicons.apps</string><key>ProgramArguments</key><array><string>{}</string><string>--home</string><string>{}</string><string>daemon</string><string>run</string></array><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict><key>StandardOutPath</key><string>{}</string><key>StandardErrorPath</key><string>{}</string></dict></plist>\n",
            escaped(&executable.to_string_lossy()),
            escaped(&state.home.to_string_lossy()),
            escaped(&state.root.join("updater.log").to_string_lossy()),
            escaped(&state.root.join("updater.log").to_string_lossy())
        );
        Ok((path, body))
    }
    #[cfg(target_os = "linux")]
    {
        let quote = |p: &Path| -> Result<String> {
            let p = p.to_string_lossy();
            ensure!(
                !p.contains(['\r', '\n']),
                "service paths cannot contain line breaks"
            );
            Ok(format!(
                "\"{}\"",
                p.replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('%', "%%")
            ))
        };
        let path = dirs::home_dir()
            .context("home not found")?
            .join(".config/systemd/user/silicon-apps.service");
        Ok((
            path,
            format!(
                "[Unit]\nDescription=Silicon Apps automatic updater\nAfter=network-online.target\n\n[Service]\nType=simple\nExecStart={} --home {} daemon run\nRestart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n",
                quote(executable)?,
                quote(&state.home)?
            ),
        ))
    }
    #[cfg(windows)]
    {
        Ok((
            state.root.join("updater-task.xml"),
            windows_service_document(state, executable),
        ))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (state, executable);
        anyhow::bail!(
            "This platform has no supported service manager; run `silicon-apps daemon run` under your session manager."
        )
    }
}
pub fn install_service(state: &LocalState, executable: &Path) -> Result<Value> {
    state.initialize()?;
    clear_stop_request(state)?;
    let executable = preferred_executable(state, executable)?;
    let (path, body) = service_definition(state, &executable)?;
    #[cfg(not(windows))]
    state::atomic_write(&path, body.as_bytes())?;
    #[cfg(windows)]
    {
        let mut bytes = vec![0xff, 0xfe];
        for unit in body.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        state::atomic_write(&path, &bytes)?;
    }
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("id").arg("-u").output()?;
        let uid = String::from_utf8(output.stdout)?.trim().to_owned();
        let _ = std::process::Command::new("launchctl")
            .arg("enable")
            .arg(format!("gui/{uid}/com.teamofsilicons.apps"))
            .status();
        let status = std::process::Command::new("launchctl")
            .arg("bootstrap")
            .arg(format!("gui/{uid}"))
            .arg(&path)
            .status()?;
        ensure!(
            status.success(),
            "launchctl could not load {}; inspect it and run launchctl bootstrap manually",
            path.display()
        );
    }
    #[cfg(target_os = "linux")]
    {
        ensure!(
            std::process::Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .status()?
                .success(),
            "systemd user daemon-reload failed"
        );
        ensure!(
            std::process::Command::new("systemctl")
                .args(["--user", "enable", "--now", "silicon-apps.service"])
                .status()?
                .success(),
            "systemd user service activation failed"
        );
    }
    #[cfg(windows)]
    {
        ensure!(
            std::process::Command::new("schtasks.exe")
                .args(["/Create", "/TN", "SiliconAppsUpdater", "/XML"])
                .arg(&path)
                .arg("/F")
                .status()?
                .success(),
            "Windows could not register the Apps updater task"
        );
        ensure!(
            std::process::Command::new("schtasks.exe")
                .args(["/Run", "/TN", "SiliconAppsUpdater"])
                .status()?
                .success(),
            "Windows could not start the Apps updater task"
        );
    }
    state::atomic_json(&state.root.join("service.json"), &json!({"path":path}))?;
    Ok(json!({"status":"installed","service_file":path}))
}

/// A freshly installed CLI has already started its updater. Let that first check
/// finish before replacing startup registration, without interrupting an install.
pub async fn reinstall_service(state: &LocalState, executable: &Path) -> Result<Value> {
    stop(state).await?;
    wait_until_stopped(state, Duration::from_secs(60)).await?;
    remove_service(state).await?;
    install_service(state, executable)
}

async fn wait_until_stopped(state: &LocalState, timeout: Duration) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    while status(state)?["running"] == true {
        state::atomic_write(&state.root.join("daemon-stop"), b"stop")?;
        ensure!(
            tokio::time::Instant::now() < deadline,
            "updater is still finishing its current operation; retry silicon-apps daemon install after it finishes"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

fn clear_stop_request(state: &LocalState) -> Result<()> {
    match fs::remove_file(state.root.join("daemon-stop")) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(any(windows, test))]
fn windows_service_document(state: &LocalState, executable: &Path) -> String {
    let escaped = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let current = state.root.join("bin/silicon-apps.cmd");
    let shim = if current.is_file() {
        current
    } else {
        state.root.join("bin/apps.cmd")
    };
    let launcher = if shim.is_file() {
        shim
    } else {
        executable.to_owned()
    };
    let shell = std::path::PathBuf::from(
        std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()),
    )
    .join("System32")
    .join("cmd.exe");
    let arguments = format!(
        "/D /S /C \"\"{}\" --home \"{}\" daemon run --detached\"",
        state::windows_shell_path(&launcher),
        state::windows_shell_path(&state.home)
    );
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?><Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\"><Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers><Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><ExecutionTimeLimit>PT0S</ExecutionTimeLimit><StartWhenAvailable>true</StartWhenAvailable></Settings><Actions><Exec><Command>{}</Command><Arguments>{}</Arguments></Exec></Actions></Task>",
        escaped(&shell.to_string_lossy()),
        escaped(&arguments)
    )
}

#[cfg(target_os = "macos")]
fn launchd_label() -> Result<String> {
    let output = std::process::Command::new("id").arg("-u").output()?;
    ensure!(
        output.status.success(),
        "could not determine current user for launchd"
    );
    Ok(format!(
        "gui/{}/com.teamofsilicons.apps",
        String::from_utf8(output.stdout)?.trim()
    ))
}

fn activate_registered_service() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let label = launchd_label()?;
        ensure!(
            std::process::Command::new("launchctl")
                .arg("enable")
                .arg(&label)
                .status()?
                .success(),
            "launchctl enable failed"
        );
        ensure!(
            std::process::Command::new("launchctl")
                .arg("kickstart")
                .arg(&label)
                .status()?
                .success(),
            "launchctl kickstart failed; run silicon-apps daemon remove then install to repair its definition"
        );
    }
    #[cfg(target_os = "linux")]
    ensure!(
        std::process::Command::new("systemctl")
            .args(["--user", "start", "silicon-apps.service"])
            .status()?
            .success(),
        "could not start Apps systemd user service"
    );
    #[cfg(windows)]
    ensure!(
        std::process::Command::new("schtasks.exe")
            .args(["/Run", "/TN", "SiliconAppsUpdater"])
            .status()?
            .success(),
        "could not start Apps scheduled task"
    );
    Ok(())
}

pub async fn remove_service(state: &LocalState) -> Result<Value> {
    let receipt = stop(state).await?;
    ensure!(
        status(state)?["running"] != true,
        "updater is finishing its current install. Stop is requested; retry daemon remove after it finishes: {receipt}"
    );
    let marker: Value = state::read_json(&state.root.join("service.json"))?;
    if marker.is_null() {
        return Ok(json!({"status":"not_installed"}));
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("launchctl")
            .arg("bootout")
            .arg(launchd_label()?)
            .status()?;
    }
    #[cfg(target_os = "linux")]
    ensure!(
        std::process::Command::new("systemctl")
            .args(["--user", "disable", "--now", "silicon-apps.service"])
            .status()?
            .success(),
        "could not disable Apps service"
    );
    #[cfg(windows)]
    ensure!(
        std::process::Command::new("schtasks.exe")
            .args(["/Delete", "/TN", "SiliconAppsUpdater", "/F"])
            .status()?
            .success(),
        "could not remove Apps scheduled task"
    );
    if let Some(path) = marker["path"].as_str()
        && Path::new(path).exists()
    {
        fs::remove_file(path)?;
    }
    fs::remove_file(state.root.join("service.json"))?;
    Ok(json!({"status":"removed"}))
}

/// Windows does not permit replacing a running executable. The updater runs from its own
/// immutable copy so it can replace the user-facing `apps` package like any other package.
pub fn runtime_executable(state: &LocalState, executable: &Path) -> Result<std::path::PathBuf> {
    #[cfg(windows)]
    {
        let directory = state
            .root
            .join("runtime")
            .join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&directory)?;
        let copy = directory.join("apps.exe");
        fs::copy(executable, &copy)?;
        Ok(copy)
    }
    #[cfg(not(windows))]
    {
        let _ = state;
        Ok(executable.to_owned())
    }
}

fn preferred_executable(state: &LocalState, fallback: &Path) -> Result<std::path::PathBuf> {
    let root = state.root.join("installed").join(crate::APP_ID);
    if root.is_dir()
        && let Some(manifest) = crate::package::validate_directory(&root).manifest
        && let Some(target) = manifest.targets.get(crate::package::current_target()?)
    {
        let executable = root.join(&target.binary);
        if executable.is_file() {
            return Ok(executable);
        }
    }
    Ok(fallback.to_owned())
}

/// Return a detached helper receipt only when Windows currently has this app's binary open.
/// The normal public install command runs from a separate copy, with the same explicit options.
pub fn defer_self_install(
    state: &LocalState,
    config: &Config,
    spec: &InstallSpec,
    allow_switch: bool,
) -> Result<Option<Value>> {
    defer_self_install_archive(state, config, spec, allow_switch, None)
}
pub fn defer_self_install_archive(
    state: &LocalState,
    config: &Config,
    spec: &InstallSpec,
    allow_switch: bool,
    archive: Option<(&Path, &str)>,
) -> Result<Option<Value>> {
    #[cfg(windows)]
    {
        let executable = std::env::current_exe()?;
        if spec.app_id != crate::APP_ID
            || !executable.starts_with(state.root.join("installed").join(crate::APP_ID))
        {
            return Ok(None);
        }
        state.initialize()?;
        let helper = runtime_executable(state, &executable)?;
        let log = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(state.root.join("self-update.log"))?;
        let mut command = std::process::Command::new(helper);
        command
            .arg("--home")
            .arg(&state.home)
            .arg("--apps-backend-url")
            .arg(&config.server)
            .arg("--accounts-backend-url")
            .arg(&config.accounts_url)
            .arg("install")
            .arg(spec.to_string());
        if allow_switch {
            command.arg("--yes");
        }
        if let Some((path, digest)) = archive {
            command
                .arg("--archive")
                .arg(path)
                .arg("--sha256")
                .arg(digest);
        }
        command
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        detach_process(&mut command);
        command.spawn()?;
        Ok(Some(
            json!({"status":"scheduled","message":"Apps self-update is continuing in a separate helper after this process exits. Inspect `silicon-apps installed` and the self-update log for its result.","log":state.root.join("self-update.log")}),
        ))
    }
    #[cfg(not(windows))]
    {
        let _ = (state, config, spec, allow_switch, archive);
        Ok(None)
    }
}

fn detach_process(command: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x00000208);
    }
}

/// Windows needs a separate process to remove the executable currently running the CLI.
pub fn defer_self_uninstall(state: &LocalState, config: &Config) -> Result<Option<Value>> {
    #[cfg(windows)]
    {
        let executable = std::env::current_exe()?;
        if !executable.starts_with(state.root.join("installed").join(crate::APP_ID)) {
            return Ok(None);
        }
        let helper = runtime_executable(state, &executable)?;
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(state.root.join("self-update.log"))?;
        let mut command = std::process::Command::new(helper);
        command
            .arg("--home")
            .arg(&state.home)
            .arg("--apps-backend-url")
            .arg(&config.server)
            .arg("--accounts-backend-url")
            .arg(&config.accounts_url)
            .args(["uninstall", crate::APP_ID])
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        detach_process(&mut command);
        command.spawn()?;
        Ok(Some(
            json!({"status":"scheduled","message":"Apps is being removed by a helper after this process exits. Its updater service is stopped and removed first.","log":state.root.join("self-update.log")}),
        ))
    }
    #[cfg(not(windows))]
    {
        let _ = (state, config);
        Ok(None)
    }
}

/// Does nothing. Silicon Apps records no telemetry; this stays so code written
/// against earlier releases still compiles.
#[deprecated(
    since = "0.3.0",
    note = "Silicon Apps records no telemetry; this does nothing and can be removed."
)]
pub fn telemetry(
    _state: &LocalState,
    _config: &Config,
    _event: &str,
    _step: &str,
    _progress: f64,
    _context: Value,
) {
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failing_release_waits_longer_each_time_and_a_new_one_does_not() {
        let mut failure = Failure::after(None, "r1", 1_000, 0.5);
        assert_eq!((failure.failures, failure.retry_at), (1, 1_120));
        assert!(failure.waits("r1", 1_119));
        assert!(!failure.waits("r1", 1_120));
        assert!(!failure.waits("r2", 1_001));
        let mut waits = vec![];
        for _ in 0..12 {
            failure = Failure::after(Some(&failure), "r1", 0, 0.5);
            waits.push(failure.retry_at);
        }
        assert_eq!(&waits[..8], [240, 480, 960, 1920, 3840, 7680, 15360, 21600]);
        assert_eq!(waits[11], 21600);
        assert_eq!(Failure::after(Some(&failure), "r2", 0, 0.5).failures, 1);
        // The clock was set back by a day.
        assert!(!failure.waits("r1", -86_400));
    }

    /// What a small stand-in for the server was asked.
    #[derive(Default)]
    struct Asked {
        updates: Vec<Value>,
        resolves: Vec<String>,
    }
    type Seen = std::sync::Arc<std::sync::Mutex<Asked>>;
    /// Every app has release `r1`, except the apps in `newer`, which have `r2`.
    /// Nothing can be installed: the releases are not signed.
    async fn stand_in(batch: bool, newer: &'static [&'static str]) -> (Client, Seen) {
        use axum::{Json, Router, extract::Path, routing};
        let seen = Seen::default();
        let release = |app: &str| if newer.contains(&app) { "r2" } else { "r1" };
        let (asked, resolved) = (seen.clone(), seen.clone());
        let mut app = Router::new().route(
            "/v1/apps/{app}/resolve",
            routing::get(move |Path(app): Path<String>| {
                resolved.lock().unwrap().resolves.push(app.clone());
                let id = release(&app);
                async move {
                    Json(json!({"app_id":app,"release":{"id":id,"app_id":app,"channel":"production","version":"2.0.0"},
                        "package":{"id":"p","target":"linux-x86_64","sha256":"0","size":1,"command":app},"download_path":"/package"}))
                }
            }),
        );
        if batch {
            app = app.route(
                "/v1/updates",
                routing::post(move |Json(body): Json<Value>| {
                    asked.lock().unwrap().updates.push(body.clone());
                    async move {
                        let mut changed = vec![];
                        let mut unavailable = vec![];
                        for item in body["items"].as_array().unwrap() {
                            let app = item["app_id"].as_str().unwrap();
                            if app == "hidden" {
                                unavailable.push(json!({"app_id":app,"channel":item["channel"],"target":item["target"],
                                    "error":{"status":404,"code":"not_found","message":"Not found."}}));
                            } else if item["release_id"] != release(app) {
                                changed.push(json!({"app_id":app,"channel":item["channel"],"target":item["target"],
                                    "release_id":release(app),"version":"2.0.0"}));
                            }
                        }
                        Json(json!({"changed":changed,"unavailable":unavailable}))
                    }
                }),
            );
        }
        // The server's answer to a call that it does not know.
        let app = app.fallback(|| async {
            let error = json!({"code":"not_found","message":"The requested app or resource is unavailable."});
            (axum::http::StatusCode::NOT_FOUND, Json(json!({"error":error})))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (
            Client::new(&format!("http://{address}"), None).unwrap(),
            seen,
        )
    }
    fn installed(state: &LocalState, client: &Client, apps: &[String]) {
        let server = auth::service_scope(client.base_url()).unwrap();
        let all: serde_json::Map<String, Value> = apps
            .iter()
            .map(|app| {
                (app.clone(), json!({"app_id":app,"channel":"production","version":"1.0.0","target":"linux-x86_64","command":app,
                    "release_id":"r1","package_id":"p","sha256":"0","installed_at":"2026-01-01T00:00:00Z","server":server}))
            })
            .collect();
        state::atomic_json(&state.root.join("installed.json"), &all).unwrap();
    }
    fn statuses(result: &Value) -> Vec<&str> {
        let items = result["items"].as_array().unwrap();
        items
            .iter()
            .map(|i| i["status"].as_str().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn many_installed_apps_are_one_question() {
        let (client, seen) = stand_in(true, &[]).await;
        let home = tempfile::tempdir().unwrap();
        let state = LocalState::new(home.path()).unwrap();
        let mut apps: Vec<String> = (0..100).map(|n| format!("app-{n}")).collect();
        apps.push("hidden".into());
        installed(&state, &client, &apps);
        let result = check(&client, &state, &Config::default(), None, true)
            .await
            .unwrap();
        let seen = seen.lock().unwrap();
        // 101 apps: two questions of at most 100, and no app asked for alone.
        assert_eq!(seen.updates.len(), 2);
        assert!(seen.resolves.is_empty());
        let statuses = statuses(&result);
        assert_eq!(statuses.iter().filter(|s| **s == "current").count(), 100);
        assert_eq!(statuses.iter().filter(|s| **s == "failed").count(), 1);
        assert!(!failures_file(&state).exists());
    }
    #[tokio::test]
    async fn an_older_server_is_asked_app_by_app() {
        let (client, seen) = stand_in(false, &[]).await;
        let home = tempfile::tempdir().unwrap();
        let state = LocalState::new(home.path()).unwrap();
        installed(&state, &client, &["one".into(), "two".into()]);
        let result = check(&client, &state, &Config::default(), None, true)
            .await
            .unwrap();
        assert_eq!(statuses(&result), ["current", "current"]);
        assert_eq!(seen.lock().unwrap().resolves, ["one", "two"]);
    }
    #[tokio::test]
    async fn a_failed_update_waits_but_a_person_can_try_again() {
        for batch in [true, false] {
            let (client, seen) = stand_in(batch, &["broken"]).await;
            let home = tempfile::tempdir().unwrap();
            let state = LocalState::new(home.path()).unwrap();
            installed(&state, &client, &["broken".into(), "fine".into()]);
            let config = Config::default();
            let run = |automatic| check(&client, &state, &config, None, automatic);
            assert_eq!(statuses(&run(true).await.unwrap()), ["failed", "current"]);
            let saved: BTreeMap<String, Failure> =
                state::read_json(&failures_file(&state)).unwrap();
            assert_eq!((saved.len(), saved["broken"].failures), (1, 1));
            let tries = |app: &str| {
                let seen = seen.lock().unwrap();
                seen.resolves.iter().filter(|a| *a == app).count()
            };
            let before = tries("broken");
            let waiting = run(true).await.unwrap();
            assert_eq!(statuses(&waiting), ["waiting", "current"]);
            assert_eq!(waiting["items"][0]["failures"], 1);
            // With the new question not even the release is read again.
            assert_eq!(tries("broken") - before, usize::from(!batch));
            assert_eq!(statuses(&run(false).await.unwrap()), ["failed", "current"]);
            let saved: BTreeMap<String, Failure> =
                state::read_json(&failures_file(&state)).unwrap();
            assert_eq!(saved["broken"].failures, 2);
        }
    }
    #[test]
    fn pauses_are_spread_and_stay_within_a_fifth() {
        assert_eq!(spread(60, 0.0).as_secs(), 48);
        assert_eq!(spread(60, 1.0).as_secs(), 72);
        assert_eq!(longer(60, 0, LONGEST_CHECK_SECONDS), 60);
        assert_eq!(longer(60, 3, LONGEST_CHECK_SECONDS), 480);
        assert_eq!(longer(60, u32::MAX, LONGEST_CHECK_SECONDS), 600);
        // A longer interval that somebody set is never shortened.
        assert_eq!(longer(3600, 5, LONGEST_CHECK_SECONDS), 3600);
    }
    #[tokio::test]
    async fn supervisor_restart_cannot_clear_a_stop_request() {
        let home = tempfile::tempdir().unwrap();
        let state = LocalState::new(home.path()).unwrap();
        state.initialize().unwrap();
        state::atomic_write(&state.root.join("daemon-stop"), b"stop").unwrap();
        for _ in 0..3 {
            let result = tokio::time::timeout(Duration::from_secs(1), run(&state, false))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result["status"], "stopped");
            assert!(state.root.join("daemon-stop").exists());
            assert_eq!(status(&state).unwrap()["running"], false);
        }
        clear_stop_request(&state).unwrap();
        assert!(!state.root.join("daemon-stop").exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn launchd_restarts_failures_but_respects_a_successful_stop() {
        let home = tempfile::tempdir().unwrap();
        let state = LocalState::new(home.path()).unwrap();
        let (_, body) = service_definition(&state, Path::new("/bin/silicon-apps")).unwrap();
        assert!(body.contains("<key>SuccessfulExit</key><false/>"));
        assert!(!body.contains("<key>KeepAlive</key><true/>"));
    }

    #[tokio::test]
    async fn service_registration_waits_past_the_original_three_second_stop_window() {
        let home = tempfile::tempdir().unwrap();
        let state = LocalState::new(home.path()).unwrap();
        let lock = state.lock("daemon").unwrap();
        let worker = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(3200)).await;
            drop(lock);
        });
        wait_until_stopped(&state, Duration::from_secs(5))
            .await
            .unwrap();
        worker.await.unwrap();
        assert_eq!(status(&state).unwrap()["running"], false);
    }

    #[tokio::test]
    async fn busy_updater_is_not_interrupted_when_registration_times_out() {
        let home = tempfile::tempdir().unwrap();
        let state = LocalState::new(home.path()).unwrap();
        let _lock = state.lock("daemon").unwrap();
        assert!(
            wait_until_stopped(&state, Duration::from_millis(20))
                .await
                .is_err()
        );
        assert_eq!(status(&state).unwrap()["running"], true);
    }

    #[test]
    fn windows_startup_uses_renamed_command() {
        let home = tempfile::tempdir().unwrap();
        let state = LocalState::new(home.path()).unwrap();
        state.initialize().unwrap();
        fs::write(state.root.join("bin/silicon-apps.cmd"), "current command").unwrap();
        let body = windows_service_document(&state, Path::new("runtime/old/apps.exe"));
        assert!(body.contains("silicon-apps.cmd"));
        assert!(!body.contains("runtime/old"));
    }

    #[test]
    fn windows_startup_follows_current_command_instead_of_frozen_runtime() {
        let home = tempfile::tempdir().unwrap();
        let state = LocalState::new(home.path()).unwrap();
        state.initialize().unwrap();
        fs::write(state.root.join("bin/apps.cmd"), "current command").unwrap();
        let body = windows_service_document(&state, Path::new("runtime/old/apps.exe"));
        assert!(body.contains("bin/apps.cmd") || body.contains(r"bin\apps.cmd"));
        assert!(body.contains("daemon run --detached"));
        assert!(!body.contains("runtime/old"));
    }
}
