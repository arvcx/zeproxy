//! ZephyrProxy entry point: the terminal console by default, plus a few
//! maintenance commands (certificate trust, hosts cleanup).

mod cert;
mod cli;
mod config;
mod console_log;
mod dns;
mod engine;
mod hosts;
mod http;
mod items;
mod protocol;
mod proxy;
mod report;
mod state;

use anyhow::{Result, bail};
use tracing_subscriber::EnvFilter;

use config::Config;

const LOG_PATH: &str = "zephyr.log";

const USAGE: &str = "\
usage: zephyrproxy [command]

  (none)          open the console; the proxy starts immediately
  tui             same as (none)
  cert install    trust the generated CA for the current Windows user
  cert uninstall  remove that CA again
  hosts remove    remove leftover ZephyrProxy lines from the hosts file
  help            show this text";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    use_project_dir();
    let cfg = Config::load_or_create()?;
    // The console owns the screen: tracing must not write to stderr while it runs.
    let console = !matches!(args.as_slice(), [] | ["tui"] | ["--elevated"]);
    init_logging(&cfg.log.level, console);
    // Panics go to zephyr.log too, not only to the console.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("panic: {info}");
        default_hook(info);
    }));

    match args.as_slice() {
        [] | ["tui"] => cli::run(cfg, false),
        // The automatic administrator restart; the console still starts the proxy.
        ["--elevated"] => cli::run(cfg, true),
        ["cert", "install"] => {
            cert::install(&cfg.system.cert_dir)?;
            println!("CA installed. Remove it later with `zephyrproxy cert uninstall`.");
            Ok(())
        }
        ["cert", "uninstall"] => cert::uninstall(),
        ["hosts", "remove"] => {
            let removed = hosts::uninstall()?;
            println!("{}", if removed { "hosts entries removed" } else { "nothing to remove" });
            Ok(())
        }
        ["help"] | ["-h"] | ["--help"] => {
            println!("{USAGE}");
            Ok(())
        }
        _ => bail!("unknown command\n\n{USAGE}"),
    }
}

/// config.toml, certs/, settings.json and the log live next to the program,
/// not in whatever folder it was started from. A build in `target/release`
/// uses the project folder above it, where the trusted certificate already is.
fn use_project_dir() {
    let Some(exe_dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Into::into)) else { return };
    let exe_dir: std::path::PathBuf = exe_dir;
    let near = || exe_dir.ancestors().take(4);
    let dir = near()
        .find(|d| d.join("Cargo.toml").exists())
        .or_else(|| near().find(|d| d.join(config::CONFIG_PATH).exists()))
        .map(Into::into)
        .unwrap_or_else(|| exe_dir.clone());
    let _ = std::env::set_current_dir(dir);
}

/// Logs to `zephyr.log` (overwritten each run) and to the console's ring
/// buffer. `console` also sends the lines to stderr, for the maintenance
/// commands; the TUI turns that off so nothing paints over the panels.
fn init_logging(level: &str, console: bool) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(level));
    let file = std::fs::File::create(LOG_PATH)
        .ok()
        .map(|f| tracing_subscriber::fmt::layer().with_target(false).with_ansi(false).with_writer(std::sync::Mutex::new(f)));
    let stderr = console.then(|| tracing_subscriber::fmt::layer().with_target(false));
    tracing_subscriber::registry()
        .with(filter)
        .with(stderr)
        .with(file)
        .with(report::ErrorLayer)
        .with(console_log::layer())
        .init();
}
