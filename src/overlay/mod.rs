mod window;

use winit::dpi::{PhysicalPosition, PhysicalSize};

pub(crate) use window::{Control, list_displays, run};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CloseReason {
    None,
    Hotkey,
    Timeout,
    Unexpected,
    Topology,
    Stopped,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Display {
    pub position: PhysicalPosition<i32>,
    pub size: PhysicalSize<u32>,
}

#[derive(Debug)]
pub(crate) enum Event {
    Hotkey,
    Input(CloseReason),
    Stop,
}
