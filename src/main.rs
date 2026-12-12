#![windows_subsystem = "windows"]
#![cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]

mod glass;
mod hotkey;
mod logging;
#[cfg(any(windows, target_os = "macos"))]
mod managed;
#[cfg(any(windows, target_os = "macos"))]
mod overlay;
mod platform;
mod render;

use std::{ffi::OsStr, path::PathBuf, process::ExitCode, time::Duration};

use clap::{Args, Parser, Subcommand, ValueEnum};
use tracing::{error, warn};

use crate::{hotkey::Hotkey, render::Image};

const IPC_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Parser)]
#[command(
    version,
    about = "Capture-excluded privacy overlay for Sunshine hosts. Without a subcommand, starts the overlay in the background.",
    args_conflicts_with_subcommands = true,
    flatten_help = true,
    after_help = r#"Examples:
  velum --block-local-keyboard --block-local-mouse   Sunshine prep-cmd "do"
  velum stop                                         Sunshine prep-cmd "undo"
  velum list-displays

Notes:
  Formats: PNG, JPEG, BMP, GIF, TIFF, ICO, WebP (first frame), SVG (static; embedded PNG/JPEG/WebP only).
  The overlay stays until stop or the exit hotkey; blocking input also closes it after 60 seconds.
  Blocking input is Windows-only and affects physical input only: injected input passes, virtual HID input may be blocked.
  RUST_LOG sets the log level of terminal commands (default: warn,velum=info)."#
)]
struct Cli {
    #[command(flatten)]
    args: OverlayArgs,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Stop the managed background overlay
    Stop,
    /// List desktop sources and their overlay eligibility
    ListDisplays,
    /// Decode an image without showing it
    CheckImage {
        /// Image file to decode
        image: PathBuf,
    },
    /// Embed a PNG/JPEG/WebP wallpaper into the privacy-glass SVG template
    Glass {
        /// Wallpaper to embed (PNG, JPEG or WebP; at most 64 MiB)
        #[arg(display_order = 1)]
        wallpaper: PathBuf,
        /// SVG file to write
        #[arg(display_order = 2)]
        output: PathBuf,
    },
    /// Validate an exit hotkey without registering it
    CheckHotkey {
        /// Hotkey to validate, e.g. Ctrl+Alt+Shift+F11
        #[arg(value_parser = Hotkey::parse)]
        chord: Hotkey,
    },
    #[command(hide = true)]
    Worker(OverlayArgs),
    #[command(hide = true)]
    Notice {
        #[arg(long, value_enum)]
        level: Level,
        text: String,
    },
}

#[derive(Args)]
struct OverlayArgs {
    /// Block physical keyboard input; the overlay closes after 60 seconds
    #[arg(long)]
    pub block_local_keyboard: bool,
    /// Block physical mouse input; the overlay closes after 60 seconds
    #[arg(long)]
    pub block_local_mouse: bool,
    /// Exit hotkey [default: Ctrl+Alt+Shift+F11]: two or more of Ctrl, Alt, Shift plus F1-F11;
    /// A-Z and 0-9 need all three modifiers; Alt+F4 is reserved
    #[arg(long, value_name = "CHORD", value_parser = Hotkey::parse)]
    pub exit_hotkey: Option<Hotkey>,
    /// Absolute path of the overlay image; the built-in test pattern is shown when omitted
    pub image: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Level {
    Info,
    Warning,
    Error,
}

fn notify(level: Level, text: &str) {
    let Some(level) = level.to_possible_value() else {
        return;
    };
    let args = [
        OsStr::new("notice"),
        OsStr::new("--level"),
        OsStr::new(level.get_name()),
        OsStr::new(text),
    ];
    if let Err(error) = platform::spawn(&args, true) {
        warn!("Launch overlay notice: {error:#}");
    }
}

fn startup_notice() {
    notify(
        Level::Error,
        "Privacy overlay failed to start. Check the image and host settings.",
    );
}

#[cfg(not(any(windows, target_os = "macos")))]
fn unsupported() -> anyhow::Result<()> {
    anyhow::bail!("Capture exclusion is unavailable on this platform")
}

fn main() -> ExitCode {
    if !matches!(
        std::env::args_os()
            .nth(1)
            .as_deref()
            .and_then(OsStr::to_str),
        Some("worker" | "notice")
    ) {
        platform::attach_parent_console();
    }
    let cli = Cli::parse();
    let _log = logging::init(cli.command.as_ref());
    let result = match cli.command {
        #[cfg(any(windows, target_os = "macos"))]
        None => {
            let result = managed::start(&cli.args);
            if result.is_err() {
                startup_notice();
            }
            result
        }
        #[cfg(any(windows, target_os = "macos"))]
        Some(Command::Stop) => managed::stop(),
        #[cfg(any(windows, target_os = "macos"))]
        Some(Command::Worker(args)) => managed::worker(&args),
        #[cfg(any(windows, target_os = "macos"))]
        Some(Command::ListDisplays) => overlay::list_displays(),
        #[cfg(not(any(windows, target_os = "macos")))]
        None => {
            startup_notice();
            unsupported()
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        Some(Command::Stop | Command::Worker(_) | Command::ListDisplays) => unsupported(),
        Some(Command::CheckImage { image }) => Image::load(&image).map(|image| {
            let (width, height) = image.size();
            println!("Image decoded: {width} x {height}.");
        }),
        Some(Command::Glass { wallpaper, output }) => {
            glass::generate(&wallpaper, &output).map(|()| println!("Wrote {}.", output.display()))
        }
        Some(Command::CheckHotkey { chord }) => {
            println!("Valid exit hotkey: {chord} (availability not checked).");
            Ok(())
        }
        Some(Command::Notice { level, text }) => {
            platform::message_box(level, &text);
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
