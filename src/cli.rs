use anyhow::{Result, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddrV4, path::PathBuf};

#[derive(Parser)]
#[command(version, about = "Stream Linux desktop audio over the local network")]
pub struct Cli {
    /// Local daemon socket. Defaults to $XDG_RUNTIME_DIR/wfas-server.sock.
    #[arg(long, global = true)]
    pub socket: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the streaming daemon in the foreground.
    #[command(visible_alias = "server")]
    Daemon(ServerArgs),
    /// Display a frequency spectrum from a local audio source.
    #[command(long_flag = "monitor")]
    Monitor {
        /// PulseAudio capture source.
        #[arg(long, default_value = DEFAULT_SOURCE)]
        source: String,
    },
    /// Watch the running daemon's streaming diagnostics.
    #[command(long_flag = "live")]
    Live,
    /// List local playback sinks and capture sources.
    Devices {
        /// Print audio devices as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Control a running streaming daemon.
    #[command(subcommand)]
    Control(ControlCommand),
}

const DEFAULT_SOURCE: &str = "@DEFAULT_MONITOR@";

#[derive(Subcommand)]
pub enum ControlCommand {
    /// Silence outgoing audio while keeping client sessions active.
    Mute,
    /// Restore outgoing audio at the configured volume.
    Unmute,
    /// Set outgoing audio volume as a percentage.
    Volume {
        #[arg(value_parser = clap::value_parser!(u8).range(0..=100))]
        percent: u8,
    },
    /// Show streaming status and connected clients.
    Status {
        /// Print status as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Gracefully stop the running daemon.
    Stop,
}

#[derive(Args)]
pub struct ServerArgs {
    /// Audio output to enable. Repeat to enable multiple outputs.
    #[arg(long, value_enum, default_value = "wfas-v2")]
    pub protocol: Vec<Protocol>,
    /// PulseAudio monitor source. Defaults to the default sink's monitor.
    #[arg(long, default_value = DEFAULT_SOURCE)]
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
    /// Log client activity and streaming counters to stderr.
    #[arg(long)]
    pub debug: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    #[value(name = "wfas-v2")]
    #[serde(rename = "wfas-v2")]
    WfasV2,
    Rtp,
    Snapcast,
}

impl Protocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::WfasV2 => "WFAS v2",
            Self::Rtp => "RTP",
            Self::Snapcast => "Snapcast",
        }
    }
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
