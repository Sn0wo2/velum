use std::{
    num::NonZeroU32,
    rc::Rc,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy},
    window::{Window, WindowId, WindowLevel},
};

use super::{CloseReason, Display, Event};
use crate::{
    OverlayArgs,
    hotkey::Hotkey,
    platform::{self, Filter, Topology},
    render::Image,
};

const LIFETIME: Duration = Duration::from_secs(60);
const TOPOLOGY_INTERVAL: Duration = Duration::from_millis(250);
const TOPOLOGY_CHANGED: &str =
    "Display topology or DPI changed, or could not be reverified; closing all overlays";

#[derive(Default)]
pub(crate) struct Control {
    pub ready: AtomicBool,
    pub stopped: AtomicBool,
    proxy: OnceLock<EventLoopProxy<Event>>,
}

impl Control {
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(proxy) = self.proxy.get() {
            let _ = proxy.send_event(Event::Stop);
        }
    }
}

struct Overlay {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    pixels: Vec<u32>,
}

impl Overlay {
    fn create(el: &ActiveEventLoop, display: &Display, image: &Image) -> Result<Self> {
        let window = Rc::new(
            el.create_window(
                Window::default_attributes()
                    .with_title("Velum")
                    .with_decorations(false)
                    .with_resizable(false)
                    .with_window_level(WindowLevel::AlwaysOnTop)
                    .with_visible(false)
                    .with_active(false)
                    .with_content_protected(true)
                    .with_position(display.position)
                    .with_inner_size(display.size),
            )
            .context("Create overlay window")?,
        );
        window
            .set_cursor_hittest(false)
            .context("Make overlay click-through")?;
        platform::shield(&window)?;
        let size = window.inner_size();
        let pixels = image
            .render(size.width, size.height)
            .context("Render overlay")?;
        let context = softbuffer::Context::new(window.clone())
            .map_err(|error| anyhow!("Create overlay display context: {error}"))?;
        let mut surface = softbuffer::Surface::new(&context, window.clone())
            .map_err(|error| anyhow!("Create overlay surface: {error}"))?;
        surface
            .resize(
                NonZeroU32::new(size.width).context("Invalid overlay size")?,
                NonZeroU32::new(size.height).context("Invalid overlay size")?,
            )
            .map_err(|error| anyhow!("Resize overlay surface: {error}"))?;
        Ok(Self {
            window,
            surface,
            pixels,
        })
    }

    fn present(&mut self) -> Result<()> {
        let mut buffer = self
            .surface
            .buffer_mut()
            .map_err(|error| anyhow!("Lock overlay surface: {error}"))?;
        ensure!(
            buffer.len() == self.pixels.len(),
            "Overlay surface changed size"
        );
        buffer.copy_from_slice(&self.pixels);
        buffer
            .present()
            .map_err(|error| anyhow!("Present overlay: {error}"))
    }
}

struct Session {
    filter: Option<Filter>,
    _keys: Option<GlobalHotKeyManager>,
    overlays: Vec<Overlay>,
    topology: Topology,
    deadline: Instant,
    next_check: Instant,
    settled: bool,
}

struct App<'a> {
    args: &'a OverlayArgs,
    control: &'a Control,
    proxy: EventLoopProxy<Event>,
    image: Image,
    hotkey: Hotkey,
    session: Option<Session>,
    reason: CloseReason,
    outcome: Option<Result<()>>,
}

impl App<'_> {
    fn start(&self, el: &ActiveEventLoop) -> Result<Session> {
        let topology = Topology::read(el, true)?;
        let displays = topology.displays();
        ensure!(!displays.is_empty(), "No eligible physical desktop sources");
        let mut overlays = Vec::with_capacity(displays.len());
        for display in &displays {
            overlays.push(Overlay::create(el, display, &self.image)?);
        }

        let keys = if self.args.block_local_keyboard {
            None
        } else {
            let manager = GlobalHotKeyManager::new().context("Create hotkey manager")?;
            let hotkey: HotKey = self.hotkey.to_string().parse()?;
            manager
                .register(hotkey)
                .with_context(|| format!("Emergency hotkey {} is unavailable", self.hotkey))?;
            let proxy = self.proxy.clone();
            GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
                if event.state == HotKeyState::Pressed {
                    let _ = proxy.send_event(Event::Hotkey);
                }
            }));
            Some(manager)
        };

        ensure!(
            !self.control.stopped.load(Ordering::SeqCst),
            "Stop was requested before the overlay was shown"
        );
        ensure!(topology.matches(el), TOPOLOGY_CHANGED);
        for (overlay, display) in overlays.iter_mut().zip(&displays) {
            overlay.window.set_visible(true);
            platform::cover(&overlay.window, display)?;
            overlay.present()?;
        }
        ensure!(
            platform::on_input_desktop(),
            "Overlay is not on the input desktop"
        );
        ensure!(
            !self.control.stopped.load(Ordering::SeqCst),
            "Stop was requested before the overlay was shown"
        );

        let started = Instant::now();
        let deadline = started + LIFETIME;
        let filtering = self.args.block_local_keyboard || self.args.block_local_mouse;
        let filter = if filtering {
            let proxy = self.proxy.clone();
            let filter = Filter::start(
                self.args.block_local_keyboard,
                self.args.block_local_mouse,
                &self.hotkey,
                deadline,
                move |reason| {
                    let _ = proxy.send_event(Event::Input(reason));
                },
            )?;
            ensure!(
                Instant::now() < deadline,
                "Input hooks started after the deadline"
            );
            Some(filter)
        } else {
            None
        };

        ensure!(topology.matches(el), TOPOLOGY_CHANGED);
        self.control.ready.store(true, Ordering::SeqCst);
        Ok(Session {
            filter,
            _keys: keys,
            overlays,
            topology,
            deadline,
            next_check: started + TOPOLOGY_INTERVAL,
            settled: false,
        })
    }

    fn close(&mut self, el: &ActiveEventLoop, reason: CloseReason) {
        self.control.ready.store(false, Ordering::SeqCst);
        if self.outcome.is_none() {
            self.outcome = Some(Ok(()));
            self.reason = reason;
        }
        el.exit();
    }

    fn fail(&mut self, el: &ActiveEventLoop, error: anyhow::Error) {
        self.control.ready.store(false, Ordering::SeqCst);
        if self.outcome.is_none() {
            self.outcome = Some(Err(error));
        }
        el.exit();
    }

    fn topology_failure(&mut self, el: &ActiveEventLoop) {
        if self.reason != CloseReason::None {
            self.reason = CloseReason::Topology;
        }
        self.fail(el, anyhow!(TOPOLOGY_CHANGED));
    }
}

