use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use axum::http::HeaderValue;
use clap::{Args, Parser, Subcommand};
use film_core::Core;
use film_core::error::{Attempt, Error, Result};
use film_core::playback::play::PlayRequest;
use film_core::storage::secret::{Secret, Vault};
use film_core::user::backup;
use film_core::user::import::{Imported, StremioLogin};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

/// The engine of a movie and series app. Without a command, starts the backend.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Folder of the database, its backups and, without a system vault, the master key.
    #[arg(long, env = "FILM_DATA_DIR", global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    serve: Serve,
}

#[derive(Subcommand)]
enum Command {
    /// Add the addons whose links are read from the standard input, one per line.
    AddAddons,
    /// Choose a source as the play button does, and print the address to give to a player.
    Play {
        /// movie or series
        r#type: String,
        /// tt1254207 for a movie, tt0903747:1:1 for an episode
        id: String,
    },
    /// Print the access token that interfaces must send.
    Token,
    /// Replace a damaged database with its last good backup. The damaged file is kept.
    Recover,
    /// Print the OpenAPI contract.
    Openapi,
    /// Save everything the user did to a new file, without any secret.
    Export { file: PathBuf },
    /// Replace what the user did by what such a file holds. A copy of the database is made first.
    Import { file: PathBuf },
    /// Bring what was watched, listed and installed in a Stremio account. Nothing of it is kept.
    ImportStremio,
    /// Bring what Nuvio Desktop holds on this computer.
    ImportNuvio { folder: Option<PathBuf> },
}

#[derive(Args)]
struct Serve {
    #[arg(long, env = "FILM_LISTEN", default_value = "127.0.0.1:3456")]
    listen: SocketAddr,
    /// Accept to listen on an address that other devices can reach.
    #[arg(long, env = "FILM_ALLOW_NETWORK")]
    allow_network: bool,
    /// Web origin allowed to call the API, such as http://localhost:5173. Can be repeated.
    #[arg(
        long = "allow-origin",
        env = "FILM_ALLOW_ORIGIN",
        value_delimiter = ','
    )]
    origins: Vec<HeaderValue>,
}

impl Cli {
    fn data_dir(&self) -> Result<PathBuf> {
        self.data_dir
            .clone()
            .or_else(film_server::usual_folder)
            .ok_or_else(|| Error::invalid("choose a folder with --data-dir"))
    }

    fn folder(&self) -> Result<PathBuf> {
        let dir = self.data_dir()?;
        std::fs::create_dir_all(&dir)
            .map_err(|e| Error::invalid(format!("{}: {e}", dir.display())))?;
        Ok(dir)
    }

