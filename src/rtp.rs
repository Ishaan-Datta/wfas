use crate::audio::{BLOCK_BYTES, BLOCK_FRAMES, Blocks, CHANNELS, RATE};
use crate::diagnostics::Counters;
use anyhow::{Context, Result};
use deku::prelude::*;
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    fs,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    path::Path,
    time::Duration,
};
use tokio::{net, sync::broadcast::error::RecvError, time::Instant};

const PAYLOAD_TYPE: u8 = 96;
const HOP_LIMIT: u32 = 1;
const MAX_LAG: Duration = Duration::from_millis(100);

#[derive(DekuWrite)]
#[deku(endian = "big")]
struct Header {
    #[deku(bits = 2)]
    version: u8,
    #[deku(bits = 6)]
    options: u8,
    #[deku(bits = 1)]
    marker: bool,
    #[deku(bits = 7)]
    payload_type: u8,
    sequence: u16,
    timestamp: u32,
    ssrc: u32,
}

pub struct Output {
    socket: net::UdpSocket,
    sequence: u16,
    timestamp_origin: u32,
    ssrc: u32,
}

impl Output {
    pub fn open(
        source: Ipv4Addr,
        destination: SocketAddrV4,
        sdp_file: Option<&Path>,
    ) -> Result<Self> {
        let socket =
            Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        socket.bind(&SocketAddrV4::new(source, 0).into())?;
        if destination.ip().is_multicast() {
            socket.set_multicast_ttl_v4(HOP_LIMIT)?;
            socket.set_multicast_if_v4(&source)?;
        }
        socket.connect(&destination.into())?;
        socket.set_nonblocking(true)?;
        let socket: UdpSocket = socket.into();
        let origin = match socket.local_addr()? {
            SocketAddr::V4(endpoint) => *endpoint.ip(),
            SocketAddr::V6(_) => unreachable!("RTP socket is IPv4"),
        };
        let mut entropy = [0; 10];
        getrandom::fill(&mut entropy)
            .map_err(|error| anyhow::anyhow!(error))?;
        let output = Self {
            socket: net::UdpSocket::from_std(socket)?,
            sequence: u16::from_ne_bytes(entropy[..2].try_into()?),
            timestamp_origin: u32::from_ne_bytes(entropy[2..6].try_into()?),
            ssrc: u32::from_ne_bytes(entropy[6..].try_into()?),
        };
        if let Some(path) = sdp_file {
            fs::write(path, sdp(origin, destination)).with_context(|| {
                format!("write RTP SDP to {}", path.display())
            })?;
        }
        eprintln!("RTP streaming to {destination}");
        Ok(output)
    }

    pub async fn run(
        mut self,
        mut audio: Blocks,
        counters: &Counters,
    ) -> Result<()> {
        let mut next_position = None;
        let mut schedule: Option<(u64, Instant)> = None;
        loop {
            let block = match audio.recv().await {
                Ok(block) => block,
                Err(RecvError::Lagged(count)) => {
                    counters.skip_blocks(count);
                    continue;
                },
                Err(RecvError::Closed) => return Ok(()),
            };
            let now = Instant::now();
            if now.saturating_duration_since(block.captured_at) > MAX_LAG {
                counters.skip_blocks(1);
                continue;
            }
            let position = block.sample_position;
            let discontinuity = next_position != Some(position);
            let mut marker = discontinuity;
            let due = match schedule {
                Some((anchor_position, anchor_time)) => {
                    let due = anchor_time
                        + Duration::from_micros(
                            (position - anchor_position) * 1_000_000
                                / u64::from(RATE),
                        );
                    if now.max(due) - now.min(due) > MAX_LAG {
                        schedule = Some((position, now));
                        marker = true;
                        now
                    } else {
                        due
                    }
                },
                None => {
                    schedule = Some((position, now));
                    now
                },
            };
            tokio::time::sleep_until(due).await;
            let header = Header {
                version: 2,
                options: 0,
                marker,
                payload_type: PAYLOAD_TYPE,
                sequence: self.sequence,
                timestamp: self.timestamp_origin.wrapping_add(position as u32),
                ssrc: self.ssrc,
            };
            let mut packet = header.to_bytes()?;
            packet.reserve(BLOCK_BYTES);
            for &[low, high] in block.pcm.as_chunks::<2>().0 {
                packet.extend_from_slice(&[high, low]);
            }
            match tokio::time::timeout(
                Duration::from_millis(20),
                self.socket.send(&packet),
            )
            .await
            {
                Ok(Ok(bytes)) => {
                    counters.sent(bytes);
                    self.sequence = self.sequence.wrapping_add(1);
                },
                Ok(Err(error))
                    if error.kind()
                        == std::io::ErrorKind::ConnectionRefused =>
                {
                    counters.send_failed();
                    continue;
                },
                Ok(Err(error)) => {
                    counters.send_failed();
                    return Err(error).context("send RTP packet");
                },
                Err(_) => {
                    counters.send_failed();
                    continue;
                },
            }
            next_position = Some(position + BLOCK_FRAMES as u64);
        }
    }
}

fn sdp(origin: Ipv4Addr, destination: SocketAddrV4) -> String {
    let ip = destination.ip();
    let connection = if ip.is_multicast() {
        format!("{ip}/{HOP_LIMIT}")
    } else {
        ip.to_string()
    };
    format!(
        "v=0\r\no=- 0 0 IN IP4 {origin}\r\ns=WFAS desktop audio\r\nc=IN IP4 {connection}\r\nt=0 0\r\nm=audio {} RTP/AVP {PAYLOAD_TYPE}\r\na=rtpmap:{PAYLOAD_TYPE} L16/{RATE}/{CHANNELS}\r\na=sendonly\r\n",
        destination.port(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_matches_rtp_network_layout() {
        let bytes = Header {
            version: 2,
            options: 0,
            marker: true,
            payload_type: 96,
            sequence: 0xFFFE,
            timestamp: 0x12345678,
            ssrc: 0x90000000,
        }
        .to_bytes()
        .unwrap();
        assert_eq!(
            bytes,
            [
                0x80, 0xE0, 0xFF, 0xFE, 0x12, 0x34, 0x56, 0x78, 0x90, 0, 0, 0
            ]
        );
    }

    #[test]
    fn sdp_advertises_delivery_address() {
        let origin = Ipv4Addr::new(192, 0, 2, 2);
        for (destination, connection) in [
            ("192.0.2.3:9094", "192.0.2.3"),
            ("239.255.3.3:9094", "239.255.3.3/1"),
        ] {
            let description = sdp(origin, destination.parse().unwrap());
            assert!(
                description.contains(&format!("c=IN IP4 {connection}\r\n"))
            );
            assert!(description.contains("a=rtpmap:96 L16/48000/2\r\n"));
        }
    }
}
