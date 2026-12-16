//! An Apps listing can supply only HTTPS connection metadata. The executable
//! is always a separately verified production release of Silicon MCP. Each app
//! gets its own registry so a changed endpoint cannot inherit credentials.
use crate::{
    Client, Config, LocalState, auth,
    install::{self, InstallOutcome, InstallSpec, Installed, command_filename, remove_command},
    package::{self, McpEndpoint, McpListing},
    state,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const RUNTIME: &str = "silicon-mcp";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Binding {
    pub endpoint: McpEndpoint,
    pub profile: uuid::Uuid,
    pub launcher: PathBuf,
}

fn executable(command: &str) -> String {
    format!("{command}{}", env::consts::EXE_SUFFIX)
}

fn profile(state: &LocalState, binding: &Binding) -> PathBuf {
    state.root.join("mcp").join(binding.profile.to_string())
}

fn bin_path(state: &LocalState, item: &Installed) -> PathBuf {
    state.root.join("bin").join(command_filename(&item.command))
}

fn runtime_path(state: &LocalState, runtime: &Installed, server: &str) -> Result<PathBuf> {
    ensure!(
        runtime.app_id == RUNTIME
            && runtime.server == server
            && runtime.channel == "production"
            && runtime.signature_key_id.is_some()
            && runtime.mcp.is_none()
            && runtime.command == RUNTIME,
        "A signed production silicon-mcp from {server} is required."
    );
    let root = state.root.join("installed").join(RUNTIME);
    let report = package::validate_directory(&root);
    ensure!(
        report.valid,
        "Reinstall silicon-mcp to repair its package: {}",
        report.errors.join(", ")
    );
    let manifest = report
        .manifest
        .context("Reinstall silicon-mcp to repair its manifest")?;
    // A production promotion can rename the release without repacking
    // the original development archive. Its version may therefore differ.
    ensure!(
        manifest.app_id == RUNTIME && manifest.command == RUNTIME,
        "Invalid silicon-mcp manifest"
    );
    let target = manifest
        .targets
        .get(package::current_target()?)
        .context("Missing silicon-mcp target")?;
    let binary = root.join(&target.binary);
    ensure!(
        binary.is_file() && binary.file_name() == Some(executable(RUNTIME).as_ref()),
        "Invalid silicon-mcp executable"
    );
    Ok(binary)
}

// This is also an ordinary Apps install, so the one existing updater follows
// the runtime's production channel, including withdrawals and key rotation.
pub(crate) async fn ensure_runtime(
    client: &Client,
    state: &LocalState,
    config: &Config,
) -> Result<Installed> {
    let spec = RUNTIME.parse::<InstallSpec>()?;
    let latest = client
        .resolve(&spec, package::current_target()?)
        .await
        .context("Cannot resolve the current signed Silicon MCP runtime for this platform")?;
    if let Some(existing) = state.installed()?.get(RUNTIME) {
        ensure!(
            existing.server == auth::service_scope(client.base_url())?
                && existing.channel == "production",
            "An existing silicon-mcp uses a different channel or registry. Explicitly switch it first."
        );
        if existing.release_id == latest.release.id
            && existing.sha256 == latest.package.sha256
            && existing.signature_key_id.is_some()
            && runtime_path(state, existing, &existing.server).is_ok()
        {
            return Ok(existing.clone());
        }
    }
    Ok(install::install(client, state, config, &spec, false)
        .await?
        .installed)
}

// Never resolve the manager or an alias through an inherited PATH. Exclude
// the Apps bin directory from the manager's collision check: we separately
// reserve all its other entries, and our own launcher occupies the alias.
fn managed(state: &LocalState, home: &Path, exe: &Path) -> Result<Command> {
    let mut c = Command::new(exe);
    let own = state.root.join("bin");
    let paths = env::var_os("PATH").unwrap_or_default();
    let filtered =
        env::split_paths(&paths).filter(|p| p.canonicalize().unwrap_or_else(|_| p.clone()) != own);
    c.current_dir(home)
        .env("SILICON_MCP_HOME", home)
        .env("SILICON_MCP_BIN", home.join("bin"))
        .env("PATH", env::join_paths(filtered)?);
    for name in [
        "APPS_TOKEN",
        "SILICON_MCP_MANIFEST",
        "SILICON_MCP_ENDPOINT",
        "SILICON_MCP_COMMANDS",
    ] {
        c.env_remove(name);
    }
    Ok(c)
}

fn checked(c: &mut Command) -> Result<Vec<u8>> {
    let output = c
        .stdin(Stdio::null())
        .output()
        .context("Could not start Silicon MCP")?;
    ensure!(
        output.status.success(),
        "Silicon MCP failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

fn prepare(
    state: &LocalState,
    home: &Path,
    exe: &Path,
    spec: &InstallSpec,
    listing: &McpListing,
    old: Option<&Installed>,
) -> Result<String> {
    let file = home.join("server.json");
    state::atomic_json(
        &file,
        &json!({"mcpServers":{(spec.app_id.clone()):{"url":listing.endpoint.url}}}),
    )?;
    let mut setup = managed(state, home, exe)?;
    setup
        .arg("install")
        .arg(&file)
        .args(["--tools-only", "--no-mount"]);
    for entry in fs::read_dir(state.root.join("bin"))? {
        let path = entry?.path();
        if old.is_some_and(|item| bin_path(state, item) == path) {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            setup.arg("--reserve").arg(name);
            if cfg!(windows)
                && let Some(stem) = path.file_stem()
            {
                setup.arg("--reserve").arg(stem);
            }
        }
    }
    checked(&mut setup)?;
    let entries: Vec<Value> = serde_json::from_slice(&checked(
        managed(state, home, exe)?.args(["installed", "--json"]),
    )?)?;
    let row = entries
        .iter()
        .find(|row| row["server"] == spec.app_id)
        .context("Silicon MCP did not register the requested server")?;
    let command = row["command"]
        .as_str()
        .context("No MCP command was assigned")?;
    ensure!(
        !command.is_empty()
            && command.len() <= 128
            && command
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
            && !matches!(command, RUNTIME | crate::APP_ID),
        "Unsafe command returned by Silicon MCP"
    );
    Ok(command.to_owned())
}

fn launcher(state: &LocalState, item: &Installed) -> Result<String> {
    let b = item.mcp.as_ref().context("Missing MCP binding")?;
    ensure!(
        package::valid_existing_app_id(&item.app_id),
        "Invalid app ID"
    );
    #[cfg(windows)]
    {
        let cli = state::windows_shell_path(&b.launcher);
        let home = state::windows_shell_path(&state.home);
        ensure!(
            ![&cli, &home]
                .iter()
                .any(|s| s.contains(['\r', '\n', '"', '%'])),
            "Unsafe command path"
        );
        Ok(format!(
            "@echo off\r\nsetlocal DisableDelayedExpansion\r\n\"{cli}\" __mcp \"{home}\" {} %*\r\n",
            item.app_id
        ))
    }
    #[cfg(not(windows))]
    {
        let quote = |p: &Path| -> Result<String> {
            Ok(format!(
                "'{}'",
                p.to_str()
                    .context("Non-UTF8 launcher path")?
                    .replace('\'', "'\\''")
            ))
        };
        Ok(format!(
            "#!/bin/sh\nexec {} __mcp {} {} \"$@\"\n",
            quote(&b.launcher)?,
            quote(&state.home)?,
            item.app_id
        ))
    }
}

pub(crate) fn write_launcher(state: &LocalState, item: &Installed) -> Result<()> {
    use std::io::Write;
    let path = bin_path(state, item);
    let mut temp = tempfile::NamedTempFile::new_in(state.root.join("bin"))?;
    temp.write_all(launcher(state, item)?.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    temp.persist(path)?;
    Ok(())
}

pub(crate) fn check_owner(state: &LocalState, item: &Installed) -> Result<()> {
    let path = bin_path(state, item);
    if path.try_exists()? || path.is_symlink() {
        ensure!(
            !path.is_symlink() && fs::read(&path)? == launcher(state, item)?.as_bytes(),
            "{} has been replaced outside Silicon Apps. Preserving it.",
            path.display()
        );
    }
    Ok(())
}

pub(crate) async fn install_command(
    client: &Client,
    state: &LocalState,
    config: &Config,
    spec: &InstallSpec,
    allow_switch: bool,
    listing: McpListing,
    launcher: &Path,
) -> Result<InstallOutcome> {
    listing.endpoint.validate()?;
    ensure!(
        package::valid_existing_app_id(&spec.app_id) && !listing.id.is_empty(),
        "Invalid MCP listing"
    );
    let server = auth::service_scope(client.base_url())?;
    let engine = ensure_runtime(client, state, config).await?;
    let _lock = state.lock("install")?;
    let mut items = state.installed()?;
    let runtime = items.get(RUNTIME).context("Missing Silicon MCP runtime")?;
    ensure!(
        runtime.release_id == engine.release_id,
        "Runtime changed during installation. Retry."
    );
    let exe = runtime_path(state, runtime, &server)?;
    let old = items.get(&spec.app_id).cloned();
    if let Some(o) = &old {
        ensure!(
            allow_switch || (o.server == server && o.channel == spec.channel),
            "Confirm the release channel and registry switch first."
        );
        if let Some(b) = &o.mcp {
            check_owner(state, o)?;
            if o.server == server && b.endpoint == listing.endpoint && o.release_id == listing.id {
                let mut item = o.clone();
                item.mcp.as_mut().unwrap().launcher = launcher.to_owned();
                write_launcher(state, &item)?;
                items.insert(spec.app_id.clone(), item.clone());
                state.save_installed(&items)?;
                return Ok(outcome(state, item, &engine, None));
            }
        }
    }
    let binding = Binding {
        endpoint: listing.endpoint.clone(),
        profile: uuid::Uuid::new_v4(),
        launcher: launcher.to_owned(),
    };
    let home = profile(state, &binding);
    fs::create_dir_all(home.parent().unwrap())?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&home)?;
    let result = (|| -> Result<Installed> {
        let command = prepare(state, &home, &exe, spec, &listing, old.as_ref())?;
        state::atomic_write(&home.join("runtime.sha256"), engine.sha256.as_bytes())?;
        let item = Installed {
            app_id: spec.app_id.clone(),
            channel: spec.channel.clone(),
            version: "mcp".into(),
            command,
            target: package::current_target()?.into(),
            release_id: listing.id.clone(),
            package_id: "mcp".into(),
            sha256: package::sha256(&serde_json::to_vec(&listing.endpoint)?),
            installed_at: chrono::Utc::now().to_rfc3339(),
            server,
            mcp: Some(binding),
            signature_key_id: None,
            author_key_id: None,
            signed_by: None,
            install_script: None,
        };
        let path = bin_path(state, &item);
        ensure!(
            items
                .values()
                .all(|i| i.app_id == item.app_id || i.command != item.command),
            "Command belongs to another app"
        );
        let replace = old.as_ref().is_some_and(|o| bin_path(state, o) == path);
        ensure!(
            replace || fs::symlink_metadata(&path).is_err(),
            "{} already exists",
            path.display()
        );
        let previous = state
            .root
            .join("bin")
            .join(format!(".backup-{}", uuid::Uuid::new_v4()));
        if replace && fs::symlink_metadata(&path).is_ok() {
            fs::rename(&path, &previous)?;
        }
        items.insert(item.app_id.clone(), item.clone());
        if let Err(e) = write_launcher(state, &item).and_then(|_| state.save_installed(&items)) {
            let _ = remove_command(&path);
            if fs::symlink_metadata(&previous).is_ok() {
                fs::rename(previous, path)?;
            }
            return Err(e);
        }
        let _ = remove_command(&previous);
        Ok(item)
    })();
    let item = match result {
        Ok(item) => item,
        Err(e) => {
            let _ = fs::remove_dir_all(&home);
            return Err(e);
        }
    };
    if let Some(o) = &old {
        if o.command != item.command {
            remove_command(&bin_path(state, o))?;
        }
        if o.mcp.is_some() {
            retire(state, o)?;
        } else {
            let dir = state.root.join("installed").join(&o.app_id);
            if dir.is_dir() {
                fs::remove_dir_all(dir)?;
            }
        }
    }
    let count = install::count_mcp_install(client, state, &item).await;
    Ok(outcome(state, item, &engine, Some(count)))
}

fn outcome(
    state: &LocalState,
    item: Installed,
    runtime: &Installed,
    count: Option<Result<()>>,
) -> InstallOutcome {
    let binding = item.mcp.as_ref().unwrap();
    let auth = if binding.endpoint.oauth {
        format!(
            "Sign in with `silicon-apps mcp-auth {} login` first. ",
            item.app_id
        )
    } else {
        String::new()
    };
    InstallOutcome {
        message: format!(
            "Installed {} via Silicon MCP {} ({}). {auth}Run `{} --help`. Command directory: {}",
            item.app_id,
            runtime.version,
            binding.endpoint.url,
            item.command,
            state.root.join("bin").display()
        ),
        installed: item,
        count_recorded: count.as_ref().is_some_and(Result::is_ok),
        notice: None,
        warning: count
            .and_then(Result::err)
            .map(|e| format!("Could not record the install: {e:#}")),
    }
}

fn manager(home: &Path) -> PathBuf {
    home.join("bin").join(executable(RUNTIME))
}

pub(crate) fn retire(state: &LocalState, item: &Installed) -> Result<()> {
    let binding = item.mcp.as_ref().context("Missing MCP binding")?;
    let home = profile(state, binding);
    if home.exists() {
        let guard = profile_lock(&home)?;
        checked(managed(state, &home, &manager(&home))?.args(["uninstall", &item.app_id]))?;
        drop(guard);
        fs::remove_dir_all(&home)?;
    }
    Ok(())
}

fn profile_lock(home: &Path) -> Result<fs::File> {
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join("dispatch.lock"))?;
    lock.lock()?;
    Ok(lock)
}

pub(crate) fn remove(
    state: &LocalState,
    item: &Installed,
    items: &BTreeMap<String, Installed>,
) -> Result<()> {
    check_owner(state, item)?;
    retire(state, item)?;
    remove_command(&bin_path(state, item))?;
    state.save_installed(items)
}

// Refresh private worker images on demand. Windows locks a running .exe, so
// stop just this profile before swapping images. Never copy credentials.
fn refresh(state: &LocalState, item: &Installed, home: &Path, runtime: &Installed) -> Result<()> {
    let stamp = home.join("runtime.sha256");
    let engine = runtime_path(state, runtime, &item.server)?;
    let exe = manager(home);
    // This digest identifies the signed archive selected by Apps. Avoid
    // reading two entire executables on every invocation.
    if exe.is_file() && fs::read_to_string(&stamp).ok().as_ref() == Some(&runtime.sha256) {
        return Ok(());
    }
    if exe.exists() {
        checked(managed(state, home, &exe)?.args(["unmount", &item.app_id]))?;
    }
    let copy = tempfile::NamedTempFile::new_in(home.join("bin"))?;
    fs::copy(engine, copy.path())?;
    copy.persist(&exe)?;
    state::atomic_write(&stamp, runtime.sha256.as_bytes())
}

/// Pass all user arguments and stdin through without interpreting CLI flags.
pub fn dispatch(
    state: &LocalState,
    id: &str,
    args: &[OsString],
    auth_action: Option<&str>,
) -> Result<i32> {
    // Concurrent commands can share the install snapshot. Serialize only
    // the first mount or engine swap in this one app's profile.
    let snapshot = fs::File::open(state.root.join("locks/install"))?;
    snapshot.lock_shared()?;
    let installed = state.installed()?;
    let item = installed
        .get(id)
        .context("This command has been uninstalled")?;
    let binding = item
        .mcp
        .as_ref()
        .context("This app is installed as a CLI")?;
    let runtime = installed.get(RUNTIME).context("Missing silicon-mcp")?;
    let home = profile(state, binding);
    let guard = profile_lock(&home)?;
    refresh(state, item, &home, runtime)?;
    drop(snapshot);
    let exe = manager(&home);
    let mut cmd = if let Some(action) = auth_action {
        ensure!(
            matches!(action, "login" | "status" | "logout" | "token" | "revoke"),
            "Unknown MCP auth action"
        );
        let mut c = managed(state, &home, &exe)?;
        c.args(["auth", action, id]);
        c
    } else {
        let alias = home.join("bin").join(executable(&item.command));
        if !alias.is_file() {
            checked(managed(state, &home, &exe)?.args(["mount", id])).with_context(|| {
                format!(
                    "Could not connect to {}. If it requires sign-in run silicon-apps mcp-auth {id} login",
                    binding.endpoint.url
                )
            })?;
        }
        managed(state, &home, &alias)?
    };
    drop(guard);
    cmd.args(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec().into())
    }
    #[cfg(not(unix))]
    {
        Ok(cmd.status()?.code().unwrap_or(1))
    }
}
