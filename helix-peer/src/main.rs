//! Runs a headless editor that joins a session and edits at random, then
//! reports what its shared buffers ended up as, so runs across machines can be
//! compared.

mod peer;
mod random;

use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime},
};

use anyhow::{ensure, Context, Result};
use helix_view::editor;
use log::{Level, Metadata, Record};

use crate::{peer::Peer, random::Random};

/// Logs helix and gossip in detail, and only warnings from the rest, whose
/// debug output (every packet) would slow the peer down.
struct Logger(Mutex<File>);

impl log::Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        let target = metadata.target();
        let max = if target.starts_with("helix") || target.starts_with("hx_peer") {
            Level::Debug
        } else if target.starts_with("iroh_gossip") {
            Level::Info
        } else {
            Level::Warn
        };
        metadata.level() <= max
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let mut file = self.0.lock().unwrap();
        writeln!(
            file,
            "{:.3} {} [{}] {}",
            now.as_secs_f64(),
            record.target(),
            record.level(),
            record.args()
        )
        .ok();
    }

    fn flush(&self) {}
}

fn init_log(path: &Path) -> Result<()> {
    let logger = Logger(Mutex::new(File::create(path)?));
    log::set_boxed_logger(Box::new(logger))?;
    log::set_max_level(log::LevelFilter::Debug);
    Ok(())
}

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
    --typing <ms>       Pause between typed characters (default: 50)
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
    typing: u64,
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
            typing: 50,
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
                "--typing" => args.typing = value()?.parse()?,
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
        init_log(path)?;
    }

    let mut config = editor::Config::default();
    config.p2p.name = args.name;
    let mut peer = Peer::new(config, Duration::from_millis(args.typing));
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

    let report = serde_json::to_string_pretty(&peer.report())?;
    match args.report {
        Some(path) => std::fs::write(path, report)?,
        None => println!("{report}"),
    }
    Ok(())
}
