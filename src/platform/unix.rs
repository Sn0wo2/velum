use std::{
    io,
    os::unix::process::CommandExt,
    process::{Child, Command},
};

use rfd::{MessageButtons, MessageDialog, MessageLevel};

use crate::Level;

pub(crate) const fn attach_parent_console() {}

pub(crate) const fn on_input_desktop() -> bool {
    true
}

pub(crate) fn message_box(level: Level, text: &str) {
    MessageDialog::new()
        .set_level(match level {
            Level::Info => MessageLevel::Info,
            Level::Warning => MessageLevel::Warning,
            Level::Error => MessageLevel::Error,
        })
        .set_title("Velum")
        .set_description(text)
        .set_buttons(MessageButtons::Ok)
        .show();
}

pub(crate) fn detach(command: &mut Command, _escape_job: bool) -> io::Result<Child> {
    command.process_group(0).spawn()
}
