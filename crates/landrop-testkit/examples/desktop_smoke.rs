//! Run against a built Tauri executable on a desktop CI runner.
//! app_bootstrap binds TCP only after the WebView has subscribed to IPC events.
use std::net::{SocketAddr, TcpListener};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use landrop_security::{DeviceIdentity, TrustStore};
use landrop_transfer::TransferEngine;
use parking_lot::RwLock;
use tokio::time::{sleep, timeout, Instant};

struct Desktop(Child);

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let binary = std::env::args_os()
        .nth(1)
        .context("pass the LANDrop executable path")?;
    let addr: SocketAddr = ([127, 0, 0, 1], 7878).into();
    drop(TcpListener::bind(addr).context("port 7878 is already occupied")?);
    let temp = tempfile::tempdir()?;
    let (probe, _, _) = TransferEngine::new(
        Arc::new(DeviceIdentity::generate()?),
        Arc::new(RwLock::new(TrustStore::default())),
        temp.path().to_owned(),
    );
    let mut app = Desktop(
        Command::new(binary)
            .env("RUST_LOG", "landrop=info")
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = app.0.try_wait()? {
            bail!("LANDrop exited before WebView startup: {status}");
        }
        match timeout(Duration::from_secs(5), probe.probe_peer(addr)).await {
            Ok(Ok((id, name))) => {
                ensure!(!id.is_nil() && !name.is_empty(), "invalid desktop identity");
                sleep(Duration::from_secs(1)).await;
                ensure!(app.0.try_wait()?.is_none(), "desktop exited after startup");
                println!("WebView bootstrap and TLS discovery succeeded");
                return Ok(());
            }
            result if Instant::now() >= deadline => bail!("desktop probe timed out: {result:?}"),
            _ => sleep(Duration::from_millis(400)).await,
        }
    }
}
