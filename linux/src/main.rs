// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! `openrayneo-linux` daemon: BlueZ pure-BLE transport + PipeWire virtual mic
//! behind the hardened `127.0.0.1` HTTP bridge.

use clap::Parser;
use openrayneo_linux::audio::PipeWireAudioEngine;
use openrayneo_linux::http::auth::load_or_create_token;
use openrayneo_linux::http::server::bind_and_serve;
use openrayneo_linux::session::SessionCoordinator;
use openrayneo_linux::transport::BleTransport;
use openrayneo_linux::types::{
    AudioEngine, BleTransportConfig, BridgeError, GlassesTransport, PipeWireAudioConfig,
};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use tokio::signal::unix::{signal, SignalKind};

#[derive(Debug, Parser)]
#[command(name = "openrayneo-linux", version, about = "Native headless Linux bridge for RayNeo iO smart glasses")]
struct Cli {
    /// Loopback HTTP port (always bound on 127.0.0.1).
    #[arg(long, default_value_t = 8765)]
    port: u16,
    /// Only connect to glasses with this BLE MAC address.
    #[arg(long)]
    mac: Option<String>,
    /// BlueZ adapter name (e.g. hci0).
    #[arg(long)]
    adapter: Option<String>,
    /// Bearer token file (default: $XDG_CONFIG_HOME/openrayneo/token or ~/.config/openrayneo/token).
    #[arg(long)]
    token_file: Option<PathBuf>,
    /// Expose the ambient channel-2 virtual microphone (default).
    #[arg(long, overrides_with = "disable_ch2")]
    enable_ch2: bool,
    /// Do not create the ambient channel-2 virtual microphone.
    #[arg(long, overrides_with = "enable_ch2")]
    disable_ch2: bool,
    /// Path to libopus.so.0.
    #[arg(long, env = "OPENRAYNEO_OPUS_LIBRARY")]
    opus_library: Option<String>,
    /// Do not attempt a glasses connection at startup.
    #[arg(long)]
    no_connect_on_start: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("{err}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), BridgeError> {
    let token = load_or_create_token(cli.token_file.as_deref())?;
    let ble_config = BleTransportConfig {
        mac_filter: cli.mac.clone(),
        adapter_name: cli.adapter.clone(),
        ..BleTransportConfig::default()
    };
    let audio_config = PipeWireAudioConfig {
        // `overrides_with` makes the last of --enable-ch2/--disable-ch2 win; default enabled.
        enable_ch2: cli.enable_ch2 || !cli.disable_ch2,
        opus_library_path: cli.opus_library.clone(),
    };
    let transport: Arc<dyn GlassesTransport> = Arc::new(BleTransport::new(ble_config));
    let audio: Arc<dyn AudioEngine> = Arc::new(PipeWireAudioEngine::new(audio_config)?);
    let coordinator = Arc::new(SessionCoordinator::with_default_timeout(transport.clone(), audio));
    let inbound = coordinator.spawn_inbound_loop();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, cli.port));
    let server = bind_and_serve(addr, coordinator.clone(), token).await?;
    tracing::info!("OpenRayneo Linux bridge listening at http://{}", server.addr);

    if !cli.no_connect_on_start {
        let transport = transport.clone();
        tokio::spawn(async move {
            match transport.connect().await {
                Ok(d) => tracing::info!("glasses connected (dataChannelReady={})", d.data_channel_ready),
                Err(err) => tracing::warn!("startup connect failed (non-fatal): {err}"),
            }
        });
    }

    wait_for_shutdown_signal().await?;
    tracing::info!("shutting down");
    coordinator.shutdown().await;
    let _ = server.shutdown.send(());
    match server.task.await {
        Ok(result) => result?,
        Err(err) => tracing::warn!("HTTP server task ended abnormally: {err}"),
    }
    inbound.abort();
    Ok(())
}

async fn wait_for_shutdown_signal() -> Result<(), BridgeError> {
    let install = |kind: SignalKind| {
        signal(kind).map_err(|e| BridgeError::internal(format!("signal handler: {e}")))
    };
    let mut interrupt = install(SignalKind::interrupt())?;
    let mut terminate = install(SignalKind::terminate())?;
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    Ok(())
}
