use acta::{Config, Format, Formatter, TracingGuard, Writer};
use tracing::{Level, level_filters::LevelFilter};
use tracing_subscriber::EnvFilter;

use crate::Command;

pub(crate) fn init(command: Option<&Command>) -> Option<TracingGuard> {
    if matches!(command, Some(Command::Worker(_) | Command::Notice { .. })) {
        return None;
    }
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn,velum=info"));
    let writers = [
        Writer::stdout().with_levels([Level::INFO, Level::DEBUG, Level::TRACE]),
        Writer::stderr().with_levels([Level::ERROR, Level::WARN]),
    ]
    .map(|writer| {
        writer
            .with_format(Format::Compact(
                Formatter::new()
                    .with_time_format("%H:%M:%S")
                    .with_show_path(false),
            ))
            .with_stacktrace(LevelFilter::OFF)
    });
    acta::init(
        Config::builder()
            .with_filter(filter)
            .with_writers(writers)
            .build(),
    )
    .inspect_err(|error| eprintln!("Initialize logging: {error}"))
    .ok()
}