impl ApplicationHandler<Event> for App<'_> {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.session.is_some() || self.outcome.is_some() {
            return;
        }
        match self.start(el) {
            Ok(session) => {
                self.reason = CloseReason::Unexpected;
                self.session = Some(session);
            }
            Err(error) => self.fail(el, error),
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, event: Event) {
        if self.session.is_none() || self.outcome.is_some() {
            return;
        }
        match event {
            Event::Hotkey => self.close(el, CloseReason::Hotkey),
            Event::Input(reason) => self.close(el, reason),
            Event::Stop => self.close(el, CloseReason::Stopped),
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.outcome.is_some() {
            return;
        }
        match event {
            WindowEvent::CloseRequested => self.close(el, CloseReason::Unexpected),
            WindowEvent::ScaleFactorChanged { .. }
                if self.session.as_ref().is_some_and(|session| session.settled) =>
            {
                self.topology_failure(el);
            }
            WindowEvent::RedrawRequested => {
                let presented = self
                    .session
                    .as_mut()
                    .and_then(|session| session.overlays.iter_mut().find(|o| o.window.id() == id))
                    .map_or(Ok(()), Overlay::present);
                if let Err(error) = presented {
                    self.fail(el, error);
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.outcome.is_some() {
            return;
        }
        let stopped = self.control.stopped.load(Ordering::SeqCst);
        let Some(session) = &mut self.session else {
            return;
        };
        session.settled = true;
        if stopped {
            return self.close(el, CloseReason::Stopped);
        }
        let now = Instant::now();
        if session.filter.is_some() && now >= session.deadline {
            return self.close(el, CloseReason::Timeout);
        }
        if now >= session.next_check {
            if !session.topology.matches(el) {
                return self.topology_failure(el);
            }
            session.next_check = Instant::now() + TOPOLOGY_INTERVAL;
        }
        el.set_control_flow(ControlFlow::WaitUntil(if session.filter.is_some() {
            session.deadline.min(session.next_check)
        } else {
            session.next_check
        }));
    }
}

pub(crate) fn run(args: &OverlayArgs, control: &Control) -> (CloseReason, Result<()>) {
    let prepared = (|| {
        let image = match &args.image {
            Some(path) => Image::load(path)?,
            None => Image::pattern()?,
        };
        let event_loop = platform::event_loop()?;
        let _ = control.proxy.set(event_loop.create_proxy());
        Ok((image, event_loop))
    })();
    let (image, event_loop) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => return (CloseReason::None, Err(error)),
    };
    let mut app = App {
        args,
        control,
        proxy: event_loop.create_proxy(),
        image,
        hotkey: args.exit_hotkey.unwrap_or_default(),
        session: None,
        reason: CloseReason::None,
        outcome: None,
    };
    let looped = event_loop
        .run_app(&mut app)
        .context("Run overlay event loop");
    (app.reason, app.outcome.unwrap_or(Ok(())).and(looped))
}

pub(crate) fn list_displays() -> Result<()> {
    struct Lister(Option<Result<usize>>);

    impl ApplicationHandler<Event> for Lister {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            self.0 = Some(Topology::read(el, true).map(|topology| topology.displays().len()));
            el.exit();
        }

        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    }

    let mut lister = Lister(None);
    platform::event_loop()?
        .run_app(&mut lister)
        .context("Run display query")?;
    let count = lister.0.context("Display query did not run")??;
    println!("{count} eligible desktop source(s).");
    Ok(())
}
