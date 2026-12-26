mod error;
mod models;
mod net;
mod render;
mod storage;
mod sync;
mod ui;

use std::process::ExitCode;
use std::time::Duration;

use tracing_subscriber::EnvFilter;

pub const APP_ID: &str = "org.example.Mailclient";

fn main() -> ExitCode {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("mailclient=info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    // Netzwerk und Datenbank laufen hier, GTK allein auf dem Main-Thread.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(4)
        // Reserve für tief verschachteltes HTML
        .thread_stack_size(8 * 1024 * 1024)
        .enable_all()
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "Laufzeitumgebung nicht verfügbar");
            return ExitCode::FAILURE;
        }
    };
    let code = ui::run(runtime.handle().clone());
    runtime.shutdown_timeout(Duration::from_secs(2));
    code.into()
}
