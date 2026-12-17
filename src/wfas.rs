use crate::audio::{Block, Blocks, CHANNELS, RATE};
use crate::state::Runtime;
use anyhow::{Context, Result};
use deku::prelude::*;
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    time::Duration,
};
use tokio::{
    net,
    sync::{broadcast::error::RecvError, watch},
    time::{Instant, MissedTickBehavior, interval, sleep, timeout},
};
use wfas_server::cli::{Protocol as OutputProtocol, WfasMode};

const DISCOVERY_PORT: u16 = 9091;
pub const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 0, 1);
const VERSION: u8 = 2;
const SEND_TIMEOUT: Duration = Duration::from_millis(20);
const MAX_AUDIO_AGE: Duration = Duration::from_millis(100);

#[derive(DekuRead, DekuWrite)]
#[deku(magic = b"WF", endian = "big")]
struct Header {
    version: u8,
    flags: u8,
    sequence: u16,
    sample_position: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    Probe,
    Hello { compatible: bool },
    Disconnect,
}

impl Request {
    fn parse(data: &[u8]) -> Option<Self> {
        let mut tokens =
            std::str::from_utf8(data).ok()?.trim_ascii().split(';');
        match tokens.next()? {
            "MODE_PROBE" if tokens.next().is_none() => Some(Self::Probe),
            "CLIENT_BYE" if tokens.next().is_none() => Some(Self::Disconnect),
            "HELLO_FROM_CLIENT" => {
                let version = tokens.find_map(|token| token.strip_prefix("v="));
                Some(Self::Hello {
                    compatible: version.and_then(|v| v.parse::<u8>().ok())
                        == Some(VERSION),
                })
            },
            _ => None,
        }
    }
}

#[derive(Default)]
struct Stream {
    sequence: u16,
    origin: Option<u64>,
}

impl Stream {
    fn encode(&mut self, block: &Block) -> Result<Vec<u8>> {
        let origin = *self.origin.get_or_insert(block.sample_position);
        let header = Header {
            version: VERSION,
            flags: 0,
            sequence: self.sequence,
            sample_position: (block.sample_position - origin) as u32,
        };
        let mut bytes = header.to_bytes()?;
        bytes.extend_from_slice(&block.pcm);
        self.sequence = self.sequence.wrapping_add(1);
        Ok(bytes)
    }
}

pub struct Output {
    mode: WfasMode,
    stream_port: u16,
    stream_socket: net::UdpSocket,
    discovery_socket: net::UdpSocket,
    name: String,
}

