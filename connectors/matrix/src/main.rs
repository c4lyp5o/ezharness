#![recursion_limit = "256"]
//! ezharness-matrix: the Matrix connector for `ezharness gateway`.
//! You run `login` (and optionally `verify`) once; the gateway runs `serve`.
mod serve;
mod setup;
mod state;

use std::process::ExitCode;

const USAGE: &str = "ezharness-matrix — talk to your ezharness agent over Matrix (end-to-end encrypted)

USAGE
  ezharness-matrix login [--homeserver URL] [--user NAME]   log the bot account in (once)
  ezharness-matrix verify @you:example.org                  verify each other with emojis
  ezharness-matrix trust @you:example.org                   accept your new identity after you reset encryption
  ezharness-matrix status                                   show the login and encryption state
  ezharness-matrix serve                                    used by `ezharness gateway`

Use a dedicated bot account, not your own. The password is only used during
login (or set EZHARNESS_MATRIX_PASSWORD for scripted logins) and is not stored.
State lives in ~/.ezharness/connectors/matrix (or --state DIR).";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    let dir = state::dir(&args);
    // The SDK logs expected failures (404s, retried syncs) itself; we report what matters.
    // Commands you run by hand only show errors; `serve` also logs warnings for the gateway.
    let level = if cmd == "serve" { "warn" } else { "error" };
    let filter = std::env::var("EZHARNESS_MATRIX_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .unwrap_or_else(|_| format!("{level},matrix_sdk::http_client=off,matrix_sdk::sync=off,matrix_sdk_crypto=error"));
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::new(filter)).with_writer(std::io::stderr).with_ansi(false).with_target(false).compact().init();
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("ezharness-matrix: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(async {
        match cmd {
            "login" => setup::login(&dir, &args).await,
            "verify" => setup::verify(&dir, args.get(1)).await,
            "trust" => setup::trust(&dir, args.get(1)).await,
            "status" => setup::status(&dir).await,
            "serve" => serve::run(&dir).await,
            "help" | "-h" | "--help" => {
                println!("{USAGE}");
                Ok(())
            }
            "-V" | "--version" => {
                println!("ezharness-matrix {}", env!("CARGO_PKG_VERSION"));
                Ok(())
            }
            other => Err(anyhow::anyhow!("unknown command `{other}` (see --help)")),
        }
    });
    // Don't wait for background tasks (sync, typing) when we're done.
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ezharness-matrix: {e:#}");
            ExitCode::FAILURE
        }
    }
}
