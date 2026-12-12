use std::{
    cell::RefCell,
    collections::{BTreeMap, btree_map::Entry},
    io,
    os::windows::process::CommandExt,
    process::{Child, Command},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use tracing::info;
use windows::{
    Win32::{
        Devices::Display::*,
        Foundation::{
            COLORREF, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE,
            HANDLE, HWND, LPARAM, LRESULT, RECT, WAIT_FAILED, WAIT_OBJECT_0, WPARAM,
        },
        Graphics::Gdi::{
            DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_BOOT,
            DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_PATH,
            DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_SYSTEM,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
            FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType, OPEN_EXISTING,
        },
        System::{
            Console::{
                ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE,
                STD_OUTPUT_HANDLE, SetStdHandle,
            },
            LibraryLoader::GetModuleHandleW,
            StationsAndDesktops::{
                DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetProcessWindowStation,
                GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop, UOI_FLAGS, UOI_NAME,
                USEROBJECTFLAGS,
            },
            Threading::{
                CREATE_BREAKAWAY_FROM_JOB, CreateEventW, DETACHED_PROCESS, GetCurrentThreadId,
                SetEvent,
            },
        },
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, MAPVK_VSC_TO_VK_EX, MapVirtualKeyW, VIRTUAL_KEY, VK_BACK,
                VK_CONTROL, VK_LBUTTON, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MBUTTON,
                VK_MENU, VK_RBUTTON, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
                VK_XBUTTON1, VK_XBUTTON2,
            },
            WindowsAndMessaging::{
                CallNextHookEx, GWL_EXSTYLE, GetWindowDisplayAffinity, GetWindowLongPtrW,
                GetWindowRect, HC_ACTION, HWND_TOPMOST, IsWindowVisible, KBDLLHOOKSTRUCT,
                LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, LLMHF_INJECTED, LWA_ALPHA, MB_ICONERROR,
                MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MSG,
                MSLLHOOKSTRUCT, MWMO_INPUTAVAILABLE, MessageBoxW, MsgWaitForMultipleObjectsEx,
                PM_REMOVE, PeekMessageW, PostThreadMessageW, QS_ALLINPUT, SWP_FRAMECHANGED,
                SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowLongPtrW,
                SetWindowPos, SetWindowsHookExW, WDA_EXCLUDEFROMCAPTURE, WH_KEYBOARD_LL,
                WH_MOUSE_LL, WM_LBUTTONUP, WM_MBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_XBUTTONUP,
                WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_EX_TRANSPARENT, WSF_VISIBLE, XBUTTON1,
            },
        },
    },
    core::{HSTRING, Owned, PCWSTR, w},
};
use winit::{
    dpi::{PhysicalPosition, PhysicalSize},
    event_loop::{ActiveEventLoop, EventLoop},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};

use crate::{
    IPC_TIMEOUT, Level,
    hotkey::{Hotkey, Modifiers},
    overlay::{CloseReason, Display, Event},
};

const MOUSE_BUTTONS: [VIRTUAL_KEY; 5] =
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2];

pub(crate) fn attach_parent_console() {
    let streams = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|id| {
        let redirected = unsafe { GetStdHandle(id) }.ok().filter(|&handle| {
            matches!(
                unsafe { GetFileType(handle) },
                FILE_TYPE_DISK | FILE_TYPE_PIPE
            )
        });
        (id, redirected)
    });
    if streams.iter().all(|(_, redirected)| redirected.is_some())
        || unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_err()
    {
        return;
    }
    let console = unsafe {
        CreateFileW(
            w!("CONOUT$"),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .ok();
    for (id, redirected) in streams {
        if let Some(handle) = redirected.or(console) {
            let _ = unsafe { SetStdHandle(id, handle) };
        }
    }
}

pub(crate) fn on_input_desktop() -> bool {
    let name = |handle: HANDLE| {
        let mut name = [0_u16; 256];
        unsafe {
            GetUserObjectInformationW(
                handle,
                UOI_NAME,
                Some(name.as_mut_ptr().cast()),
                size_of_val(&name) as u32,
                None,
            )
        }
        .ok()
        .map(|()| name)
    };
    unsafe {
        let mut flags = USEROBJECTFLAGS::default();
        let visible = GetProcessWindowStation().is_ok_and(|station| {
            GetUserObjectInformationW(
                HANDLE(station.0),
                UOI_FLAGS,
                Some((&raw mut flags).cast()),
                size_of::<USEROBJECTFLAGS>() as u32,
                None,
            )
            .is_ok()
        }) && flags.dwFlags & WSF_VISIBLE as u32 != 0;
        let Ok(input) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
        else {
            return false;
        };
        let input = Owned::new(input);
        visible
            && GetThreadDesktop(GetCurrentThreadId()).is_ok_and(|thread| {
                name(HANDLE(input.0)).is_some_and(|input| name(HANDLE(thread.0)) == Some(input))
            })
    }
}

pub(crate) fn message_box(level: Level, text: &str) {
    if !on_input_desktop() {
        return;
    }
    let icon = match level {
        Level::Info => MB_ICONINFORMATION,
        Level::Warning => MB_ICONWARNING,
        Level::Error => MB_ICONERROR,
    };
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            w!("Velum"),
            MB_OK | icon | MB_SETFOREGROUND | MB_TOPMOST,
        )
    };
}