impl Output {
    pub fn open(
        address: Ipv4Addr,
        mode: WfasMode,
        stream_port: u16,
    ) -> Result<Self> {
        let port = if mode == WfasMode::Unicast {
            stream_port
        } else {
            0
        };
        let stream_socket =
            open_socket(address, port).context("open WFAS stream socket")?;
        let discovery_socket =
            open_socket(address, 0).context("open WFAS discovery socket")?;
        let name: String = crate::network::hostname()
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                    ch
                } else {
                    '_'
                }
            })
            .take(63)
            .collect();
        let delivery = match mode {
            WfasMode::Unicast => {
                format!("unicast listening on {address}:{stream_port}")
            },
            WfasMode::Multicast => {
                format!("multicast streaming to {GROUP}:{stream_port}")
            },
        };
        eprintln!("WFAS v2 {delivery}");
        Ok(Self {
            mode,
            stream_port,
            stream_socket,
            discovery_socket,
            name,
        })
    }

    pub async fn run(
        self,
        mut audio: Blocks,
        mut stop: watch::Receiver<bool>,
        runtime: Runtime,
    ) -> Result<()> {
        let multicast = self.mode == WfasMode::Multicast;
        let counters = runtime.counters(OutputProtocol::WfasV2);
        let group = SocketAddrV4::new(GROUP, self.stream_port).into();
        let mut client: Option<SocketAddr> = None;
        let mut stream = Stream::default();
        let mut packet = [0; 2048];
        let mut ping = interval(Duration::from_secs(1));
        let mut discovery = interval(Duration::from_secs(3));
        ping.set_missed_tick_behavior(MissedTickBehavior::Skip);
        discovery.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let result = loop {
            tokio::select! {
                _ = stop.changed() => break Ok(()),
                _ = discovery.tick(), if client.is_none() => self.announce(self.mode_name()).await,
                _ = ping.tick(), if client.is_some() => {
                    if let Some(peer) = client {
                        self.send(b"PING", peer).await;
                    }
                }
                incoming = self.stream_socket.recv_from(&mut packet), if !multicast => {
                    let (size, peer) = match incoming {
                        Ok(incoming) => incoming,
                        Err(error) => break Err(error).context("receive WFAS control datagram"),
                    };
                    if size == packet.len() {
                        continue;
                    }
                    match Request::parse(&packet[..size]) {
                        Some(Request::Probe | Request::Hello { .. }) if client.is_some_and(|active| active != peer) => { self.send(b"WFAS_BUSY", peer).await; },
                        Some(Request::Probe) => { self.send(b"UNICAST", peer).await; },
                        Some(Request::Hello { compatible: false }) => { self.send(format!("WFAS_INCOMPATIBLE;v={VERSION}").as_bytes(), peer).await; },
                        Some(Request::Hello { compatible: true }) => {
                            let new_client = client.is_none();
                            if new_client {
                                client = Some(peer);
                                runtime.set_wfas_client(client);
                                stream = Stream::default();
                                ping.reset();
                            }
                            self.send(format!("HELLO_ACK;v={VERSION}").as_bytes(), peer).await;
                            if new_client {
                                self.announce("BYE").await;
                            }
                        }
                        Some(Request::Disconnect) if client.is_some_and(|active| active.ip() == peer.ip()) => {
                            if let Some(active) = client.take() {
                                runtime.set_wfas_client(None);
                                self.send(b"BYE", active).await;
                            }
                            discovery.reset_immediately();
                        }
                        _ => (),
                    }
                }
                block = audio.recv() => {
                    let destination = if multicast { Some(group) } else { client };
                    let block = match block {
                        Ok(block) => block,
                        Err(RecvError::Closed) => break Ok(()),
                        Err(RecvError::Lagged(count)) => {
                            if destination.is_some() { counters.skip_blocks(count); }
                            continue;
                        },
                    };
                    let Some(destination) = destination else { continue; };
                    if Instant::now().saturating_duration_since(block.captured_at) > MAX_AUDIO_AGE {
                        counters.skip_blocks(1);
                        continue;
                    }
                    let bytes = match stream.encode(&block) {
                        Ok(bytes) => bytes,
                        Err(error) => break Err(error).context("encode WFAS audio"),
                    };
                    if let Some(written) = self.send(&bytes, destination).await {
                        counters.sent(written);
                    } else {
                        counters.send_failed();
                    }
                }
            }
        };
        if multicast {
            for attempt in 0..3 {
                if attempt > 0 {
                    sleep(SEND_TIMEOUT).await;
                }
                self.send(b"BYE", group).await;
            }
        } else if let Some(peer) = client {
            self.send(b"BYE", peer).await;
            runtime.set_wfas_client(None);
        }
        self.announce("BYE").await;
        result
    }

    fn mode_name(&self) -> &'static str {
        match self.mode {
            WfasMode::Unicast => "UNICAST",
            WfasMode::Multicast => "MULTICAST",
        }
    }

    async fn send(&self, bytes: &[u8], to: SocketAddr) -> Option<usize> {
        timeout(SEND_TIMEOUT, self.stream_socket.send_to(bytes, to))
            .await
            .ok()?
            .ok()
    }

    async fn announce(&self, mode: &str) {
        let beacon = format!(
            "WIFI_AUDIO_STREAMER_DISCOVERY;{};{mode};{};protocols=WFAS;sr={RATE};ch={CHANNELS};bd=16;auth=OFF;enc=0",
            self.name, self.stream_port
        );
        let _ = timeout(
            SEND_TIMEOUT,
            self.discovery_socket.send_to(
                &beacon.into_bytes(),
                SocketAddrV4::new(GROUP, DISCOVERY_PORT),
            ),
        )
        .await;
    }
}

