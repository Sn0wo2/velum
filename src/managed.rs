use std::{
    ffi::OsStr,
    fs::{File, TryLockError},
    io::{self, BufRead, BufReader, ErrorKind, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use interprocess::local_socket::{ListenerOptions, Name, Stream, prelude::*};
use tracing::warn;

use crate::{
    IPC_TIMEOUT, Level, OverlayArgs, notify,
    overlay::{self, CloseReason, Control},
    platform,
};

const POLL: Duration = Duration::from_millis(50);

fn user() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
}

fn socket() -> io::Result<Name<'static>> {
    #[cfg(windows)]
    return format!("velum-{}", user())
        .to_ns_name::<interprocess::local_socket::GenericNamespaced>();
    #[cfg(unix)]
    return std::env::temp_dir()
        .join(format!("velum-{}.sock", user()))
        .to_fs_name::<interprocess::local_socket::GenericFilePath>();
}

fn lock(name: &str, timeout: Duration) -> Result<Option<File>> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(std::env::temp_dir().join(format!("velum-{}-{name}.lock", user())))
        .with_context(|| format!("Open {name} lock"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => thread::sleep(POLL),
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("Acquire {name} lock"));
            }
        }
    }
}

struct Connection {
    stream: Arc<Stream>,
    lines: mpsc::Receiver<String>,
}

impl Connection {
    fn open() -> Result<Option<Self>> {
        let stream = match Stream::connect(socket()?) {
            Ok(stream) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error).context("Connect to overlay worker"),
        };
        let stream = Arc::new(stream);
        let recv = stream.clone();
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(&*recv).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Some(Self { stream, lines }))
    }

    fn ask(&self, command: &str) -> Result<Option<String>> {
        writeln!(&*self.stream, "{command}").context("Send to overlay worker")?;
        match self.lines.recv_timeout(IPC_TIMEOUT) {
            Ok(line) => Ok(Some(line)),
            Err(RecvTimeoutError::Disconnected) => Ok(None),
            Err(RecvTimeoutError::Timeout) => bail!("Overlay worker did not reply"),
        }
    }

    fn closed(&self) -> bool {
        let deadline = Instant::now() + IPC_TIMEOUT;
        loop {
            match self
                .lines
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(_) => {}
                Err(RecvTimeoutError::Disconnected) => return true,
                Err(RecvTimeoutError::Timeout) => return false,
            }
        }
    }
}

const fn is_default(args: &OverlayArgs) -> bool {
    args.exit_hotkey.is_none()
        && !args.block_local_keyboard
        && !args.block_local_mouse
        && args.image.is_none()
}

fn ensure_input_desktop() -> Result<()> {
    ensure!(
        platform::on_input_desktop(),
        "Run velum in the signed-in user's interactive desktop, not from a service or another session"
    );
    Ok(())
}

fn close_notice(reason: CloseReason) {
    let (level, text) = match reason {
        CloseReason::Hotkey => (Level::Info, "Privacy overlay closed by hotkey."),
        CloseReason::Timeout => (
            Level::Warning,
            "Privacy overlay closed: 60-second safety limit.",
        ),
        CloseReason::Topology => (
            Level::Warning,
            "Privacy overlay closed: display topology or DPI changed or could not be verified.",
        ),
        CloseReason::Stopped => (Level::Info, "Privacy overlay stopped."),
        CloseReason::None | CloseReason::Unexpected => {
            (Level::Error, "Privacy overlay closed unexpectedly.")
        }
    };
    notify(level, text);
}