fn millis(duration: Duration) -> u32 {
    duration.as_millis().try_into().unwrap_or(u32::MAX)
}

pub(crate) fn detach(command: &mut Command, escape_job: bool) -> io::Result<Child> {
    command.inherit_handles(false);
    if escape_job
        && let Ok(child) = command
            .creation_flags((DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB).0)
            .spawn()
    {
        return Ok(child);
    }
    command.creation_flags(DETACHED_PROCESS.0).spawn()
}

pub(crate) fn event_loop() -> Result<EventLoop<Event>> {
    EventLoop::with_user_event()
        .build()
        .context("Create event loop")
}

fn hwnd(window: &Window) -> Result<HWND> {
    match window.window_handle()?.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as _)),
        _ => bail!("Unexpected window handle"),
    }
}

fn ex_style(hwnd: HWND) -> u32 {
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 }
}

fn ensure_excluded(hwnd: HWND) -> Result<()> {
    let mut affinity = 0;
    unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.context("GetWindowDisplayAffinity")?;
    ensure!(
        affinity == WDA_EXCLUDEFROMCAPTURE.0,
        "WDA_EXCLUDEFROMCAPTURE readback mismatch"
    );
    Ok(())
}

pub(crate) fn shield(window: &Window) -> Result<()> {
    let hwnd = hwnd(window)?;
    let style = (ex_style(hwnd)
        | (WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW
            | WS_EX_TOPMOST)
            .0)
        & !WS_EX_APPWINDOW.0;
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style as isize);
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)
    }
    .context("SetLayeredWindowAttributes")?;
    ensure_excluded(hwnd)
}

const fn rect(display: &Display) -> RECT {
    RECT {
        left: display.position.x,
        top: display.position.y,
        right: display.position.x + display.size.width as i32,
        bottom: display.position.y + display.size.height as i32,
    }
}

pub(crate) fn cover(window: &Window, display: &Display) -> Result<()> {
    let hwnd = hwnd(window)?;
    let bounds = rect(display);
    unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            bounds.left,
            bounds.top,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        )
    }
    .context("SetWindowPos")?;
    let required = (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST).0;
    let mut actual = RECT::default();
    ensure!(
        unsafe { IsWindowVisible(hwnd).as_bool() && GetWindowRect(hwnd, &mut actual).is_ok() }
            && actual == bounds
            && ex_style(hwnd) & required == required,
        "Overlay is not visible at its expected bounds"
    );
    ensure_excluded(hwnd)
}

type DisplayId = (i32, u32, u32);

#[derive(PartialEq)]
struct Source {
    bounds: RECT,
    physical: u32,
    excluded: u32,
}

