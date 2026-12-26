//! Exercise the real CLI, signed archives, API, updater and PATH launcher. The
//! offline test substitutes only the runtime protocol and the isolated runner.
use super::*;
use silicon_apps_client::package::{self, REQUIRED_RELEASE_TARGETS};
use std::path::PathBuf;

struct Fixture {
    work: tempfile::TempDir,
    server: String,
}

impl Fixture {
    fn cli(&self, reviewer: bool) -> Command {
        let token = if reviewer {
            "dev:bob:c:bob"
        } else {
            "dev:alice:c:alice"
        };
        let mut cmd = cli(
            &self.work.path().join("home with spaces"),
            &self.server,
            token,
        );
        cmd.env("SILICON_APPS_NO_DAEMON", "1");
        cmd
    }

    async fn run(&self, args: &[&str]) -> Value {
        run_ok(&mut self.cli(false), args).await.0
    }

    async fn create(&self, app: &str) {
        self.run(&[
            "create",
            app,
            "--name",
            app,
            "--tagline",
            "Test the command",
            "--description",
            &"d".repeat(210),
        ])
        .await;
        self.run(&[
            "setup",
            app,
            "interface",
            "--api-docs",
            "https://example.org/docs",
        ])
        .await;
    }

    async fn release(&self, name: &str, version: &str, path: &Path) {
        let target = package::current_target().unwrap();
        let p = self
            .run(&[
                "upload",
                "--confirm-platform-checks",
                name,
                "--target",
                target,
                path.to_str().unwrap(),
            ])
            .await;
        let reasons: Vec<_> = REQUIRED_RELEASE_TARGETS
            .iter()
            .filter(|t| **t != target)
            .map(|t| {
                format!(
                    "{t}={}",
                    "Only the host architecture is available in this test. ".repeat(5)
                )
            })
            .collect();
        let mut args = vec![
            "release",
            name,
            "--version",
            version,
            "--package",
            p["id"].as_str().unwrap(),
        ];
        for r in &reasons {
            args.extend(["--unsupported", r.as_str()]);
        }
        let dev = self.run(&args).await;
        self.run(&[
            "promote",
            name,
            dev["id"].as_str().unwrap(),
            "--version",
            version,
        ])
        .await;
    }