pub(crate) fn start(args: &OverlayArgs) -> Result<()> {
    if let Some(image) = &args.image {
        ensure!(image.is_absolute(), "Expected an absolute image file path");
        ensure!(
            image.is_file(),
            "Expected an existing image file: {}",
            image.display()
        );
    }
    ensure_input_desktop()?;
    let _control =
        lock("controller", IPC_TIMEOUT)?.context("Acquire controller lock: timed out")?;
    if let Some(worker) = Connection::open()? {
        if is_default(args) && worker.ask("query")?.as_deref() == Some("reusable") {
            return Ok(());
        }
        bail!("Run stop before changing the active overlay configuration");
    }
    lock("worker", IPC_TIMEOUT)?.context("The previous overlay worker is still exiting")?;

    let hotkey = args.exit_hotkey.unwrap_or_default().to_string();
    let mut command = vec![OsStr::new("worker")];
    if args.block_local_keyboard {
        command.push(OsStr::new("--block-local-keyboard"));
    }
    if args.block_local_mouse {
        command.push(OsStr::new("--block-local-mouse"));
    }
    if args.exit_hotkey.is_some() {
        command.extend([OsStr::new("--exit-hotkey"), OsStr::new(&hotkey)]);
    }
    if let Some(image) = &args.image {
        command.push(image.as_os_str());
    }
    let mut process = platform::spawn(&command, false).context("Launch overlay worker")?;
    let deadline = Instant::now() + IPC_TIMEOUT;
    while Instant::now() < deadline {
        ensure!(
            !process.exited(Duration::ZERO),
            "Overlay worker exited before readiness. Use list-displays, verify the image with check-image if supplied, and check that the emergency hotkey is available"
        );
        if let Ok(Some(worker)) = Connection::open()
            && worker.ask("accept").ok().flatten().as_deref() == Some("accepted")
        {
            if args.block_local_keyboard || args.block_local_mouse {
                println!("Input filtering enabled for up to 60 seconds.");
            }
            println!("Use stop or press {hotkey} on the host to close the overlay.");
            return Ok(());
        }
        thread::sleep(POLL);
    }
    if let Ok(Some(worker)) = Connection::open()
        && let Err(error) = worker.ask("stop")
    {
        warn!("Cancel overlay worker: {error:#}");
    }
    if !process.exited(Duration::from_millis(250)) {
        if let Err(error) = process.kill() {
            warn!("{error:#}");
        }
        if !process.exited(IPC_TIMEOUT) {
            warn!("Overlay worker termination was not confirmed.");
        }
    }
    bail!("Wait for overlay readiness: timed out")
}

pub(crate) fn stop() -> Result<()> {
    let Some(_control) = lock("controller", 3 * IPC_TIMEOUT)? else {
        if let Ok(Some(worker)) = Connection::open()
            && worker.ask("stop").is_ok()
        {
            warn!(
                "Stop was signaled, but another command still holds the controller; shutdown was not confirmed.",
            );
        }
        bail!(
            "Acquire controller lock: timed out; retry stop or press the configured exit hotkey on the overlay desktop"
        );
    };
    let Some(worker) = Connection::open()? else {
        println!("No managed overlay for this user.");
        return Ok(());
    };
    ensure!(
        worker.ask("stop")?.is_none() || worker.closed(),
        "Stop was signaled but shutdown was not confirmed; try the exit hotkey on the overlay desktop"
    );
    println!("Managed overlay stopped.");
    Ok(())
}

struct Worker {
    control: Control,
    accepted: AtomicBool,
    custom: bool,
}

impl Worker {
    fn reply(&self, command: &str) -> &'static str {
        let ready = self.control.ready.load(Ordering::SeqCst);
        match command {
            "stop" => {
                self.control.stop();
                "stopping"
            }
            _ if self.control.stopped.load(Ordering::SeqCst) => "stopping",
            _ if !ready => "starting",
            "accept" => {
                self.accepted.store(true, Ordering::SeqCst);
                "accepted"
            }
            "query" if self.custom => "custom",
            "query" => "reusable",
            _ => "unknown",
        }
    }

    fn serve(&self, stream: Stream) {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            return;
        }
        let command = line.trim_end();
        if writeln!(reader.get_mut(), "{}", self.reply(command)).is_ok() && command == "stop" {
            let _ = io::copy(&mut reader, &mut io::sink());
        }
    }
}

pub(crate) fn worker(args: &OverlayArgs) -> Result<()> {
    let _lock = lock("worker", Duration::ZERO)?.context("Another overlay worker is running")?;
    let listener = ListenerOptions::new()
        .name(socket()?)
        .try_overwrite(true)
        .create_sync()
        .context("Create worker socket")?;
    let worker = Arc::new(Worker {
        control: Control::default(),
        accepted: AtomicBool::new(false),
        custom: !is_default(args),
    });
    let server = worker.clone();
    thread::spawn(move || {
        for stream in listener.incoming().filter_map(Result::ok) {
            let server = server.clone();
            thread::spawn(move || server.serve(stream));
        }
    });
    ensure_input_desktop()?;
    let (reason, result) = overlay::run(args, &worker.control);
    if reason != CloseReason::None {
        let deadline = Instant::now() + IPC_TIMEOUT;
        while Instant::now() < deadline {
            if worker.accepted.load(Ordering::SeqCst)
                || worker.control.stopped.load(Ordering::SeqCst)
            {
                close_notice(reason);
                break;
            }
            thread::sleep(POLL);
        }
    }
    result
}