#[derive(PartialEq)]
pub(crate) struct Topology {
    sources: BTreeMap<DisplayId, Source>,
    paths: Vec<(DisplayId, DisplayId, i32, &'static str, String)>,
}

const fn physical_connector(technology: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY) -> bool {
    matches!(
        technology,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HD15
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SVIDEO
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_COMPOSITE_VIDEO
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_COMPONENT_VIDEO
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DVI
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_D_JPN
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SDI
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EXTERNAL
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SDTVDONGLE
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_USB_TUNNEL
    )
}

const fn intersects(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

impl Topology {
    pub(crate) fn read(_: &ActiveEventLoop, report: bool) -> Result<Self> {
        let (mut paths, mut modes) = (Vec::new(), Vec::new());
        let mut status = ERROR_INSUFFICIENT_BUFFER;
        for _ in 0..5 {
            let (mut path_count, mut mode_count) = (0, 0);
            status = unsafe {
                GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
            };
            if status != ERROR_SUCCESS {
                break;
            }
            paths.resize(path_count as usize, Default::default());
            modes.resize(mode_count as usize, Default::default());
            status = unsafe {
                QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut path_count,
                    paths.as_mut_ptr(),
                    &mut mode_count,
                    modes.as_mut_ptr(),
                    None,
                )
            };
            if status != ERROR_INSUFFICIENT_BUFFER {
                paths.truncate(path_count as usize);
                modes.truncate(mode_count as usize);
                break;
            }
        }
        status.ok().context("Query active display topology")?;

        let mut topology = Self {
            sources: BTreeMap::new(),
            paths: Vec::new(),
        };
        for path in &paths {
            let (source, target) = (&path.sourceInfo, &path.targetInfo);
            let source_id = (
                source.adapterId.HighPart,
                source.adapterId.LowPart,
                source.id,
            );
            let target_id = (
                target.adapterId.HighPart,
                target.adapterId.LowPart,
                target.id,
            );
            let mode = modes
                .get(unsafe { source.Anonymous.modeInfoIdx } as usize)
                .context("Active display source has no desktop mode; cannot verify coverage")?;
            ensure!(
                mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                    && mode.id == source.id
                    && mode.adapterId == source.adapterId,
                "Active display source has an inconsistent desktop mode"
            );
            let desktop = unsafe { mode.Anonymous.sourceMode };
            let bounds = (|| {
                let (width, height) = (
                    i32::try_from(desktop.width).ok()?,
                    i32::try_from(desktop.height).ok()?,
                );
                (width > 0 && height > 0).then_some(RECT {
                    left: desktop.position.x,
                    top: desktop.position.y,
                    right: desktop.position.x.checked_add(width)?,
                    bottom: desktop.position.y.checked_add(height)?,
                })
            })()
            .context("Active display source has invalid desktop bounds")?;
            let group = match topology.sources.entry(source_id) {
                Entry::Occupied(entry) => {
                    ensure!(
                        entry.get().bounds == bounds,
                        "Clone paths disagree on desktop bounds"
                    );
                    entry.into_mut()
                }
                Entry::Vacant(entry) => entry.insert(Source {
                    bounds,
                    physical: 0,
                    excluded: 0,
                }),
            };

            let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                    adapterId: target.adapterId,
                    id: target.id,
                },
                ..Default::default()
            };
            let name_status = unsafe { DisplayConfigGetDeviceInfo(&mut name.header) };
            let named = name_status == ERROR_SUCCESS.0 as i32;
            let name_flags = unsafe { name.flags.Anonymous.value };
            let (name_forced, edid_valid) = (name_flags & 2 != 0, name_flags & 4 != 0);
            let device_path_len = name
                .monitorDevicePath
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(0);
            let forced = DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_BOOT
                | DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_PATH
                | DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_SYSTEM;
            let physical = target.targetAvailable.as_bool()
                && target.statusFlags & forced == 0
                && physical_connector(target.outputTechnology)
                && named
                && (!name_forced || edid_valid)
                && device_path_len > 0
                && name.outputTechnology == target.outputTechnology;
            let virtual_output = target.outputTechnology
                == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL
                || (named
                    && name.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL);
            if physical {
                group.physical += 1;
            } else {
                group.excluded += 1;
            }
            let classification = if physical {
                "physical"
            } else if virtual_output {
                "indirect virtual"
            } else {
                "unverified"
            };
            if report {
                info!(
                    "source={:08x}:{:08x}/{} target={:08x}:{:08x}/{} technology={} available={} status={:#x} \
                     target-name-result={name_status} named-technology={} forced-name={} device-path={} edid={} \
                     classification={classification}",
                    source_id.0,
                    source_id.1,
                    source_id.2,
                    target_id.0,
                    target_id.1,
                    target_id.2,
                    target.outputTechnology.0,
                    target.targetAvailable.as_bool(),
                    target.statusFlags,
                    if named { name.outputTechnology.0 } else { -1 },
                    u8::from(name_forced),
                    if device_path_len > 0 {
                        "present"
                    } else {
                        "missing"
                    },
                    u8::from(edid_valid),
                );
            }
            topology.paths.push((
                source_id,
                target_id,
                target.outputTechnology.0,
                classification,
                if named {
                    String::from_utf16_lossy(&name.monitorDevicePath[..device_path_len])
                } else {
                    String::new()
                },
            ));
        }
        topology.paths.sort();
        Ok(topology)
    }

    pub(crate) fn displays(&self) -> Vec<Display> {
        self.sources
            .iter()
            .filter_map(|(id, source)| {
                let exclusion = if source.physical == 0 {
                    Some("excluded: no verified physical target")
                } else if source.excluded > 0 {
                    Some("excluded: mixed clone group")
                } else if self.sources.iter().any(|(other, s)| other != id && intersects(&source.bounds, &s.bounds)) {
                    Some("excluded: overlaps another desktop source")
                } else {
                    None
                };
                let decision = exclusion.unwrap_or("eligible");
                let RECT { left, top, right, bottom } = source.bounds;
                info!(
                    "source={:08x}:{:08x}/{} bounds=({left},{top})-({right},{bottom}) physical={} excluded={} {decision}",
                    id.0, id.1, id.2, source.physical, source.excluded,
                );
                exclusion.is_none().then(|| Display {
                    position: PhysicalPosition::new(left, top),
                    size: PhysicalSize::new((right - left) as u32, (bottom - top) as u32),
                })
            })
            .collect()
    }

    pub(crate) fn matches(&self, el: &ActiveEventLoop) -> bool {
        Self::read(el, false).is_ok_and(|current| current == *self)
    }
}

