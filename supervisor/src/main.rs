mod api;
mod compatibility;
mod config;
mod device;
mod discovery;
mod engines;
mod gateway_socket;
mod npm_web;
mod offline_providers;
mod policy;
mod process;
mod proxy;
mod static_files;
mod storage;
mod web_access;

use std::{io, net::SocketAddr};

use axum::serve::Listener;
use tokio::{
    net::{TcpListener, UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
};

use crate::{
    api::App,
    config::{Config, Listen},
};

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("kimicode-fnos-supervisor: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::load()?;
    let app = App::new(config).await?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let gateway = api::router(app.clone());
    let monitor = tokio::spawn(app.clone().monitor());

    match &app.config.listen {
        Listen::Gateway(path) => {
            let (listener, _cleanup) = gateway_socket::bind(path)?;
            app.web_access.start(app.clone()).await;
            app.start_on_boot().await;
            let result = axum::serve(RootListener(listener), gateway);
            tokio::select! {
                result = result => result?,
                _ = terminate.recv() => {},
                _ = interrupt.recv() => {},
            }
        }
        Listen::Development(address) => {
            let listener = TcpListener::bind(address).await?;
            report_tcp(listener.local_addr()?);
            app.web_access.start(app.clone()).await;
            app.start_on_boot().await;
            let result = axum::serve(listener, gateway);
            tokio::select! {
                result = result => result?,
                _ = terminate.recv() => {},
                _ = interrupt.recv() => {},
            }
        }
    }
    app.shutdown().await;
    monitor.abort();
    Ok(())
}

fn report_tcp(address: SocketAddr) {
    eprintln!("kimicode-fnos-supervisor: development TCP at {address}");
}

// SO_PEERCRED is taken from the accepted Unix stream. No request header can grant
// a local connector this privilege.
struct RootListener(UnixListener);

impl Listener for RootListener {
    type Io = UnixStream;
    type Addr = tokio::net::unix::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, address) = Listener::accept(&mut self.0).await;
            if stream.peer_cred().is_ok_and(|peer| peer.uid() == 0) {
                return (stream, address);
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}
