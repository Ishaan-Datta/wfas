use crate::{
    diagnostics::Snapshot,
    state::{Output, Runtime, Status},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    env,
    fmt::Write,
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    task::JoinSet,
    time::timeout,
};
use wfas_server::cli::ControlCommand;

const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_MESSAGE_BYTES: u64 = 8192;
const MAX_CONNECTIONS: usize = 16;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "command")]
enum Request {
    Mute,
    Unmute,
    Volume { percent: u8 },
    Status,
    Diagnostics,
    Stop,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "result")]
enum Response {
    Ok,
    Status { status: Status },
    Diagnostics { snapshot: Snapshot },
    Error { message: String },
}

pub fn socket_path(path: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = path {
        return std::path::absolute(path)
            .context("resolve control socket path");
    }
    let runtime_dir = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .context("set XDG_RUNTIME_DIR or pass --socket with a path in a user-owned directory")?;
    Ok(runtime_dir.join("wfas-server.sock"))
}

pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    uid: u32,
    _lock: File,
}

impl Server {
    pub async fn bind(path: PathBuf) -> Result<Self> {
        let parent = path
            .parent()
            .context("control socket needs a parent directory")?;
        let parent_metadata = fs::metadata(parent).with_context(|| {
            format!("read socket directory {}", parent.display())
        })?;
        // SAFETY: geteuid takes no arguments and reads the process's effective UID.
        let uid = unsafe { libc::geteuid() };
        ensure!(
            parent_metadata.is_dir()
                && parent_metadata.uid() == uid
                && parent_metadata.mode() & 0o022 == 0,
            "socket directory {} must be owned by the daemon user and writable only by that user",
            parent.display(),
        );
        let mut lock_path = path.as_os_str().to_owned();
        lock_path.push(".lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(lock_path)
            .with_context(|| format!("open lock for {}", path.display()))?;
        ensure!(
            lock.metadata()?.is_file(),
            "control socket lock must be a regular file"
        );
        lock.try_lock().with_context(|| {
            format!("lock {} (is a daemon already running?)", path.display())
        })?;
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                ensure!(
                    metadata.file_type().is_socket() && metadata.uid() == uid,
                    "control socket path {} is occupied",
                    path.display(),
                );
                match timeout(CONTROL_TIMEOUT, UnixStream::connect(&path)).await
                {
                    Ok(Err(error))
                        if error.kind() == ErrorKind::ConnectionRefused =>
                    {
                        fs::remove_file(&path)
                            .context("remove stale control socket")?;
                    },
                    _ => bail!(
                        "control socket {} is already in use",
                        path.display()
                    ),
                }
            },
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(error) => {
                return Err(error).context("inspect control socket path");
            },
        }
        let listener = UnixListener::bind(&path).with_context(|| {
            format!("bind control socket {}", path.display())
        })?;
        let server = Self {
            listener,
            path,
            uid,
            _lock: lock,
        };
        fs::set_permissions(&server.path, fs::Permissions::from_mode(0o600))
            .context("set control socket permissions")?;
        Ok(server)
    }

    pub async fn run(
        &self,
        runtime: &Runtime,
        outputs: &[Output],
    ) -> Result<()> {
        let outputs = Arc::<[Output]>::from(outputs);
        let mut requests = JoinSet::new();
        loop {
            tokio::select! {
                connection = self.listener.accept() => {
                    let (stream, _) = connection.context("accept control connection")?;
                    if requests.len() < MAX_CONNECTIONS && stream.peer_cred().is_ok_and(|peer| peer.uid() == self.uid) {
                        let runtime = runtime.clone();
                        let outputs = Arc::clone(&outputs);
                        requests.spawn(async move { handle(stream, &runtime, &outputs).await });
                    }
                }
                completed = requests.join_next(), if !requests.is_empty() => {
                    if matches!(completed, Some(Ok(true))) {
                        return Ok(());
                    }
                }
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

async fn handle(
    mut stream: UnixStream,
    runtime: &Runtime,
    outputs: &[Output],
) -> bool {
    let request =
        match timeout(CONTROL_TIMEOUT, read_message(&mut stream)).await {
            Ok(Ok(request)) => request,
            _ => return false,
        };
    let stop = matches!(request, Request::Stop);
    let response = match request {
        Request::Mute => {
            runtime.set_muted(true);
            Response::Ok
        },
        Request::Unmute => {
            runtime.set_muted(false);
            Response::Ok
        },
        Request::Volume { percent } if percent <= 100 => {
            runtime.set_volume(percent);
            Response::Ok
        },
        Request::Volume { .. } => Response::Error {
            message: "volume must be between 0 and 100".into(),
        },
        Request::Status => Response::Status {
            status: runtime.status(outputs),
        },
        Request::Diagnostics => Response::Diagnostics {
            snapshot: Snapshot::read(runtime, outputs),
        },
        Request::Stop => Response::Ok,
    };
    let _ =
        timeout(CONTROL_TIMEOUT, write_message(&mut stream, &response)).await;
    stop
}

async fn read_message<T: DeserializeOwned>(
    stream: &mut UnixStream,
) -> Result<T> {
    let mut data = Vec::new();
    stream
        .take(MAX_MESSAGE_BYTES + 1)
        .read_to_end(&mut data)
        .await?;
    ensure!(
        data.len() as u64 <= MAX_MESSAGE_BYTES,
        "control message exceeds maximum size"
    );
    if data.is_empty() {
        return Err(std::io::Error::from(ErrorKind::UnexpectedEof))
            .context("empty control message");
    }
    serde_json::from_slice(&data).context("decode control message")
}

async fn write_message<T: Serialize>(
    stream: &mut UnixStream,
    message: &T,
) -> Result<()> {
    stream.write_all(&serde_json::to_vec(message)?).await?;
    stream.shutdown().await?;
    Ok(())
}

async fn exchange(path: &Path, request: &Request) -> Result<Option<Response>> {
    let mut stream = match UnixStream::connect(path).await {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        },
        Err(error) => {
            return Err(error)
                .with_context(|| format!("connect to {}", path.display()));
        },
    };
    // SAFETY: geteuid takes no arguments and reads the process's effective UID.
    ensure!(
        stream.peer_cred()?.uid() == unsafe { libc::geteuid() },
        "control socket peer has a different user ID"
    );
    write_message(&mut stream, request).await?;
    read_message(&mut stream).await.map(Some)
}

pub async fn diagnostics(path: &Path) -> Result<Option<Snapshot>> {
    match timeout(CONTROL_TIMEOUT, exchange(path, &Request::Diagnostics)).await
    {
        Ok(Ok(Some(Response::Diagnostics { snapshot }))) => Ok(Some(snapshot)),
        Ok(Ok(None)) | Err(_) => Ok(None),
        Ok(Err(error))
            if error.downcast_ref::<std::io::Error>().is_some_and(
                |error| {
                    matches!(
                        error.kind(),
                        ErrorKind::UnexpectedEof
                            | ErrorKind::BrokenPipe
                            | ErrorKind::ConnectionReset
                    )
                },
            ) =>
        {
            Ok(None)
        },
        Ok(Err(error)) => Err(error),
        Ok(Ok(Some(Response::Error { message }))) => bail!("{message}"),
        Ok(Ok(Some(_))) => bail!("unexpected diagnostics response"),
    }
}

pub async fn command(path: &Path, command: ControlCommand) -> Result<()> {
    let (request, message) = match command {
        ControlCommand::Mute => (Request::Mute, "Muted".into()),
        ControlCommand::Unmute => (Request::Unmute, "Unmuted".into()),
        ControlCommand::Volume { percent } => {
            (Request::Volume { percent }, format!("Volume: {percent}%"))
        },
        ControlCommand::Status { .. } => (Request::Status, String::new()),
        ControlCommand::Stop => (Request::Stop, "Stopping daemon".into()),
    };
    let response = timeout(CONTROL_TIMEOUT, exchange(path, &request))
        .await
        .context("control request timed out")??;
    match (command, response) {
        (
            ControlCommand::Status { json },
            Some(Response::Status { status }),
        ) => print_status(status, json),
        (ControlCommand::Status { json }, None) => {
            print_status(Status::default(), json)
        },
        (_, None) => bail!("daemon is not running at {}", path.display()),
        (_, Some(Response::Error { message })) => bail!("{message}"),
        (ControlCommand::Status { .. }, _)
        | (_, Some(Response::Status { .. } | Response::Diagnostics { .. })) => {
            bail!("unexpected daemon response")
        },
        (_, Some(Response::Ok)) => {
            println!("{message}");
            Ok(())
        },
    }
}

fn print_status(status: Status, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        print!("{}", status_text(&status));
    }
    Ok(())
}

pub fn status_text(status: &Status) -> String {
    if !status.running {
        return "Daemon stopped\n".into();
    }
    let activity = if status.streaming {
        "streaming"
    } else {
        "idle"
    };
    let mut text = format!("Daemon running ({activity})\n");
    if let Some(volume) = status.volume {
        let mute = if status.muted == Some(true) {
            " (muted)"
        } else {
            ""
        };
        let _ = writeln!(text, "Volume: {volume}%{mute}");
    }
    for output in &status.outputs {
        let activity = if output.streaming {
            "streaming"
        } else {
            "idle"
        };
        let _ = writeln!(
            text,
            "{} {} ({activity})",
            output.protocol.label(),
            output.endpoint
        );
        match &output.clients {
            Some(clients) if clients.is_empty() => {
                text.push_str("  No connected clients\n");
            },
            Some(clients) => {
                for peer in clients {
                    let _ = writeln!(text, "  Connected: {peer}");
                }
            },
            None => text.push_str("  Receiver count unavailable\n"),
        }
    }
    text
}