fn open_socket(address: Ipv4Addr, port: u16) -> Result<net::UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket
        .bind(&SocketAddrV4::new(address, port).into())
        .with_context(|| format!("bind {address}:{port}"))?;
    socket.set_multicast_ttl_v4(1)?;
    socket.set_multicast_if_v4(&address)?;
    socket.set_nonblocking(true)?;
    let socket: UdpSocket = socket.into();
    Ok(net::UdpSocket::from_std(socket)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::BLOCK_BYTES;

    #[test]
    fn audio_header_keeps_frame_position_independent_of_packet_sequence() {
        let mut stream = Stream {
            sequence: u16::MAX,
            origin: None,
        };
        let mut block = Block {
            sample_position: 1_000,
            captured_at: Instant::now(),
            pcm: [0x12; BLOCK_BYTES],
        };
        let bytes = stream.encode(&block).unwrap();
        assert_eq!(&bytes[..11], b"WF\x02\0\xff\xff\0\0\0\0\x12");
        block.sample_position += 480;
        let bytes = stream.encode(&block).unwrap();
        assert_eq!(&bytes[..10], b"WF\x02\0\0\0\0\0\x01\xe0");
    }

    #[test]
    fn handshake_requires_v2() {
        for bytes in [
            b"HELLO_FROM_CLIENT".as_slice(),
            b"HELLO_FROM_CLIENT;v=3",
            b"HELLO_FROM_CLIENT;v=2x",
        ] {
            assert_eq!(
                Request::parse(bytes),
                Some(Request::Hello { compatible: false })
            );
        }
        assert_eq!(
            Request::parse(b"HELLO_FROM_CLIENT;x=ignored;v=2"),
            Some(Request::Hello { compatible: true })
        );
        assert_eq!(Request::parse(b"HELLO_FROM_CLIENT_OTHER;v=2"), None);
    }

    #[tokio::test]
    async fn disconnect_keeps_daemon_available_for_another_client() -> Result<()>
    {
        let output = Output::open(Ipv4Addr::LOCALHOST, WfasMode::Unicast, 0)?;
        let address = output.stream_socket.local_addr()?;
        let (_audio, blocks) = tokio::sync::broadcast::channel(1);
        let (stop, stopped) = watch::channel(false);
        let runtime = Runtime::default();
        let status_outputs = [crate::state::Output {
            protocol: wfas_server::cli::Protocol::WfasV2,
            endpoint: SocketAddrV4::new(Ipv4Addr::LOCALHOST, address.port()),
            tracks_clients: true,
        }];
        let server = tokio::spawn(output.run(blocks, stopped, runtime.clone()));
        let mut reply = [0; 128];
        let first = net::UdpSocket::bind("127.0.0.1:0").await?;
        let second = net::UdpSocket::bind("127.0.0.1:0").await?;
        for client in [first, second] {
            client.connect(address).await?;
            client.send(b"HELLO_FROM_CLIENT;v=2").await?;
            let size = timeout(Duration::from_secs(1), client.recv(&mut reply))
                .await??;
            assert_eq!(&reply[..size], b"HELLO_ACK;v=2");
            let status = runtime.status(&status_outputs);
            assert_eq!(
                status.outputs[0].clients,
                Some(vec![client.local_addr()?])
            );
            client.send(b"CLIENT_BYE").await?;
            let size = timeout(Duration::from_secs(1), client.recv(&mut reply))
                .await??;
            assert_eq!(&reply[..size], b"BYE");
            assert_eq!(
                runtime.status(&status_outputs).outputs[0].clients,
                Some(vec![])
            );
        }
        stop.send(true)?;
        timeout(Duration::from_secs(1), server).await???;
        Ok(())
    }
}
