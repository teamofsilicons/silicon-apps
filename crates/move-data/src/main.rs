use clap::Parser;
use silicon_apps_move_data::{Options, run, target};
use std::{path::PathBuf, process::ExitCode};

/// Copies the old SQLite database and files of Silicon Apps to Postgres and S3,
/// then compares both sides. The old folder is only read.
///
/// The new place comes from the settings of the server: DATABASE_URL, and
/// APPS_FILES_BUCKET (with APPS_FILES_ENDPOINT) or APPS_FILES_DIR.
#[derive(Parser)]
#[command(name = "apps-move-data", version)]
struct Arguments {
    /// The old data folder, with `packages` and `media`
    #[arg(long)]
    from: PathBuf,
    /// The old database, when it is not `apps.sqlite` in that folder
    #[arg(long)]
    database_file: Option<PathBuf>,
    /// Copy nothing, only compare both sides
    #[arg(long)]
    check_only: bool,
    /// Go on when files that the catalog names are not in the old folder. Only
    /// when you know that the old server had lost them too
    #[arg(long)]
    missing_files_are_known: bool,
}

/// Ctrl+C and a stop from outside also remove the scratch copy of the database.
async fn stopped() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() -> ExitCode {
    let arguments = Arguments::parse();
    let options = Options {
        from: arguments.from,
        database_file: arguments.database_file,
        check_only: arguments.check_only,
        missing_is_known: arguments.missing_files_are_known,
    };
    let work = async {
        let (pool, files) = target(|name| std::env::var(name).ok()).await?;
        run(&options, &pool, &files).await
    };
    let result = tokio::select! {
        result = work => result,
        () = stopped() => Err(anyhow::anyhow!("stopped from outside. Start again to finish")),
    };
    match result {
        Ok(report) => {
            println!("{report}\n\nEverything is the same on both sides.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("\nSTOPPED: {error:#}");
            ExitCode::FAILURE
        }
    }
}