const RELEASED: Modifiers = Modifiers {
    ctrl: false,
    alt: false,
    shift: false,
};

struct Keyboard {
    exit: (Modifiers, u16),
    down: [bool; 256],
    held: [bool; 256],
    exit_requested: bool,
}

thread_local! {
    static KEYBOARD: RefCell<Keyboard> = const {
        RefCell::new(Keyboard { exit: (RELEASED, 0), down: [false; 256], held: [false; 256], exit_requested: false })
    };
    static MOUSE_HELD: RefCell<[bool; 5]> = const { RefCell::new([false; 5]) };
}

fn keyboard_vk(key: &KBDLLHOOKSTRUCT) -> usize {
    let extended = (key.flags & LLKHF_EXTENDED).0 != 0;
    let vk = match u16::try_from(key.vkCode).map(VIRTUAL_KEY) {
        Ok(VK_CONTROL) if extended => VK_RCONTROL.0.into(),
        Ok(VK_CONTROL) => VK_LCONTROL.0.into(),
        Ok(VK_MENU) if extended => VK_RMENU.0.into(),
        Ok(VK_MENU) => VK_LMENU.0.into(),
        Ok(VK_SHIFT) => unsafe { MapVirtualKeyW(key.scanCode, MAPVK_VSC_TO_VK_EX) },
        _ => key.vkCode,
    };
    vk as usize
}

fn keyboard_passes(state: &mut Keyboard, key: &KBDLLHOOKSTRUCT) -> bool {
    let vk = keyboard_vk(key);
    if vk == 0 || vk >= 256 {
        return false;
    }
    if (key.flags & LLKHF_UP).0 != 0 {
        state.down[vk] = false;
        return std::mem::take(&mut state.held[vk]);
    }
    if !state.down[vk] {
        state.down[vk] = true;
        let down = |keys: [VIRTUAL_KEY; 2]| keys.iter().any(|k| state.down[usize::from(k.0)]);
        if vk == usize::from(state.exit.1)
            && !down([VK_LWIN, VK_RWIN])
            && state.exit.0
                == (Modifiers {
                    ctrl: down([VK_LCONTROL, VK_RCONTROL]),
                    alt: down([VK_LMENU, VK_RMENU]),
                    shift: down([VK_LSHIFT, VK_RSHIFT]),
                })
        {
            state.exit_requested = true;
            let _ =
                unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0)) };
        }
    }
    false
}

