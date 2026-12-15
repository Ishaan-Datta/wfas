use anyhow::{Result, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::{net::SocketAddrV4, path::PathBuf};

#[derive(Parser)]
#[command(version, about = "Stream Linux desktop audio over the local network")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Capture a playback monitor and serve audio in the foreground.
    Server(ServerArgs),
}

#[derive(Args)]
pub struct ServerArgs {
    /// Audio output to enable. Repeat to enable multiple outputs.
    #[arg(long, value_enum, default_value = "wfas-v2")]
    pub protocol: Vec<Protocol>,
    /// PulseAudio monitor source. Defaults to the default sink's monitor.
    #[arg(long, default_value = "@DEFAULT_MONITOR@")]
    pub source: String,
    /// IPv4 network interface name for streaming and discovery.
    #[arg(long)]
    pub interface: Option<String>,
    /// WFAS v2 audio delivery mode.
    #[arg(long, value_enum, default_value = "unicast")]
    pub wfas_mode: WfasMode,
    /// WFAS UDP stream port. Discovery uses UDP 9091.
    #[arg(long, default_value_t = 9090, value_parser = clap::value_parser!(u16).range(1..))]
    pub wfas_port: u16,
    /// IPv4 address and UDP port of an RTP receiver or multicast group.
    #[arg(long)]
    pub rtp_to: Option<SocketAddrV4>,
    /// Write an SDP description for the RTP receiver to this path.
    #[arg(long, requires = "rtp_to")]
    pub rtp_sdp: Option<PathBuf>,
    /// Snapcast TCP streaming port.
    #[arg(long, default_value_t = 1704, value_parser = clap::value_parser!(u16).range(1..))]
    pub snapcast_port: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Protocol {
    #[value(name = "wfas-v2")]
    WfasV2,
    Rtp,
    Snapcast,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WfasMode {
    Unicast,
    Multicast,
}

impl ServerArgs {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.protocol
                .iter()
                .enumerate()
                .all(|(i, item)| !self.protocol[..i].contains(item)),
            "each protocol can be enabled only once"
        );
        ensure!(
            self.protocol.contains(&Protocol::Rtp) == self.rtp_to.is_some(),
            "--rtp-to is required when RTP is enabled and only applies to RTP"
        );
        ensure!(
            !self.protocol.contains(&Protocol::WfasV2)
                || self.wfas_port != 9091,
            "WFAS audio needs a different port from discovery (9091)"
        );
        if let Some(destination) = self.rtp_to {
            ensure!(
                destination.port() != 0
                    && !destination.ip().is_unspecified()
                    && !destination.ip().is_broadcast(),
                "RTP requires a unicast or multicast destination with a nonzero port"
            );
        }
        Ok(())
    }
}
