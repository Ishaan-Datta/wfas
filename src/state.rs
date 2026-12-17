use crate::diagnostics::Counters;
use serde::{Deserialize, Serialize};
use std::{
    net::{SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use wfas_server::cli::Protocol;

#[derive(Clone, Default)]
pub struct Runtime(Arc<Shared>);

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wfas: Counters,
    rtp: Counters,
    snapcast: Counters,
    debug: bool,
}

struct State {
    muted: bool,
    volume: u8,
    last_capture: Option<Instant>,
    wfas_client: Option<SocketAddr>,
    snapcast_clients: Vec<SocketAddr>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            muted: false,
            volume: 100,
            last_capture: None,
            wfas_client: None,
            snapcast_clients: Vec::new(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Output {
    pub protocol: Protocol,
    pub endpoint: SocketAddrV4,
    pub tracks_clients: bool,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Status {
    pub running: bool,
    pub streaming: bool,
    pub muted: Option<bool>,
    pub volume: Option<u8>,
    pub outputs: Vec<OutputStatus>,
}

#[derive(Serialize, Deserialize)]
pub struct OutputStatus {
    pub protocol: Protocol,
    pub endpoint: SocketAddrV4,
    pub streaming: bool,
    pub clients: Option<Vec<SocketAddr>>,
}

impl Runtime {
    pub fn new(debug: bool) -> Self {
        Self(Arc::new(Shared {
            debug,
            ..Shared::default()
        }))
    }

    pub fn counters(&self, protocol: Protocol) -> &Counters {
        match protocol {
            Protocol::WfasV2 => &self.0.wfas,
            Protocol::Rtp => &self.0.rtp,
            Protocol::Snapcast => &self.0.snapcast,
        }
    }

    pub fn set_muted(&self, muted: bool) {
        self.0.state.lock().unwrap().muted = muted;
    }

    pub fn set_volume(&self, volume: u8) {
        self.0.state.lock().unwrap().volume = volume;
    }

    pub fn mix_audio(&self, pcm: &mut [u8]) {
        let gain = {
            let mut state = self.0.state.lock().unwrap();
            state.last_capture = Some(Instant::now());
            if state.muted { 0 } else { state.volume }
        };
        match gain {
            0 => pcm.fill(0),
            100 => (),
            gain => {
                for sample in pcm.as_chunks_mut::<2>().0 {
                    let value = i32::from(i16::from_le_bytes(*sample));
                    *sample =
                        ((value * i32::from(gain) / 100) as i16).to_le_bytes();
                }
            },
        }
    }

    pub fn set_wfas_client(&self, client: Option<SocketAddr>) {
        let previous = {
            let mut state = self.0.state.lock().unwrap();
            std::mem::replace(&mut state.wfas_client, client)
        };
        if self.0.debug && previous != client {
            if let Some(peer) = previous {
                eprintln!("debug WFAS v2 disconnected {peer}");
            }
            if let Some(peer) = client {
                eprintln!("debug WFAS v2 connected {peer}");
            }
        }
    }

    pub fn add_snapcast_client(&self, address: SocketAddr) -> SnapcastClient {
        self.0.state.lock().unwrap().snapcast_clients.push(address);
        if self.0.debug {
            eprintln!("debug Snapcast connected {address}");
        }
        SnapcastClient {
            runtime: self.clone(),
            address,
        }
    }

    pub fn status(&self, outputs: &[Output]) -> Status {
        let state = self.0.state.lock().unwrap();
        let capturing = state
            .last_capture
            .is_some_and(|time| time.elapsed() < Duration::from_secs(1));
        let outputs: Vec<_> = outputs
            .iter()
            .map(|output| {
                let clients = match output.protocol {
                    Protocol::WfasV2 if output.tracks_clients => {
                        Some(state.wfas_client.into_iter().collect())
                    },
                    Protocol::Snapcast => Some(state.snapcast_clients.clone()),
                    _ => None,
                };
                let streaming = capturing
                    && clients.as_ref().is_none_or(|peers| !peers.is_empty());
                OutputStatus {
                    protocol: output.protocol,
                    endpoint: output.endpoint,
                    streaming,
                    clients,
                }
            })
            .collect();
        Status {
            running: true,
            streaming: outputs.iter().any(|output| output.streaming),
            muted: Some(state.muted),
            volume: Some(state.volume),
            outputs,
        }
    }
}

pub struct SnapcastClient {
    runtime: Runtime,
    address: SocketAddr,
}

impl Drop for SnapcastClient {
    fn drop(&mut self) {
        let mut state = self.runtime.0.state.lock().unwrap();
        if let Some(index) = state
            .snapcast_clients
            .iter()
            .position(|peer| *peer == self.address)
        {
            state.snapcast_clients.swap_remove(index);
        }
        drop(state);
        if self.runtime.0.debug {
            eprintln!("debug Snapcast disconnected {}", self.address);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mute_preserves_configured_volume() {
        let runtime = Runtime::default();
        let original: [u8; 4] = [0x00, 0x80, 0x00, 0x40];
        let mut pcm = original;
        runtime.mix_audio(&mut pcm);
        assert_eq!(pcm, original);
        runtime.set_volume(50);
        runtime.mix_audio(&mut pcm);
        assert_eq!(pcm, [0x00, 0xC0, 0x00, 0x20]);
        runtime.set_muted(true);
        runtime.mix_audio(&mut pcm);
        assert_eq!(pcm, [0; 4]);
        assert_eq!(runtime.status(&[]).volume, Some(50));
        runtime.set_muted(false);
        pcm = original;
        runtime.mix_audio(&mut pcm);
        assert_eq!(pcm, [0x00, 0xC0, 0x00, 0x20]);
    }
}
