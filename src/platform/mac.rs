use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use objc2::rc::Retained;
use objc2_app_kit::{
    NSScreenSaverWindowLevel, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowSharingType,
};
use tracing::info;
use winit::{
    event_loop::{ActiveEventLoop, EventLoop},
    platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};

use crate::{
    hotkey::Hotkey,
    overlay::{CloseReason, Display, Event},
};

pub(crate) fn event_loop() -> Result<EventLoop<Event>> {
    EventLoop::with_user_event()
        .with_activation_policy(ActivationPolicy::Accessory)
        .with_default_menu(false)
        .build()
        .context("Create event loop")
}

fn ns_window(window: &Window) -> Result<Retained<NSWindow>> {
    let RawWindowHandle::AppKit(handle) = window.window_handle()?.as_raw() else {
        bail!("Unexpected window handle");
    };
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    view.window().context("Overlay view has no window")
}

pub(crate) fn shield(window: &Window) -> Result<()> {
    let ns_window = ns_window(window)?;
    ns_window.setLevel(NSScreenSaverWindowLevel);
    ns_window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    ns_window.setIgnoresMouseEvents(true);
    ns_window.setHidesOnDeactivate(false);
    ensure!(
        ns_window.sharingType() == NSWindowSharingType::None,
        "Window sharing type readback mismatch"
    );
    Ok(())
}

pub(crate) fn cover(window: &Window, display: &Display) -> Result<()> {
    let scale = window
        .available_monitors()
        .find(|monitor| monitor.position() == display.position)
        .map_or(1.0, |monitor| monitor.scale_factor());
    window.set_outer_position(display.position.to_logical::<f64>(scale));
    let _ = window.request_inner_size(display.size.to_logical::<f64>(scale));
    ensure!(
        window.is_visible() != Some(false)
            && window.outer_position().ok() == Some(display.position)
            && window.inner_size() == display.size,
        "Overlay is not visible at its expected bounds"
    );
    shield(window)
}

#[derive(PartialEq)]
pub(crate) struct Topology(Vec<(Display, u64)>);

impl Topology {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "Windows topology queries are fallible"
    )]
    pub(crate) fn read(el: &ActiveEventLoop, report: bool) -> Result<Self> {
        let mut monitors: Vec<_> = el
            .available_monitors()
            .map(|monitor| {
                (
                    Display {
                        position: monitor.position(),
                        size: monitor.size(),
                    },
                    monitor.scale_factor().to_bits(),
                )
            })
            .collect();
        monitors.sort_by_key(|(display, _)| (display.position.x, display.position.y));
        if report {
            for (Display { position, size }, scale) in &monitors {
                info!(
                    "monitor position=({},{}) size={}x{} scale={} eligible",
                    position.x,
                    position.y,
                    size.width,
                    size.height,
                    f64::from_bits(*scale),
                );
            }
        }
        Ok(Self(monitors))
    }

    pub(crate) fn displays(&self) -> Vec<Display> {
        self.0.iter().map(|(display, _)| *display).collect()
    }

    pub(crate) fn matches(&self, el: &ActiveEventLoop) -> bool {
        Self::read(el, false).is_ok_and(|current| current == *self)
    }
}

pub(crate) struct Filter;

impl Filter {
    pub(crate) fn start(
        _: bool,
        _: bool,
        _: &Hotkey,
        _: Instant,
        _: impl Fn(CloseReason) + Send + 'static,
    ) -> Result<Self> {
        bail!("Local input filtering is not supported on macOS")
    }
}