    fn archive(&self, name: &str, version: &str) -> PathBuf {
        let src = self.work.path().join(format!("{name}-{version}"));
        fs::create_dir(&src).unwrap();
        let target = package::current_target().unwrap();
        let binary = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        fs::write(src.join("apps.yaml"), format!("app_id: {name}\nversion: {version}\ncommand: {name}\ntargets:\n  {target}:\n    binary: {binary}\n")).unwrap();
        // Produce actual native executables, including on Windows where a
        // script cannot stand in for the .exe started by the MCP manager.
        let result = std::process::Command::new("rustc")
            .args(["--edition=2024", "-Cstrip=symbols"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/runtime_fixture.rs"))
            .env("FIXTURE_NAME", name)
            .env("FIXTURE_VERSION", version)
            .arg("-o")
            .arg(src.join(binary))
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let path = src.with_extension("tgz");
        fs::write(&path, package::pack_directory(&src).unwrap()).unwrap();
        path
    }

    fn bin(&self) -> PathBuf {
        self.work.path().join("home with spaces/.apps/bin")
    }

    async fn invoke(&self, command: &str, args: &[&str]) -> String {
        let path = std::env::join_paths(
            std::iter::once(self.bin())
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        #[cfg(unix)]
        let mut program = Command::new(command);
        #[cfg(windows)]
        let mut program = {
            let mut cmd = Command::new("cmd.exe");
            cmd.args(["/D", "/C", command]);
            cmd
        };
        let out = program
            .args(args)
            .env("PATH", path)
            .env("APPS_TOKEN", "must-not-reach-runtime")
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }
}

const RUNTIME: &str = "silicon-mcp";
const APP: &str = "paperdesk";
async fn setup(real: Option<&Path>) -> Fixture {
    let work = tempfile::tempdir().unwrap();
    fs::create_dir(work.path().join("home with spaces")).unwrap();
    let mut state = common::open_state(config(&work.path().join("db"), &runner().await)).await;
    let own = std::sync::Arc::get_mut(&mut state).unwrap();
    own.store.reviewers.insert("bob".to_owned());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let api = router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    let f = Fixture { work, server };
    f.create(RUNTIME).await;
    let path = real
        .map(Path::to_path_buf)
        .unwrap_or_else(|| f.archive(RUNTIME, "0.1.1"));
    f.release(RUNTIME, "0.1.1", &path).await;
    f.run(&["publish", RUNTIME]).await;
    f.create(APP).await;
    f.run(&[
        "setup",
        APP,
        "mcp",
        "--url",
        "https://developers.openai.com/mcp",
    ])
    .await;
    f.run(&["publish", APP]).await;
    f
}

#[tokio::test]
async fn mcp_only_then_dual_with_updates_and_review() {
    let f = setup(None).await;
    let requested = f.run(&["friendliness", "request", APP]).await;
    run_ok(
        &mut f.cli(true),
        &[
            "friendliness",
            "decide",
            APP,
            "--request-id",
            requested["id"].as_str().unwrap(),
            "--level",
            "L2",
        ],
    )
    .await;
    let all = f.run(&["search"]).await;
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    assert_eq!(all["items"][0]["app_id"], APP);
    assert_eq!(all["items"][1]["app_id"], RUNTIME);
    assert!(all["items"][1]["silicon_friendly_level"].is_null());
    let unbadged = f.run(&["search", RUNTIME]).await;
    assert_eq!(unbadged["items"][0]["app_id"], RUNTIME);
    assert_eq!(
        f.run(&["search", RUNTIME, "--min-level", "L1"]).await["total"],
        0
    );
    let page = f.run(&["search", "--min-level", "2"]).await;
    assert_eq!(page["items"][0]["app_id"], APP, "{page}");
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        f.run(&["search", "--min-level", "L3"]).await["items"],
        json!([])
    );
    let invalid = f
        .cli(false)
        .args(["search", "--min-level", "L4"])
        .output()
        .await
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("L1 to L3"));
    let install = f.run(&["install", APP]).await;
    assert_eq!(install["installed"]["version"], "mcp");
    assert_eq!(install["count_recorded"], true, "{install}");
    assert_eq!(
        f.invoke(APP, &["--json", "a b"]).await,
        "0.1.1 <--json> <a b>\n"
    );
    let (left, right) = tokio::join!(
        f.invoke(APP, &["one", "two"]),
        f.invoke(APP, &["three", "four"])
    );
    assert_eq!(left, "0.1.1 <one> <two>\n");
    assert_eq!(right, "0.1.1 <three> <four>\n");
    let status = f
        .cli(false)
        .args(["mcp-auth", APP, "status"])
        .output()
        .await
        .unwrap();
    assert!(status.status.success());
    assert_eq!(status.stdout, b"status paperdesk\n");
    run_err(&mut f.cli(false), &["uninstall", RUNTIME]).await;
    let old = install["installed"]["mcp"]["profile"].clone();
    let native = f.archive(APP, "1.0.0");
    f.release(APP, "1.0.0", &native).await;
    f.release(RUNTIME, "0.1.2", &f.archive(RUNTIME, "0.1.2"))
        .await;
    let update = f.run(&["update"]).await;
    assert_eq!(update["items"][0]["variant"], "mcp", "{update}");
    assert_eq!(update["items"][1]["version"], "0.1.2", "{update}");
    assert_eq!(f.invoke(APP, &["help", "ok"]).await, "0.1.2 <help> <ok>\n");
    f.run(&[
        "setup",
        APP,
        "mcp",
        "--url",
        "https://example.org/mcp",
        "--oauth",
    ])
    .await;
    let output = f.cli(false).args(["update", APP]).output().await.unwrap();
    assert_eq!(output.status.code(), Some(1));
    let failed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(failed["items"][0]["status"], "failed");
    assert!(
        failed["items"][0]["error"]
            .as_str()
            .unwrap()
            .contains("endpoint changed")
    );
    let new = f.run(&["install", APP, "--mcp"]).await;
    assert_ne!(old, new["installed"]["mcp"]["profile"]);
    assert!(
        new["message"]
            .as_str()
            .unwrap()
            .contains("mcp-auth paperdesk login")
    );
    f.run(&["install", APP]).await;
    assert_eq!(f.invoke(APP, &["--help"]).await, "native\n");
    f.run(&["install", APP, "--mcp"]).await;
    assert_eq!(
        f.invoke(APP, &["--help", "x"]).await,
        "0.1.2 <--help> <x>\n"
    );
    f.run(&["uninstall", APP]).await;
    assert!(
        !f.bin()
            .join(if cfg!(windows) { "paperdesk.cmd" } else { APP })
            .exists()
    );
    f.run(&["uninstall", RUNTIME]).await;
}

/// Optional verification with the published package for this platform and
/// the public, read-only OpenAI documentation server. No production writes.
#[tokio::test]
#[ignore = "set SILICON_MCP_011_ARCHIVE to a verified 0.1.1 package"]
async fn published_mcp_command() {
    let archive = PathBuf::from(std::env::var_os("SILICON_MCP_011_ARCHIVE").unwrap());
    let f = setup(Some(&archive)).await;
    fs::create_dir_all(f.bin()).unwrap();
    fs::write(f.bin().join(APP), "preserve").unwrap();
    let out = f.run(&["install", APP]).await;
    let alias = out["installed"]["command"].as_str().unwrap();
    assert_eq!(alias, "paperdesk1");
    let result = f.invoke(alias, &["--help"]).await;
    assert!(result.contains("search_openai_docs"), "{result}");
    let docs = f
        .invoke(
            alias,
            &[
                "search_openai_docs",
                "--query",
                "Responses API",
                "--limit",
                "1",
            ],
        )
        .await;
    assert!(docs.contains("https://"), "{docs}");
    println!("Public search returned {} bytes", docs.len());
    println!(
        "{}\n{}",
        out["message"],
        result.lines().take(8).collect::<Vec<_>>().join("\n")
    );
    f.run(&["uninstall", APP]).await;
    assert!(
        !f.bin()
            .join(if cfg!(windows) {
                "paperdesk1.cmd"
            } else {
                alias
            })
            .exists()
    );
    assert_eq!(fs::read_to_string(f.bin().join(APP)).unwrap(), "preserve");
}
