use crate::{
    control,
    state::{Output, Runtime, Status},
    terminal::{Screen, interrupt},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    fmt::Write,
    path::Path,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};
use tokio::time::{Instant, MissedTickBehavior, interval, interval_at};
use wfas_server::cli::Protocol;

#[derive(Default)]
pub struct Counters {
    sends: AtomicU64,
    bytes: AtomicU64,
    errors: AtomicU64,
    skipped_blocks: AtomicU64,
    skipped_chunks: AtomicU64,
}

impl Counters {
    pub fn sent(&self, bytes: usize) {
        self.bytes.fetch_add(bytes as u64, Relaxed);
        self.sends.fetch_add(1, Relaxed);
    }

    pub fn send_failed(&self) {
        self.errors.fetch_add(1, Relaxed);
    }

    pub fn skip_blocks(&self, count: u64) {
        self.skipped_blocks.fetch_add(count, Relaxed);
    }

    pub fn skip_chunks(&self, count: u64) {
        self.skipped_chunks.fetch_add(count, Relaxed);
    }

    fn snapshot(&self) -> Totals {
        Totals {
            sends: self.sends.load(Relaxed),
            bytes: self.bytes.load(Relaxed),
            errors: self.errors.load(Relaxed),
            skipped_blocks: self.skipped_blocks.load(Relaxed),
            skipped_chunks: self.skipped_chunks.load(Relaxed),
        }
    }
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Totals {
    sends: u64,
    bytes: u64,
    errors: u64,
    skipped_blocks: u64,
    skipped_chunks: u64,
}

#[derive(Serialize, Deserialize)]
pub struct Snapshot {
    pid: u32,
    status: Status,
    totals: Vec<Totals>,
}

impl Snapshot {
    pub fn read(runtime: &Runtime, outputs: &[Output]) -> Self {
        Self {
            pid: std::process::id(),
            status: runtime.status(outputs),
            totals: outputs
                .iter()
                .map(|output| runtime.counters(output.protocol).snapshot())
                .collect(),
        }
    }
}

pub async fn log(runtime: &Runtime, outputs: &[Output]) -> Result<()> {
    let period = Duration::from_secs(5);
    let mut tick = interval_at(Instant::now() + period, period);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let snapshot = Snapshot::read(runtime, outputs);
        for (output, totals) in
            snapshot.status.outputs.iter().zip(&snapshot.totals)
        {
            eprintln!(
                "debug {} {} sent={} {} bytes={} send_errors={} skipped_blocks={} skipped_client_chunks={}",
                output.protocol.label(),
                output.endpoint,
                totals.sends,
                unit(output.protocol),
                totals.bytes,
                totals.errors,
                totals.skipped_blocks,
                totals.skipped_chunks
            );
        }
    }
}

pub async fn live(path: &Path) -> Result<()> {
    let screen = Screen::open()?;
    tokio::select! {
        result = interrupt() => result,
        result = watch(&screen, path) => result,
    }
}

async fn watch(screen: &Screen, path: &Path) -> Result<()> {
    let mut previous = None;
    let mut tick = interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let snapshot = control::diagnostics(path).await?;
        let now = Instant::now();
        screen.render(&frame(snapshot.as_ref(), previous.as_ref(), now))?;
        previous = snapshot.map(|snapshot| (now, snapshot));
    }
}

fn frame(
    snapshot: Option<&Snapshot>,
    previous: Option<&(Instant, Snapshot)>,
    now: Instant,
) -> String {
    let mut text =
        String::from("Streaming diagnostics  ·  Ctrl-C to close\n\n");
    let Some(snapshot) = snapshot else {
        text.push_str("Daemon unavailable. Retrying…\n");
        return text;
    };
    text.push_str(&control::status_text(&snapshot.status));
    text.push('\n');
    for (index, (output, totals)) in snapshot
        .status
        .outputs
        .iter()
        .zip(&snapshot.totals)
        .enumerate()
    {
        let label = unit(output.protocol);
        let _ = writeln!(
            text,
            "{} {}  {} {label} sent  {} bytes",
            output.protocol.label(),
            output.endpoint,
            totals.sends,
            totals.bytes
        );
        if let Some((last, previous)) =
            previous.filter(|(_, prev)| prev.pid == snapshot.pid)
            && let Some(old) = previous.totals.get(index)
        {
            let seconds = now
                .saturating_duration_since(*last)
                .as_secs_f64()
                .max(0.001);
            let sends = totals.sends.saturating_sub(old.sends) as f64 / seconds;
            let kbit =
                totals.bytes.saturating_sub(old.bytes) as f64 * 0.008 / seconds;
            let _ = writeln!(text, "  {sends:.1} {label}/s  {kbit:.1} kbit/s");
        }
        let _ = writeln!(
            text,
            "  Local send errors {}  Skipped capture blocks {}",
            totals.errors, totals.skipped_blocks
        );
        if output.protocol == Protocol::Snapcast {
            let _ = writeln!(
                text,
                "  Skipped client chunks {}",
                totals.skipped_chunks
            );
        }
    }
    text
}

fn unit(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Snapcast => "client chunks",
        Protocol::WfasV2 | Protocol::Rtp => "packets",
    }
}
