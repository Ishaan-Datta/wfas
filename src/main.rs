use anyhow::{Context, Result};
use clap::Parser;
use std::time::Duration;
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::{broadcast, watch},
    task::JoinSet,
    time::{Instant, timeout},
};
use wfas_server::cli::{Cli, Command, Protocol, ServerArgs};

mod audio;
mod network;
mod rtp;
mod snapcast;
mod wfas;

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Server(args) => server(args).await,
    }
}

async fn server(args: ServerArgs) -> Result<()> {
    args.validate()?;
    let network = network::Network::resolve(args.interface)?;
    let mut terminate =
        signal(SignalKind::terminate()).context("watch SIGTERM")?;
    let epoch = Instant::now();
    let (blocks, _) = broadcast::channel(32);
    let (stop, stopped) = watch::channel(false);
    let mut outputs = JoinSet::new();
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
                outputs.spawn(output.run(audio, stopped));
            },
            Protocol::Rtp => {
                let destination =
                    args.rtp_to.context("missing RTP destination")?;
                let output = rtp::Output::open(
                    network.bind_address,
                    destination,
                    args.rtp_sdp.as_deref(),
                )?;
                outputs.spawn(async move {
                    tokio::select! {
                        result = output.run(audio) => result,
                        _ = stopped.changed() => Ok(()),
                    }
                });
            },
            Protocol::Snapcast => {
                let output =
                    snapcast::Output::open(&network, args.snapcast_port)
                        .await?;
                outputs.spawn(async move {
                    let result = tokio::select! {
                        result = output.run(audio, epoch) => result,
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
        capture = capture.run(blocks.clone()) => capture,
        output = outputs.join_next() => match output.context("no streaming outputs running")? {
            Ok(Ok(())) => Err(anyhow::anyhow!("streaming output stopped")),
            Ok(Err(error)) => Err(error),
            Err(error) => Err(error).context("streaming output failed"),
        },
        signal = tokio::signal::ctrl_c() => signal.context("watch SIGINT"),
        _ = terminate.recv() => Ok(()),
    };
    let _ = stop.send(true);
    let capture_result = capture.stop().await;
    let _ = timeout(Duration::from_secs(2), async {
        while outputs.join_next().await.is_some() {}
    })
    .await;
    result.and(capture_result)
}
