//! A headless editor that joins a session and edits at random.

mod peer;
mod random;

use std::{
    path::PathBuf,
    time::{Duration, SystemTime},
};

use anyhow::{ensure, Context, Result};
use helix_view::editor;

use crate::{peer::Peer, random::Random};

/// The pause between typed characters.
const TYPING: Duration = Duration::from_millis(50);

const HELP: &str = "\
USAGE:
    hx-peer [FLAGS]

Without a ticket, hosts a session and prints its ticket.

FLAGS:
    -h, --help          Print help information
    --ticket <ticket>   Session to join
    --name <name>       Name shown to other peers
    --seed <n>          Seed for the random actions (default: time)
    --docs <n>          Documents to share when hosting (default: 1)
    --interval <ms>     Average pause between actions (default: 500)
    --churn <p>         Chance an action joins, leaves, shares or closes (default: 0)
    --duration <secs>   Time spent acting (default: 60)
    --quiet <secs>      Time for edits to settle afterwards (default: 10)
    --report <path>     Where to write the report (default: stdout)
    --log <path>        Where to write the log
";

struct Args {
    display_help: bool,
    ticket: Option<String>,
    name: Option<String>,
    seed: u64,
    docs: usize,
    interval: u64,
    churn: f64,
    duration: u64,
    quiet: u64,
    report: Option<PathBuf>,
    log: Option<PathBuf>,
}

impl Args {
    fn parse_args() -> Result<Args> {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?;
        let mut args = Args {
            display_help: false,
            ticket: None,
            name: None,
            seed: now.as_millis() as u64,
            docs: 1,
            interval: 500,
            churn: 0.0,
            duration: 60,
            quiet: 10,
            report: None,
            log: None,
        };
        let mut argv = std::env::args();
        argv.next();

        while let Some(arg) = argv.next() {
            let mut value = || {
                argv.next()
                    .with_context(|| format!("{arg} must specify a value"))
            };
            match arg.as_str() {
                "-h" | "--help" => args.display_help = true,
                "--ticket" => args.ticket = Some(value()?),
                "--name" => args.name = Some(value()?),
                "--seed" => args.seed = value()?.parse()?,
                "--docs" => args.docs = value()?.parse()?,
                "--interval" => args.interval = value()?.parse()?,
                "--churn" => args.churn = value()?.parse()?,
                "--duration" => args.duration = value()?.parse()?,
                "--quiet" => args.quiet = value()?.parse()?,
                "--report" => args.report = Some(value()?.into()),
                "--log" => args.log = Some(value()?.into()),
                _ => anyhow::bail!("unexpected argument {arg}"),
            }
        }
        ensure!(
            (0.0..=1.0).contains(&args.churn),
            "--churn must be between 0 and 1"
        );
        Ok(args)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse_args()?;
    if args.display_help {
        print!("{HELP}");
        return Ok(());
    }
    if let Some(path) = &args.log {
        helix_term::logging::init_file(log::LevelFilter::Info, path)?;
    }

    let mut config = editor::Config::default();
    config.p2p.name = args.name;
    let mut peer = Peer::new(config, TYPING);
    // Leaving unshares the host's documents, so it leaves last.
    let wait = match args.ticket {
        Some(_) => Duration::ZERO,
        None => Duration::from_secs(args.quiet),
    };
    let mut driver = Random::new(
        args.seed,
        args.ticket,
        args.docs,
        Duration::from_millis(args.interval),
        args.churn,
    );
    let duration = Duration::from_secs(args.duration);
    peer.run(&mut driver, duration, Duration::from_secs(args.quiet))
        .await;

    // The report reads the session, so it comes before leaving.
    let report = serde_json::to_string_pretty(&peer.report())?;
    peer.leave(wait).await;
    match args.report {
        Some(path) => std::fs::write(path, report)?,
        None => println!("{report}"),
    }
    Ok(())
}
