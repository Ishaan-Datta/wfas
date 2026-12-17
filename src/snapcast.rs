use crate::{
    audio::{BLOCK_BYTES, BLOCK_FRAMES, Blocks, CHANNELS, FRAME_BYTES, RATE},
    diagnostics::Counters,
    network::Network,
    state::Runtime,
};
use anyhow::{Context, Result, ensure};
use deku::prelude::*;
use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use serde::Deserialize;
use std::{
    net::{SocketAddr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, tcp::OwnedReadHalf},
    sync::{broadcast, mpsc},
    task::JoinSet,
    time::{Instant, timeout},
};
use wfas_server::cli::Protocol;

const CODEC_HEADER: u16 = 1;
const WIRE_CHUNK: u16 = 2;
const SETTINGS: u16 = 3;
const TIME: u16 = 4;
const HELLO: u16 = 5;
const CLIENT_INFO: u16 = 7;
const STREAM_PROTOCOL_VERSION: u32 = 2;
const HEADER_SIZE: usize = 26;
const MAX_REQUEST: usize = 16 * 1024;
const MAX_CLIENTS: usize = 32;
const CLIENT_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);
const CHUNK_BLOCKS: usize = 4;
const CHUNK_BYTES: usize = CHUNK_BLOCKS * BLOCK_BYTES;
const BUFFER_MS: u32 = 1000;

#[derive(Clone, Copy, Default, DekuRead, DekuWrite)]
#[deku(endian = "little")]
struct Timestamp {
    seconds: i32,
    micros: i32,
}

impl Timestamp {
    fn from_micros(value: i64) -> Self {
        Self {
            seconds: value.div_euclid(1_000_000) as i32,
            micros: value.rem_euclid(1_000_000) as i32,
        }
    }

    fn as_micros(self) -> i64 {
        i64::from(self.seconds) * 1_000_000 + i64::from(self.micros)
    }

    fn at(epoch: Instant, instant: Instant) -> Self {
        Self::from_micros(
            instant.saturating_duration_since(epoch).as_micros() as i64
        )
    }
}

#[derive(DekuRead, DekuWrite)]
struct Header {
    #[deku(endian = "little")]
    kind: u16,
    #[deku(endian = "little")]
    id: u16,
    #[deku(endian = "little")]
    refers_to: u16,
    sent: Timestamp,
    received: Timestamp,
    #[deku(endian = "little")]
    length: u32,
}

#[derive(DekuWrite)]
struct ChunkHeader {
    timestamp: Timestamp,
    #[deku(endian = "little")]
    length: u32,
}

#[derive(DekuWrite)]
#[deku(endian = "little")]
struct WavHeader {
    riff: [u8; 4],
    riff_size: u32,
    wave_fmt: [u8; 8],
    fmt_size: u32,
    format: u16,
    channels: u16,
    rate: u32,
    bytes_per_second: u32,
    bytes_per_frame: u16,
    bits_per_sample: u16,
    data: [u8; 4],
    data_size: u32,
}

pub struct Output {
    listener: TcpListener,
    advertisement: Advertisement,
}

impl Output {
    pub async fn open(network: &Network, port: u16) -> Result<Self> {
        let address = SocketAddrV4::new(network.bind_address, port);
        let listener = TcpListener::bind(address)
            .await
            .with_context(|| format!("listen for Snapcast on {address}"))?;
        let advertisement = Advertisement::start(network, port)
            .context("advertise Snapcast over mDNS")?;
        eprintln!("Snapcast listening on {address}");
        Ok(Self {
            listener,
            advertisement,
        })
    }

    pub async fn run(
        &self,
        audio: Blocks,
        epoch: Instant,
        runtime: &Runtime,
    ) -> Result<()> {
        let (chunks, _) = broadcast::channel(32);
        let mut clients = JoinSet::new();
        let conversion = make_chunks(
            audio,
            &chunks,
            epoch,
            runtime.counters(Protocol::Snapcast),
        );
        tokio::pin!(conversion);
        loop {
            tokio::select! {
                result = &mut conversion => return result,
                accepted = self.listener.accept() => {
                    let (socket, address) = accepted.context("accept Snapcast connection")?;
                    if clients.len() < MAX_CLIENTS {
                        let audio = chunks.subscribe();
                        let runtime = runtime.clone();
                        clients.spawn(async move { run_client(socket, address, audio, epoch, runtime).await });
                    }
                }
                joined = clients.join_next(), if !clients.is_empty() => {
                    if let Some(Err(error)) = joined {
                        eprintln!("Snapcast client task failed: {error}");
                    }
                }
            }
        }
    }

    pub async fn shutdown(self) {
        self.advertisement.stop().await;
    }
}

struct Advertisement {
    daemon: ServiceDaemon,
    fullname: Option<String>,
}