    async fn open(&self) -> Result<Core> {
        let dir = self.folder()?;
        Core::open(&dir, Vault::open(&dir)?).await
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    // The level only applies to our own code: the debug lines of other crates can hold full links.
    let level = std::env::var("FILM_LOG").unwrap_or_else(|_| "info".to_owned());
    let filter = format!("warn,librqbit=error,film_core={level},film_server={level}");
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(EnvFilter::new(filter))
        .with_writer(std::io::stderr)
        .init();
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    use Command::{Export, Openapi, Token};
    let only_reads = matches!(cli.command, Some(Token | Openapi | Export { .. }));
    let _alone = (!only_reads)
        .then(|| film_server::alone(&cli.folder()?))
        .transpose()?;
    match cli.command {
        None => serve(cli).await,
        Some(Command::AddAddons) => {
            let core = cli.open().await?;
            for link in std::io::stdin().lines() {
                let link = link.map_err(|e| Error::invalid(format!("standard input: {e}")))?;
                if !link.trim().is_empty() {
                    let addon = core.add_addon(&Secret::new(link)).await?;
                    println!(
                        "{} {}: {}",
                        addon.name,
                        addon.version,
                        addon.resources.join(", ")
                    );
                }
            }
            Ok(())
        }
        Some(Command::Play { ref r#type, ref id }) => play(&cli, r#type, id).await,
        Some(Command::Token) => {
            println!("{}", cli.open().await?.access_token().await?.expose());
            Ok(())
        }
        Some(Command::Recover) => {
            let (backup, damaged) =
                film_core::storage::db::recover(&cli.data_dir()?, film_core::now_ms()).await?;
            println!("restored {}", backup.display());
            println!("damaged database kept as {}", damaged.display());
            Ok(())
        }
        Some(Command::Openapi) => {
            print!("{}", film_server::api::contract()?);
            Ok(())
        }
        Some(Command::Export { ref file }) => export(&cli, file).await,
        Some(Command::Import { ref file }) => import(&cli, file).await,
        Some(Command::ImportStremio) => import_stremio(&cli).await,
        Some(Command::ImportNuvio { ref folder }) => {
            let core = cli.open().await?;
            print_imported(&core.import_nuvio(folder.as_deref(), 1, true).await?);
            Ok(())
        }
    }
}

async fn export(cli: &Cli, file: &Path) -> Result<()> {
    let backup = cli.open().await?.export().await?;
    let failed = |e| Error::invalid(format!("{}: {e}", file.display()));
    let mut out = File::create_new(file).map_err(failed)?;
    out.write_all(&serde_json::to_vec(&backup)?)
        .and_then(|()| out.sync_all())
        .map_err(failed)?;
    let counts = backup.counts()?;
    println!(
        "saved {} viewings, {} titles decided, {} settings, {} addons",
        counts.viewings, counts.titles_decided, counts.settings, counts.addons
    );
    Ok(())
}

async fn import(cli: &Cli, file: &Path) -> Result<()> {
    let bytes =
        std::fs::read(file).map_err(|e| Error::invalid(format!("{}: {e}", file.display())))?;
    let backup = serde_json::from_slice(&bytes).map_err(|_| backup::damaged())?;
    let done = cli.open().await?.import(backup).await?;
    let mut line = format!(
        "restored {} viewings, {} titles decided, {} settings, {} addons",
        done.viewings, done.titles_decided, done.settings, done.addons
    );
    if done.addons_without_link > 0 {
        let missing = done.addons_without_link;
        line += &format!("; {missing} addons need their link again");
    }
    println!("{line}");
    Ok(())
}

async fn import_stremio(cli: &Cli) -> Result<()> {
    let core = cli.open().await?;
    let mut lines = std::io::stdin().lines();
    let mut ask = |what: &str| {
        eprintln!("{what}");
        match lines.next() {
            Some(Ok(line)) if !line.trim().is_empty() => Ok(line),
            _ => Err(Error::invalid("nothing was typed")),
        }
    };
    let email = ask("Email of the Stremio account:")?.trim().to_owned();
    let password = match std::env::var("FILM_STREMIO_PASSWORD") {
        Ok(password) => password,
        Err(_) => ask("Password (it will be visible while you type it):")?,
    };
    let login = StremioLogin::Password {
        email,
        password: Secret::new(password),
    };
    print_imported(&core.import_stremio(&login, true).await?);
    Ok(())
}

fn print_imported(done: &Imported) {
    println!(
        "imported {} watched, {} in progress, {} in the list, {} addons",
        done.watched, done.in_progress, done.listed, done.addons
    );
    if !done.addons_refused.is_empty() {
        println!("addons not added: {}", done.addons_refused.join(", "));
    }
    if done.unknown_series > 0 {
        println!(
            "{} series whose episodes no addon knows",
            done.unknown_series
        );
    }
}

async fn serve(cli: Cli) -> Result<()> {
    // The port first: a second copy started by mistake stops before it touches the database.
    let listener = film_server::bind(cli.serve.listen, cli.serve.allow_network).await?;
    let core = cli.open().await?;
    let stop = CancellationToken::new();
    tokio::spawn({
        let stop = stop.clone();
        async move {
            asked_to_stop().await;
            tracing::info!("stopping");
            stop.cancel();
        }
    });
    let address = listener
        .local_addr()
        .map_err(|e| Error::invalid(format!("local address: {e}")))?;
    println!("listening on http://{address}");
    film_server::serve(listener, core, cli.serve.origins, stop).await
}

async fn play(cli: &Cli, kind: &str, id: &str) -> Result<()> {
    let core = cli.open().await?;
    let request = PlayRequest::new(kind, id);
    let show = |attempts: &[Attempt]| {
        let mut counts = BTreeMap::new();
        for attempt in attempts {
            let code = serde_json::to_value(attempt.code).unwrap_or_default();
            let code = code.as_str().unwrap_or("").to_owned();
            *counts.entry((&attempt.addon_name, code)).or_insert(0) += 1;
        }
        for ((addon, code), count) in counts {
            println!("not used: {count} of {addon} ({code})");
        }
    };
    let playback = match core.play(&request).await {
        Ok(playback) => playback,
        Err(error) => {
            show(&error.attempts);
            return Err(error);
        }
    };
    show(&playback.failed);
    let source = &playback.source;
    let name = [&source.filename, &source.name, &source.description];
    println!("addon:   {}", source.addon_name);
    println!(
        "source:  {}",
        name.into_iter().flatten().next().map_or("?", |n| n)
    );
    println!("reasons: {}", serde_json::to_string(&playback.reasons)?);
    if !playback.relayed {
        println!("address: {}", playback.url);
        return Ok(());
    }
    // The video goes through us: stay there as long as someone watches.
    let listener = film_server::bind(SocketAddr::from(([127, 0, 0, 1], 0)), false).await?;
    let address = listener
        .local_addr()
        .map_err(|e| Error::invalid(format!("local address: {e}")))?;
    println!("address: http://{address}{}", playback.url);
    println!("(this command serves the video: leave it open, Ctrl+C to stop)");
    let stop = CancellationToken::new();
    tokio::spawn({
        let stop = stop.clone();
        async move {
            asked_to_stop().await;
            stop.cancel();
        }
    });
    film_server::serve(listener, core, Vec::new(), stop).await
}

async fn asked_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_accepts_the_data_folder() {
        for args in [
            &["film-server", "--data-dir", "x"][..],
            &["film-server", "--data-dir", "x", "token"],
            &["film-server", "token", "--data-dir", "x"],
            &["film-server", "recover", "--data-dir", "x"],
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            assert_eq!(cli.data_dir().unwrap(), PathBuf::from("x"));
        }
    }
}
