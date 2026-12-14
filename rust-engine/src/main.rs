use delta_trading_bot::config::AppConfig;
use delta_trading_bot::engine::scheduler::run_trading_system;
use delta_trading_bot::monitoring::init_logging;
use std::process::ExitCode;
use tracing::error;

#[tokio::main]
async fn main() -> ExitCode {
    dotenvy::dotenv().ok();

    let cfg = match AppConfig::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[ERROR] Configuration validation failed: {e}");
            return ExitCode::from(2);
        }
    };

    let _guards = match init_logging(&cfg.log_dir, &cfg.log_level) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("[ERROR] Failed to initialize logging: {e}");
            return ExitCode::from(3);
        }
    };

    if let Err(err) = run_trading_system(cfg).await {
        error!(error = %err, "[ERROR] Trading system exited with fatal error");
        return ExitCode::from(1);
    }

    ExitCode::SUCCESS
}