impl Advertisement {
    fn start(network: &Network, port: u16) -> Result<Self> {
        let mut advertisement = Self {
            daemon: ServiceDaemon::new()?,
            fullname: None,
        };
        let daemon = &advertisement.daemon;
        if let Some(interface) = &network.interface {
            daemon.disable_interface(IfKind::All)?;
            daemon.enable_interface(interface.as_str())?;
        }
        daemon.disable_interface(IfKind::IPv6)?;
        let name = crate::network::hostname();
        let label: String = name
            .chars()
            .take(48)
            .map(|ch| {
                if ch.is_ascii_alphanumeric() {
                    ch.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let host = format!("{}-wfas.local.", label.trim_matches('-'));
        let addresses = if network.interface.is_some() {
            network.bind_address.to_string()
        } else {
            String::new()
        };
        let mut info = ServiceInfo::new(
            "_snapcast._tcp.local.",
            &format!("{label}-wfas"),
            &host,
            addresses,
            port,
            None,
        )?;
        if network.interface.is_none() {
            info = info.enable_addr_auto();
        }
        advertisement.fullname = Some(info.get_fullname().to_owned());
        daemon.register(info)?;
        Ok(advertisement)
    }

    async fn stop(self) {
        if let Some(name) = &self.fullname
            && let Ok(reply) = self.daemon.unregister(name)
        {
            let _ =
                timeout(Duration::from_millis(500), reply.recv_async()).await;
        }
    }
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

async fn make_chunks(
    audio: Blocks,
    sender: &broadcast::Sender<Arc<Vec<u8>>>,
    epoch: Instant,
    counters: &Counters,
) -> Result<()> {
    let mut audio = audio;
    let mut payload = Vec::with_capacity(CHUNK_BYTES + 12);
    let mut next_position = None;
    loop {
        let block = match audio.recv().await {
            Ok(block) => block,
            Err(broadcast::error::RecvError::Lagged(count)) => {
                counters.skip_blocks(count + queued_blocks(&payload));
                payload.clear();
                next_position = None;
                continue;
            },
            Err(broadcast::error::RecvError::Closed) => return Ok(()),
        };
        if next_position != Some(block.sample_position) {
            if !payload.is_empty() {
                counters.skip_blocks(queued_blocks(&payload));
            }
            payload.clear();
        }
        if payload.is_empty() {
            let header = ChunkHeader {
                timestamp: Timestamp::at(epoch, block.captured_at),
                length: CHUNK_BYTES as u32,
            };
            payload.extend(header.to_bytes()?);
        }
        next_position = Some(block.sample_position + BLOCK_FRAMES as u64);
        payload.extend_from_slice(&block.pcm);
        if payload.len() == CHUNK_BYTES + 12 {
            let chunk = std::mem::replace(
                &mut payload,
                Vec::with_capacity(CHUNK_BYTES + 12),
            );
            let _ = sender.send(Arc::new(chunk));
        }
    }
}

fn queued_blocks(payload: &[u8]) -> u64 {
    (payload.len().saturating_sub(12) / BLOCK_BYTES) as u64
}

#[derive(Deserialize)]
struct Hello {
    #[serde(rename = "SnapStreamProtocolVersion")]
    version: u32,
}

async fn run_client(
    socket: TcpStream,
    address: SocketAddr,
    mut audio: broadcast::Receiver<Arc<Vec<u8>>>,
    epoch: Instant,
    runtime: Runtime,
) -> Result<()> {
    socket.set_nodelay(true)?;
    let (mut input, mut output) = socket.into_split();
    let (greeting, payload) =
        timeout(CLIENT_TIMEOUT, read_message(&mut input)).await??;
    ensure!(greeting.kind == HELLO, "expected Snapcast Hello");
    let hello: Hello = serde_json::from_slice(read_string(&payload)?)?;
    ensure!(
        hello.version == STREAM_PROTOCOL_VERSION,
        "unsupported Snapcast protocol version"
    );
    let mut writer = Writer {
        stream: &mut output,
        next_id: 1,
        epoch,
    };
    let settings = serde_json::to_vec(
        &serde_json::json!({ "bufferMs": BUFFER_MS, "latency": 0, "volume": 100, "muted": false }),
    )?;
    writer
        .send(
            SETTINGS,
            greeting.id,
            Timestamp::default(),
            &length_prefixed(&settings),
        )
        .await?;
    writer
        .send(CODEC_HEADER, 0, Timestamp::default(), &pcm_codec()?)
        .await?;
    let _client = runtime.add_snapcast_client(address);
    let counters = runtime.counters(Protocol::Snapcast);
    audio = audio.resubscribe();
    let (sender, mut requests) = mpsc::channel(8);
    let receive = async {
        loop {
            let (header, payload) = read_message(&mut input).await?;
            match header.kind {
                TIME => {
                    ensure!(
                        payload.len() == 8
                            && (0..1_000_000).contains(&header.sent.micros),
                        "invalid Snapcast time request"
                    );
                    let received = Timestamp::at(epoch, Instant::now());
                    sender
                        .send((header, received))
                        .await
                        .context("Snapcast writer closed")?;
                },
                CLIENT_INFO => (),
                _ => anyhow::bail!("unexpected Snapcast request"),
            }
        }
    };
    let send = async {
        loop {
            tokio::select! {
                biased;
                request = requests.recv() => {
                    let Some((header, received)) = request else { return Ok(()); };
                    let latency = Timestamp::from_micros(received.as_micros() - header.sent.as_micros()).to_bytes()?;
                    writer.send(TIME, header.id, received, &latency).await?;
                }
                chunk = audio.recv() => match chunk {
                    Ok(chunk) => {
                        if let Err(error) = writer.send(WIRE_CHUNK, 0, Timestamp::default(), &chunk).await {
                            counters.send_failed();
                            return Err(error);
                        }
                        counters.sent(HEADER_SIZE + chunk.len());
                    }
                    Err(broadcast::error::RecvError::Lagged(count)) => counters.skip_chunks(count),
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                },
            }
        }
    };
    tokio::select! { result = receive => result, result = send => result }
}

async fn read_message(input: &mut OwnedReadHalf) -> Result<(Header, Vec<u8>)> {
    let mut bytes = [0; HEADER_SIZE];
    input.read_exact(&mut bytes).await?;
    let header = Header::try_from(bytes.as_slice())?;
    ensure!(
        header.length as usize <= MAX_REQUEST,
        "Snapcast request exceeds maximum size"
    );
    let mut payload = vec![0; header.length as usize];
    input.read_exact(&mut payload).await?;
    Ok((header, payload))
}

struct Writer<'a> {
    stream: &'a mut tokio::net::tcp::OwnedWriteHalf,
    next_id: u16,
    epoch: Instant,
}

impl Writer<'_> {
    async fn send(
        &mut self,
        kind: u16,
        refers_to: u16,
        received: Timestamp,
        payload: &[u8],
    ) -> Result<()> {
        let header = Header {
            kind,
            id: self.next_id,
            refers_to,
            sent: Timestamp::at(self.epoch, Instant::now()),
            received,
            length: payload.len() as u32,
        };
        self.next_id = self.next_id.wrapping_add(1);
        let mut frame = header.to_bytes()?;
        frame.extend_from_slice(payload);
        timeout(WRITE_TIMEOUT, self.stream.write_all(&frame)).await??;
        Ok(())
    }
}

fn read_string(payload: &[u8]) -> Result<&[u8]> {
    let (length, bytes) = payload
        .split_first_chunk::<4>()
        .context("missing Snapcast string length")?;
    ensure!(
        u32::from_le_bytes(*length) as usize == bytes.len(),
        "invalid Snapcast string length"
    );
    Ok(bytes)
}

fn length_prefixed(bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(4 + bytes.len());
    output.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    output.extend_from_slice(bytes);
    output
}

fn pcm_codec() -> Result<Vec<u8>> {
    let wav = WavHeader {
        riff: *b"RIFF",
        riff_size: 36,
        wave_fmt: *b"WAVEfmt ",
        fmt_size: 16,
        format: 1,
        channels: CHANNELS,
        rate: RATE,
        bytes_per_second: RATE * FRAME_BYTES as u32,
        bytes_per_frame: FRAME_BYTES as u16,
        bits_per_sample: 16,
        data: *b"data",
        data_size: 0,
    };
    let mut payload = length_prefixed(b"pcm");
    payload.extend(length_prefixed(&wav.to_bytes()?));
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_codec_and_header_match_snapcast_layout() {
        let codec = pcm_codec().unwrap();
        assert_eq!(&codec[..15], b"\x03\0\0\0pcm,\0\0\0RIFF");
        assert_eq!(codec.len(), 55);
        let header = Header {
            kind: CODEC_HEADER,
            id: 9,
            refers_to: 8,
            sent: Timestamp::default(),
            received: Timestamp::default(),
            length: codec.len() as u32,
        };
        let bytes = header.to_bytes().unwrap();
        assert_eq!(&bytes[..6], &[1, 0, 9, 0, 8, 0]);
        assert_eq!(&bytes[22..], &[55, 0, 0, 0]);
        assert_eq!(Header::try_from(bytes.as_slice()).unwrap().length, 55);
    }

    #[test]
    fn negative_clock_offset_uses_normalized_microseconds() {
        let offset = Timestamp::from_micros(-500);
        assert_eq!(offset.seconds, -1);
        assert_eq!(offset.micros, 999_500);
        assert_eq!(offset.as_micros(), -500);
    }
}
