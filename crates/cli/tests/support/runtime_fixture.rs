//! Standalone offline test program packaged by the CLI integration test.
//! Implements just enough of Silicon MCP to check the Apps process boundary.
use std::{env, fs, path::PathBuf};

fn main() {
    if env!("FIXTURE_NAME") == "paperdesk" {
        println!("native");
        return;
    }
    assert!(env::var_os("APPS_TOKEN").is_none());
    let bin = PathBuf::from(env::var_os("SILICON_MCP_BIN").unwrap());
    let manager = bin.join(format!("silicon-mcp{}", env::consts::EXE_SUFFIX));
    let alias = bin.join(format!("paperdesk{}", env::consts::EXE_SUFFIX));
    let exe = env::current_exe().unwrap();
    let args: Vec<_> = env::args().skip(1).collect();
    if exe.file_stem().unwrap() == "paperdesk" {
        println!("{} <{}> <{}>", env!("FIXTURE_VERSION"), args[0], args[1]);
        return;
    }
    match args[0].as_str() {
        "install" => {
            assert_eq!(&args[2..4], ["--tools-only", "--no-mount"]);
            fs::create_dir_all(&bin).unwrap();
            fs::copy(exe, manager).unwrap();
        }
        "installed" => println!(
            "{}",
            r#"[{"server":"paperdesk","command":"paperdesk","enabled":false}]"#
        ),
        "mount" => {
            assert_eq!(args[1], "paperdesk");
            fs::copy(manager, alias).unwrap();
        }
        "unmount" | "uninstall" => {
            if alias.exists() {
                fs::remove_file(alias).unwrap();
            }
        }
        "auth" => println!("{} {}", args[1], args[2]),
        other => panic!("Unexpected command {other}"),
    }
}
