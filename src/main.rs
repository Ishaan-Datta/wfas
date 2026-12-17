use anyhow::{Context, Result};
use clap::Parser;
use std::{net::SocketAddrV4, path::PathBuf, time::Duration};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::{broadcast, watch},
    task::JoinSet,
    time::{Instant, timeout},
};
use wfas_server::cli::{Cli, Command, Protocol, ServerArgs, WfasMode};

mod audio;
mod control;
mod devices;
mod diagnostics;
mod monitor;
mod network;
mod rtp;
mod snapcast;
mod state;
mod terminal;
mod wfas;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Daemon(args) => {
            daemon(args, control::socket_path(cli.socket)?).await
        },
        Command::Control(command) => {
            control::command(&control::socket_path(cli.socket)?, command).await
        },
        Command::Monitor { source } => monitor::run(&source).await,
        Command::Live => {
            diagnostics::live(&control::socket_path(cli.socket)?).await
        },
        Command::Devices { json } => devices::run(json).await,
    }
}

async fn daemon(args: ServerArgs, socket: PathBuf) -> Result<()> {
    args.validate()?;
    let network = network::Network::resolve(args.interface)?;
    let mut terminate =
        signal(SignalKind::terminate()).context("watch SIGTERM")?;
    let mut interrupt =
        signal(SignalKind::interrupt()).context("watch SIGINT")?;
    let control = control::Server::bind(socket).await?;
    let runtime = state::Runtime::new(args.debug);
    let epoch = Instant::now();
    let (blocks, _) = broadcast::channel(32);
    let (stop, stopped) = watch::channel(false);
    let mut outputs = JoinSet::new();
    let mut output_status = Vec::new();
    for protocol in args.protocol {
        let audio = blocks.subscribe();
        let mut stopped = stopped.clone();
        match protocol {
            Protocol::WfasV2 => {
                let output = wfas::Output::open(
                    network.bind_address,
                    args.wfas_mode,
                    args.wfas_port,
                )?;
                let unicast = args.wfas_mode == WfasMode::Unicast;
                output_status.push(state::Output {
                    protocol,
                    endpoint: SocketAddrV4::new(
                        if unicast {
                            network.bind_address
                        } else {
                            wfas::GROUP
                        },
                        args.wfas_port,
                    ),
                    tracks_clients: unicast,
                });
                outputs.spawn(output.run(audio, stopped, runtime.clone()));
            },
            Protocol::Rtp => {
                let destination =
                    args.rtp_to.context("missing RTP destination")?;
                let output = rtp::Output::open(
                    network.bind_address,
                    destination,
                    args.rtp_sdp.as_deref(),
                )?;
                output_status.push(state::Output {
                    protocol,
                    endpoint: destination,
                    tracks_clients: false,
                });
                let runtime = runtime.clone();
                outputs.spawn(async move {
                    tokio::select! {
                        result = output.run(audio, runtime.counters(Protocol::Rtp)) => result,
                        _ = stopped.changed() => Ok(()),
                    }
                });
            },
            Protocol::Snapcast => {
                let output =
                    snapcast::Output::open(&network, args.snapcast_port)
                        .await?;
                output_status.push(state::Output {
                    protocol,
                    endpoint: SocketAddrV4::new(
                        network.bind_address,
                        args.snapcast_port,
                    ),
                    tracks_clients: true,
                });
                let runtime = runtime.clone();
                outputs.spawn(async move {
                    let result = tokio::select! {
                        result = output.run(audio, epoch, &runtime) => result,
                        _ = stopped.changed() => Ok(()),
                    };
                    output.shutdown().await;
                    result
                });
            },
        }
    }

    let mut capture = audio::Capture::start(&args.source)?;
    let result = tokio::select! {
        _ = interrupt.recv() => Ok(()),
        _ = terminate.recv() => Ok(()),
        requested = control.run(&runtime, &output_status) => requested,
        logged = diagnostics::log(&runtime, &output_status), if args.debug => logged,
        capture = capture.run(blocks.clone(), &runtime) => capture,
        output = outputs.join_next() => match output {
            Some(Ok(Err(error))) => Err(error),
            Some(Err(error)) => Err(error).context("streaming output failed"),
            _ => Err(anyhow::anyhow!("streaming output stopped")),
        },
    };
    let _ = stop.send(true);
    let capture_result = capture.stop().await;
    let _ = timeout(Duration::from_secs(2), async {
        while outputs.join_next().await.is_some() {}
    })
    .await;
    result.and(capture_result)
}
