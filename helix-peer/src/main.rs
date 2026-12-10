//! A headless editor that joins a session and edits at random.

mod peer;
mod random;

use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result};
use helix_view::editor;

use crate::{peer::Peer, random::Random};

/// The pause between typed characters.
const TYPING: Duration = Duration::from_millis(50);
/// The time for edits to settle before reporting.
const QUIET: Duration = Duration::from_secs(10);

const HELP: &str = "\
USAGE:
    hx-peer [FLAGS]

Without a ticket, hosts a session and prints its ticket.

FLAGS:
    -h, --help          Print help information
    --ticket <ticket>   Session to join
    --name <name>       Name shown to other peers
    --interval <ms>     Average pause between actions (default: 500)
    --duration <secs>   Time spent acting (default: 60)
    --report <path>     Where to write the report (default: stdout)
    --log <path>        Where to write the log
";

struct Args {
    display_help: bool,
    ticket: Option<String>,
    name: Option<String>,
    interval: u64,
    duration: u64,
    report: Option<PathBuf>,
    log: Option<PathBuf>,
}

impl Args {
    fn parse_args() -> Result<Args> {
        let mut args = Args {
            display_help: false,
            ticket: None,
            name: None,
            interval: 500,
            duration: 60,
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
                "--interval" => args.interval = value()?.parse()?,
                "--duration" => args.duration = value()?.parse()?,
                "--report" => args.report = Some(value()?.into()),
                "--log" => args.log = Some(value()?.into()),
                _ => anyhow::bail!("unexpected argument {arg}"),
            }
        }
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
        None => QUIET,
    };
    let mut driver = Random::new(args.ticket, Duration::from_millis(args.interval));
    let duration = Duration::from_secs(args.duration);
    peer.run(&mut driver, duration, QUIET).await;

    // The report reads the session, so it comes before leaving.
    let report = serde_json::to_string_pretty(&peer.report())?;
    peer.leave(wait).await;
    match args.report {
        Some(path) => std::fs::write(path, report)?,
        None => println!("{report}"),
    }
    Ok(())
}
