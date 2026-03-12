mod audio;
mod dbus_interfaces;
mod error;
mod modem;
mod notification;
mod service;
mod storage;

use std::sync::Arc;

use anyhow::{Context, Result};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use crate::modem::ModemMonitor;
use crate::service::phone_service::PhoneService;
use crate::service::SharedState;
use crate::storage::Storage;

const DB_PATH: &str = "/var/lib/phone-service/phone.db";
const SERVICE_NAME: &str = "fyi.ordner.Phone";
const OBJECT_PATH: &str = "/fyi/ordner/Phone";

#[tokio::main]
async fn main() -> Result<()> {
    // Initialise structured logging.  RUST_LOG controls verbosity.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("phone_service=info,warn")),
        )
        .init();

    info!("phone-service starting");

    // Open (or create) the SQLite database.
    let storage = Storage::open(DB_PATH)
        .with_context(|| format!("open database at {}", DB_PATH))?;
    info!("database opened at {}", DB_PATH);

    // Connect to the system DBUS bus.
    let system_conn = zbus::Connection::system()
        .await
        .context("connect to system DBUS")?;
    info!("connected to system DBUS");

    // Build shared state.
    let state = SharedState::new(storage, system_conn.clone());

    // Register our service on the system bus.
    system_conn
        .object_server()
        .at(OBJECT_PATH, PhoneService::new(state.clone()))
        .await
        .context("register DBUS object")?;

    system_conn
        .request_name(SERVICE_NAME)
        .await
        .context("request DBUS service name")?;

    info!(
        service = SERVICE_NAME,
        path = OBJECT_PATH,
        "DBUS service registered"
    );

    // Obtain an InterfaceRef so the modem monitor and dial() can emit signals.
    let service_ref = system_conn
        .object_server()
        .interface::<_, PhoneService>(OBJECT_PATH)
        .await
        .context("get interface ref")?;

    state.service_ref.set(service_ref.clone()).ok();

    // Start the modem monitor.
    ModemMonitor::start(Arc::new(system_conn.clone()), state.clone(), service_ref).await;
    info!("modem monitor started");

    // Wait for a shutdown signal (SIGINT or SIGTERM).
    wait_for_shutdown().await;
    info!("shutting down");

    Ok(())
}

async fn wait_for_shutdown() {
    use tokio::signal::unix::{signal, SignalKind};

    let mut sigint = match signal(SignalKind::interrupt()) {
        Ok(s) => s,
        Err(e) => {
            error!("could not install SIGINT handler: {}", e);
            std::future::pending::<()>().await;
            return;
        }
    };
    let mut sigterm = match signal(SignalKind::terminate()) {
        Ok(s) => s,
        Err(e) => {
            error!("could not install SIGTERM handler: {}", e);
            std::future::pending::<()>().await;
            return;
        }
    };

    tokio::select! {
        _ = sigint.recv() => info!("received SIGINT"),
        _ = sigterm.recv() => info!("received SIGTERM"),
    }
}
