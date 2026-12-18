use anyhow::Context;
use std::time::Duration;
use timelock_service::{AppState, Settings, db, jobs, routes};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let settings = Settings::from_env()?;
    let db_path = settings.sqlite_path()?;
    let pool = db::connect(&db_path)
        .await
        .with_context(|| format!("opening database {db_path}"))?;
    tracing::info!("Database ready at {db_path}");

    let addr = format!("{}:{}", settings.host, settings.port);
    let state = AppState::new(settings, pool);

    let expiry = tokio::spawn(jobs::order_expiry(state.clone(), Duration::from_secs(60)));
    let lnbits_ws = tokio::spawn(jobs::lnbits_payment_websocket(state.clone()));
    tracing::info!("Background jobs started");

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    tracing::info!("Listening on http://{addr}");
    axum::serve(listener, routes::router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    expiry.abort();
    lnbits_ws.abort();
    tracing::info!("Stopped");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
}
