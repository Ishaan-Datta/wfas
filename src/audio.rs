use crate::state::Runtime;
use anyhow::{Context, Result};
use std::{process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::AsyncReadExt,
    process::{Child, ChildStdout, Command},
    sync::broadcast,
    time::Instant,
};

pub const RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;
pub const FRAME_BYTES: usize = CHANNELS as usize * size_of::<i16>();
pub const BLOCK_FRAMES: usize = 240;
pub const BLOCK_BYTES: usize = BLOCK_FRAMES * FRAME_BYTES;
const BLOCK_TIME: Duration = Duration::from_millis(5);
const MAX_CLOCK_DRIFT: Duration = Duration::from_millis(100);

pub struct Block {
    pub sample_position: u64,
    pub captured_at: Instant,
    pub pcm: [u8; BLOCK_BYTES],
}

pub type Blocks = broadcast::Receiver<Arc<Block>>;

pub struct Capture {
    child: Child,
    stdout: ChildStdout,
}

impl Capture {
    pub fn start(source: &str) -> Result<Self> {
        let mut child = Command::new("parec")
            .args([
                "--raw",
                "--format=s16le",
                "--rate=48000",
                "--channels=2",
                "--latency-msec=20",
                "--process-time-msec=5",
                "--client-name=wfas-server",
            ])
            .arg(format!("--device={source}"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("start parec for desktop playback capture")?;
        let stdout = child.stdout.take().context("open parec output")?;
        Ok(Self { child, stdout })
    }

    pub async fn read_block(
        &mut self,
        pcm: &mut [u8; BLOCK_BYTES],
    ) -> Result<()> {
        self.stdout
            .read_exact(pcm)
            .await
            .context("audio capture stopped")?;
        Ok(())
    }

    pub async fn run(
        &mut self,
        sender: broadcast::Sender<Arc<Block>>,
        runtime: &Runtime,
    ) -> Result<()> {
        let mut position = 0;
        let mut next_capture: Option<Instant> = None;
        loop {
            let mut pcm = [0; BLOCK_BYTES];
            self.read_block(&mut pcm).await?;
            let now = Instant::now() - BLOCK_TIME;
            let captured_at = next_capture
                .filter(|expected| {
                    now.max(*expected) - now.min(*expected) <= MAX_CLOCK_DRIFT
                })
                .unwrap_or(now);
            next_capture = Some(captured_at + BLOCK_TIME);
            runtime.mix_audio(&mut pcm);
            let _ = sender.send(Arc::new(Block {
                sample_position: position,
                captured_at,
                pcm,
            }));
            position += BLOCK_FRAMES as u64;
        }
    }

    pub async fn stop(&mut self) -> Result<()> {
        self.child.kill().await.context("stop and reap parec")
    }
}
