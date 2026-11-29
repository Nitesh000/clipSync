//! Headless ClipSync server: the real core (Bonjour, pairing, clipboard,
//! files, API socket, external plugins) with no UI. Pairing requests are
//! auto-accepted. Meant for integration-testing the Android app.
//!
//!   cargo run --example headless --no-default-features --features clipboard,files -- [--pair]
//!
//! `--pair` opens a pairing window at start and prints the QR to the terminal.
//! `--host <h>` puts `h` in the QR's `&h=&p=` instead of this Mac's LAN IP
//! (use `--host 10.0.2.2` for the Android emulator).
//! `--port <n>` fixes the port (default: the last one used, else random).
//! `--downloads <dir>` sets where received files go (default ~/Downloads).
//! `--no-fastlane` turns Fast transfer off. With it on, a big transfer makes
//! this Mac really join the phone's (or emulator's) Wi-Fi Direct network.
//! Re-pair later without restarting: `clipsync pair --host 10.0.2.2`.
//! Use a scratch home to keep it apart from your real install:
//!   CLIPSYNC_HOME=/tmp/clipsync-test CLIPSYNC_DEV_KEYSTORE=1 cargo run --example headless ...

use std::sync::Arc;

use clipsync_lib::core::{AutoUi, Core, CoreEvent, CoreOptions};
use clipsync_lib::plugin::external;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,clipsync_lib=debug".into()))
        .init();
    clipsync_lib::core::log_panics();

    let args: Vec<String> = std::env::args().collect();
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let mut opts = CoreOptions::new(Arc::new(AutoUi { accept: true }));
    opts.port = flag("--port").map(|p| p.parse()).transpose()?;
    let core = Core::new(opts)?;
    if let Some(dir) = flag("--downloads") {
        std::fs::create_dir_all(&dir)?;
        let dir = std::fs::canonicalize(dir)?;
        core.identity().update(|c| c.download_dir = Some(dir))?;
    }
    let no_fast = args.iter().any(|a| a == "--no-fastlane");
    for p in clipsync_lib::plugins::builtins() {
        let on = !(no_fast && p.id() == "fastlane");
        core.add_plugin(p, on).await;
    }
    external::sync(&core, &external::plugins_dir()).await;
    let port = core.start().await?;
    let sock = clipsync_lib::api::socket_path();
    let _api = clipsync_lib::api::serve(core.clone(), &sock).map_err(|e| tracing::warn!("API socket disabled: {e:#}"));

    println!("ClipSync headless: “{}” id={} port={port}", core.identity().name(), core.identity().device_id());
    for a in core.addresses() {
        println!("  ws://{a}/v1");
    }
    if args.iter().any(|a| a == "--pair") {
        let info = core.start_pairing_with_host(flag("--host").as_deref());
        let qr = qrcode::QrCode::new(info.uri.as_bytes())?;
        println!("\n{}", qr.render::<qrcode::render::unicode::Dense1x2>().quiet_zone(true).build());
        println!("{}\n(valid 2 minutes)", info.uri);
    }

    let mut events = core.subscribe();
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Ok(CoreEvent::PeersChanged) => {
                    for d in core.devices() {
                        println!("device {:<24} connected={:<5} plugins={:?}", d.name, d.connected, d.active_plugins);
                    }
                }
                Ok(CoreEvent::Plugin { plugin, topic, payload }) if topic != "progress" => println!("[{plugin}] {topic} {payload}"),
                Ok(ev) => tracing::debug!(?ev),
                Err(_) => {}
            },
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    core.shutdown().await;
    Ok(())
}