fn mouse_passes(message: u32, mouse: &MSLLHOOKSTRUCT) -> bool {
    let button = match message {
        WM_LBUTTONUP => 0,
        WM_RBUTTONUP => 1,
        WM_MBUTTONUP => 2,
        WM_XBUTTONUP if (mouse.mouseData >> 16) as u16 == XBUTTON1 => 3,
        WM_XBUTTONUP => 4,
        _ => return false,
    };
    MOUSE_HELD.with_borrow_mut(|held| std::mem::take(&mut held[button]))
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let key = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if (key.flags & LLKHF_INJECTED).0 == 0
            && !KEYBOARD.with_borrow_mut(|state| keyboard_passes(state, key))
        {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let mouse = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if mouse.flags & LLMHF_INJECTED == 0 && !mouse_passes(wparam.0 as u32, mouse) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub(crate) struct Filter {
    stop: Owned<HANDLE>,
    thread: Option<JoinHandle<()>>,
}

impl Filter {
    pub(crate) fn start(
        keyboard: bool,
        mouse: bool,
        hotkey: &Hotkey,
        deadline: Instant,
        notify: impl Fn(CloseReason) + Send + 'static,
    ) -> Result<Self> {
        let stop = unsafe { Owned::new(CreateEventW(None, true, false, PCWSTR::null())?) };
        let (started, receiver) = mpsc::channel();
        let exit = (hotkey.modifiers, hotkey.vk);
        let stop_raw = stop.0 as usize;
        let thread = thread::Builder::new()
            .spawn(move || {
                run_hooks(
                    keyboard,
                    mouse,
                    exit,
                    HANDLE(stop_raw as _),
                    deadline,
                    started,
                    notify,
                )
            })
            .context("Start input hook thread")?;
        let filter = Self {
            stop,
            thread: Some(thread),
        };
        receiver
            .recv_timeout(IPC_TIMEOUT)
            .context("Wait for input hook startup")??;
        Ok(filter)
    }
}

impl Drop for Filter {
    fn drop(&mut self) {
        let _ = unsafe { SetEvent(*self.stop) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run_hooks(
    keyboard: bool,
    mouse: bool,
    exit: (Modifiers, u16),
    stop: HANDLE,
    deadline: Instant,
    started: mpsc::Sender<Result<()>>,
    notify: impl Fn(CloseReason),
) {
    let install = || -> Result<_> {
        let instance = unsafe { GetModuleHandleW(PCWSTR::null()) }?;
        let keyboard = keyboard
            .then(|| -> windows::core::Result<_> {
                KEYBOARD.with_borrow_mut(|state| state.exit = exit);
                let hook = unsafe {
                    Owned::new(SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(keyboard_proc),
                        Some(instance.into()),
                        0,
                    )?)
                };
                KEYBOARD.with_borrow_mut(|state| {
                    for vk in usize::from(VK_BACK.0)..256 {
                        let down = unsafe { GetAsyncKeyState(vk as i32) } < 0;
                        state.down[vk] = down;
                        state.held[vk] = down;
                    }
                });
                Ok(hook)
            })
            .transpose()
            .context("SetWindowsHookExW (local keyboard)")?;
        let mouse = mouse
            .then(|| -> windows::core::Result<_> {
                let hook = unsafe {
                    Owned::new(SetWindowsHookExW(
                        WH_MOUSE_LL,
                        Some(mouse_proc),
                        Some(instance.into()),
                        0,
                    )?)
                };
                MOUSE_HELD
                    .set(MOUSE_BUTTONS.map(|vk| unsafe { GetAsyncKeyState(vk.0.into()) } < 0));
                Ok(hook)
            })
            .transpose()
            .context("SetWindowsHookExW (local mouse)")?;
        Ok((keyboard, mouse))
    };
    let _hooks = match install() {
        Ok(hooks) => {
            let _ = started.send(Ok(()));
            hooks
        }
        Err(error) => {
            let _ = started.send(Err(error));
            return;
        }
    };
    loop {
        let now = Instant::now();
        if KEYBOARD.with_borrow(|state| state.exit_requested) {
            break notify(CloseReason::Hotkey);
        }
        if now >= deadline {
            break notify(CloseReason::Timeout);
        }
        let status = unsafe {
            MsgWaitForMultipleObjectsEx(
                Some(&[stop]),
                millis(deadline - now),
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if status == WAIT_OBJECT_0 {
            break;
        }
        if status == WAIT_FAILED {
            notify(CloseReason::Unexpected);
            break;
        }
        let mut message = MSG::default();
        let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) };
    }
}
