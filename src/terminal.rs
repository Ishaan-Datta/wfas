use anyhow::{Result, ensure};
use std::io::{self, IsTerminal, Write};
use tokio::signal::unix::{SignalKind, signal};

pub struct Screen;

impl Screen {
    pub fn open() -> Result<Self> {
        ensure!(
            io::stdout().is_terminal(),
            "this command requires a terminal"
        );
        let screen = Self;
        let mut out = io::stdout().lock();
        out.write_all(b"\x1b[?1049h\x1b[?25l")?;
        out.flush()?;
        Ok(screen)
    }

    pub fn render(&self, frame: &str) -> Result<()> {
        let mut out = io::stdout().lock();
        write!(out, "\x1b[H\x1b[J{frame}")?;
        out.flush()?;
        Ok(())
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let mut out = io::stdout().lock();
        let _ = out.write_all(b"\x1b[?25h\x1b[?1049l");
        let _ = out.flush();
    }
}

pub async fn interrupt() -> Result<()> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = interrupt.recv() => (),
        _ = terminate.recv() => (),
    }
    Ok(())
}
