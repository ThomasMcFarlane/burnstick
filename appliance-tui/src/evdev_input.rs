use crate::config::DisplayRotation;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;

const SYN_REPORT: u16 = 0x00;
const SYN_MT_REPORT: u16 = 0x02;
const SYN_DROPPED: u16 = 0x03;

const INPUT_PROP_POINTER: u16 = 0x00;
const INPUT_PROP_DIRECT: u16 = 0x01;

const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_WHEEL: u16 = 0x08;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_MT_SLOT: u16 = 0x2f;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;

const BTN_LEFT: u16 = 0x110;
const BTN_TOOL_PEN: u16 = 0x140;
const BTN_TOOL_FINGER: u16 = 0x145;
const BTN_TOUCH: u16 = 0x14a;

/// Cursor travel, in screen widths, for one full swipe across a touchpad.
const TOUCHPAD_GAIN: f32 = 1.2;
/// Longest wait for held keys to be released before the keyboard grab ends.
#[cfg(target_os = "linux")]
const KEY_RELEASE_WAIT: Duration = Duration::from_millis(600);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawInputEvent {
    tv_sec: i64,
    tv_usec: i64,
    type_: u16,
    code: u16,
    value: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[cfg(target_os = "linux")]
const fn ioc_read(ty: u8, nr: u8, size: usize) -> libc::c_ulong {
    (2u64 << 30) | ((size as u64) << 16) | ((ty as u64) << 8) | (nr as u64)
}

#[cfg(target_os = "linux")]
fn eviocgabs(abs_code: u16) -> libc::c_ulong {
    ioc_read(
        b'E',
        0x40 + (abs_code as u8),
        std::mem::size_of::<InputAbsInfo>(),
    )
}

#[cfg(target_os = "linux")]
fn eviocgbit(ev_type: u8, len: usize) -> libc::c_ulong {
    ioc_read(b'E', 0x20 + ev_type, len)
}

#[cfg(target_os = "linux")]
fn eviocgprop(len: usize) -> libc::c_ulong {
    ioc_read(b'E', 0x09, len)
}

#[cfg(target_os = "linux")]
fn eviocgmtslots(len: usize) -> libc::c_ulong {
    ioc_read(b'E', 0x0a, len)
}

#[cfg(target_os = "linux")]
fn eviocgkey(len: usize) -> libc::c_ulong {
    ioc_read(b'E', 0x18, len)
}

/// `_IOW('E', 0x90, int)`: take or release exclusive access to a device.
#[cfg(target_os = "linux")]
const EVIOCGRAB: libc::c_ulong = 0x4004_4590;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputEvent {
    /// Normalised pointer press in logical (post-rotation) coordinates `[0.0, 1.0]`.
    PointerDown { x: f32, y: f32, is_mouse: bool },
    /// Normalised pointer movement in logical `[0.0, 1.0]`.
    PointerMove { x: f32, y: f32, is_mouse: bool },
    /// Normalised pointer release in logical `[0.0, 1.0]`.
    PointerUp { x: f32, y: f32, is_mouse: bool },
    /// Vertical scroll wheel delta (positive = scroll up / older logs).
    ScrollWheel(i32),
    /// Keyboard press mapped to a crossterm `KeyEvent`.
    Key(KeyEvent),
}

#[derive(Clone, Copy, Debug)]
struct AbsAxis {
    min: i32,
    max: i32,
}

impl AbsAxis {
    fn normalise(self, val: i32) -> f32 {
        let span = (self.max - self.min).max(1) as f32;
        ((val - self.min) as f32 / span).clamp(0.0, 1.0)
    }
}

/// Capability bitmaps reported by the kernel for one input device.
#[derive(Clone)]
struct DeviceCaps {
    props: [u8; 4],
    abs: [u8; 8],
    keys: [u8; 96],
}

impl Default for DeviceCaps {
    fn default() -> Self {
        Self {
            props: [0; 4],
            abs: [0; 8],
            keys: [0; 96],
        }
    }
}

fn test_bit(bits: &[u8], code: u16) -> bool {
    bits.get(usize::from(code / 8))
        .is_some_and(|byte| byte & (1 << (code % 8)) != 0)
}

/// How the absolute axes of a device drive the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AbsKind {
    /// No usable absolute axes (keyboard, relative mouse, joystick, accelerometer).
    None,
    /// Finger or pen directly on the display.
    Touchscreen,
    /// Absolute mouse, e.g. QEMU `usb-tablet`: position is absolute, `BTN_LEFT` clicks.
    AbsolutePointer,
    /// Indirect surface: moves the cursor relatively and clicks only with `BTN_LEFT`.
    Touchpad,
}

/// Classify absolute devices with rules close to udev's `input_id`.
///
/// `INPUT_PROP_DIRECT` decides first. Older touchscreen drivers do not set it, so a device with
/// touch contacts and no touchpad markers still counts as a touchscreen.
fn classify_abs_device(caps: &DeviceCaps, has_st: bool, has_mt: bool) -> AbsKind {
    let key = |code| test_bit(&caps.keys, code);
    let touch = key(BTN_TOUCH) || has_mt;
    if !has_st && !has_mt {
        AbsKind::None
    } else if test_bit(&caps.props, INPUT_PROP_DIRECT) {
        AbsKind::Touchscreen
    } else if (touch && test_bit(&caps.props, INPUT_PROP_POINTER))
        || (key(BTN_TOOL_FINGER) && !key(BTN_TOOL_PEN))
    {
        AbsKind::Touchpad
    } else if touch {
        AbsKind::Touchscreen
    } else if key(BTN_LEFT) {
        AbsKind::AbsolutePointer
    } else {
        AbsKind::None
    }
}

/// The primary contact of a touch device.
///
/// `active` follows the device and `reported` follows the events already sent. The difference at
/// `SYN_REPORT` gives the press and release edges.
#[derive(Clone, Copy, Debug)]
struct Contact {
    active: bool,
    reported: bool,
    /// Number of press/release changes in the current frame.
    transitions: u8,
    moved: bool,
    x: f32,
    y: f32,
    /// Position before the current frame.
    reported_x: f32,
    reported_y: f32,
    tracking_id: i32,
    reported_id: i32,
}

impl Default for Contact {
    fn default() -> Self {
        Self {
            active: false,
            reported: false,
            transitions: 0,
            moved: false,
            x: 0.5,
            y: 0.5,
            reported_x: 0.5,
            reported_y: 0.5,
            tracking_id: -1,
            reported_id: -1,
        }
    }
}

impl Contact {
    fn set_active(&mut self, active: bool) {
        if self.active != active {
            self.active = active;
            self.transitions = self.transitions.saturating_add(1);
        }
    }

    /// Apply a protocol B tracking ID. A new ID on an active contact means lift and press.
    fn set_tracking_id(&mut self, id: i32) {
        if id >= 0 && self.active && id != self.tracking_id {
            self.set_active(false);
        }
        self.tracking_id = id;
        self.set_active(id >= 0);
    }

    /// Close the frame: the current state is now the reported state.
    fn commit(&mut self) {
        self.reported = self.active;
        self.reported_x = self.x;
        self.reported_y = self.y;
        self.reported_id = self.tracking_id;
        self.transitions = 0;
        self.moved = false;
    }

    /// Drop the frame: go back to the reported state.
    fn revert(&mut self) {
        self.active = self.reported;
        self.x = self.reported_x;
        self.y = self.reported_y;
        self.tracking_id = self.reported_id;
        self.transitions = 0;
        self.moved = false;
    }
}

/// Live device state, queried from the kernel after `SYN_DROPPED`.
#[derive(Clone, Copy, Debug, Default)]
struct DeviceSnapshot {
    touching: bool,
    /// Tracking ID in slot 0 (protocol B devices only).
    tracking_id: Option<i32>,
    x: Option<i32>,
    y: Option<i32>,
    slot: i32,
    left_button: bool,
}

struct DeviceState {
    file: File,
    kind: AbsKind,
    axis_x: Option<AbsAxis>,
    axis_y: Option<AbsAxis>,
    /// Contacts arrive on the `ABS_MT_*` axes.
    has_mt: bool,
    /// Multitouch protocol B (stateful slots). Without slots, protocol A resends every contact.
    has_slots: bool,
    grabbed: bool,
    contact: Contact,
    mt_slot: i32,
    // Protocol A: contacts collected for the current frame.
    pending_x: Option<f32>,
    pending_y: Option<f32>,
    frame_contacts: Vec<(f32, f32)>,
    mt_sync_seen: bool,
    touch_released: bool,
    /// Last touchpad position, for relative motion.
    pad_prev: Option<(f32, f32)>,
    rel_dx: i32,
    rel_dy: i32,
    rel_wheel: i32,
    left_down: bool,
    mouse_down_edge: bool,
    mouse_up_edge: bool,
    /// Set between `SYN_DROPPED` and the next `SYN_REPORT`: events there are incomplete.
    dropped: bool,
    needs_resync: bool,
}

impl DeviceState {
    fn new(
        file: File,
        caps: &DeviceCaps,
        st_axes: Option<(AbsAxis, AbsAxis)>,
        mt_axes: Option<(AbsAxis, AbsAxis)>,
    ) -> Self {
        let axes = mt_axes.or(st_axes);
        Self {
            file,
            kind: classify_abs_device(caps, st_axes.is_some(), mt_axes.is_some()),
            axis_x: axes.map(|a| a.0),
            axis_y: axes.map(|a| a.1),
            has_mt: mt_axes.is_some(),
            has_slots: test_bit(&caps.abs, ABS_MT_SLOT),
            grabbed: false,
            contact: Contact::default(),
            mt_slot: 0,
            pending_x: None,
            pending_y: None,
            frame_contacts: Vec::new(),
            mt_sync_seen: false,
            touch_released: false,
            pad_prev: None,
            rel_dx: 0,
            rel_dy: 0,
            rel_wheel: 0,
            left_down: false,
            mouse_down_edge: false,
            mouse_up_edge: false,
            dropped: false,
            needs_resync: false,
        }
    }

    #[cfg(target_os = "linux")]
    fn open(path: &Path, grab_keyboard: bool) -> Option<Self> {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .ok()?;

        let fd = file.as_raw_fd();
        let mut ev_bits = [0u8; 4];
        if !read_bits(fd, eviocgbit(0, ev_bits.len()), &mut ev_bits) {
            return None;
        }
        let has_abs = test_bit(&ev_bits, EV_ABS);
        let has_key = test_bit(&ev_bits, EV_KEY);
        if !has_abs && !has_key && !test_bit(&ev_bits, EV_REL) {
            return None;
        }

        // A failed query leaves the bitmap empty, which means "capability absent".
        let mut caps = DeviceCaps::default();
        read_bits(fd, eviocgprop(caps.props.len()), &mut caps.props);
        if has_key {
            let request = eviocgbit(EV_KEY as u8, caps.keys.len());
            read_bits(fd, request, &mut caps.keys);
        }
        if has_abs {
            let request = eviocgbit(EV_ABS as u8, caps.abs.len());
            read_bits(fd, request, &mut caps.abs);
        }

        let axes = |code_x: u16, code_y: u16| -> Option<(AbsAxis, AbsAxis)> {
            if !test_bit(&caps.abs, code_x) || !test_bit(&caps.abs, code_y) {
                return None;
            }
            Some((query_abs_axis(fd, code_x)?, query_abs_axis(fd, code_y)?))
        };
        let st_axes = axes(ABS_X, ABS_Y);
        let mt_axes = axes(ABS_MT_POSITION_X, ABS_MT_POSITION_Y);

        let mut dev = Self::new(file, &caps, st_axes, mt_axes);
        if dev.has_slots {
            // The kernel does not repeat an unchanged slot number, so read the current one.
            dev.mt_slot = query_abs_info(fd, ABS_MT_SLOT).map_or(0, |info| info.value);
        }
        if grab_keyboard && is_keyboard(&caps) {
            dev.grabbed = unsafe { libc::ioctl(fd, EVIOCGRAB as _, 1 as libc::c_int) } == 0;
        }
        Some(dev)
    }

    #[cfg(not(target_os = "linux"))]
    fn open(_path: &Path, _grab_keyboard: bool) -> Option<Self> {
        None
    }

    /// Read the live device state after lost events. Queued events are older than this state, so
    /// they are discarded first.
    #[cfg(target_os = "linux")]
    fn query_snapshot(&mut self) -> DeviceSnapshot {
        let mut buf = [0u8; 24 * 32];
        while matches!(self.file.read(&mut buf), Ok(n) if n > 0) {}

        let fd = self.file.as_raw_fd();
        let mut keys = [0u8; 96];
        read_bits(fd, eviocgkey(keys.len()), &mut keys);
        let left_button = test_bit(&keys, BTN_LEFT);
        let mut snap = DeviceSnapshot {
            touching: test_bit(&keys, BTN_TOUCH),
            left_button,
            ..DeviceSnapshot::default()
        };
        if self.has_mt && self.has_slots {
            snap.slot = query_abs_info(fd, ABS_MT_SLOT).map_or(0, |info| info.value);
            snap.tracking_id = query_slot0(fd, ABS_MT_TRACKING_ID);
            snap.x = query_slot0(fd, ABS_MT_POSITION_X);
            snap.y = query_slot0(fd, ABS_MT_POSITION_Y);
        } else if !self.has_mt && self.axis_x.is_some() {
            snap.x = query_abs_info(fd, ABS_X).map(|info| info.value);
            snap.y = query_abs_info(fd, ABS_Y).map(|info| info.value);
            snap.touching |= self.left_button_is_contact() && left_button;
        }
        snap
    }

    #[cfg(not(target_os = "linux"))]
    fn query_snapshot(&mut self) -> DeviceSnapshot {
        DeviceSnapshot::default()
    }

    /// Forget the partial frame before `SYN_DROPPED`.
    fn discard_frame(&mut self) {
        self.contact.revert();
        self.clear_protocol_a_frame();
        self.pad_prev = None;
        self.rel_dx = 0;
        self.rel_dy = 0;
        self.rel_wheel = 0;
        if self.mouse_down_edge != self.mouse_up_edge {
            self.left_down = self.mouse_up_edge;
        }
        self.mouse_down_edge = false;
        self.mouse_up_edge = false;
    }

    fn clear_protocol_a_frame(&mut self) {
        self.pending_x = None;
        self.pending_y = None;
        self.frame_contacts.clear();
        self.mt_sync_seen = false;
        self.touch_released = false;
    }

    /// Apply the live device state, then emit the press or release edges that were lost.
    fn resync(
        &mut self,
        snap: DeviceSnapshot,
        ctx: &mut PointerContext,
        out: &mut Vec<InputEvent>,
    ) {
        self.needs_resync = false;
        self.mt_slot = snap.slot;
        if let (Some(axis), Some(value)) = (self.axis_x, snap.x) {
            self.contact.x = axis.normalise(value);
            self.contact.moved = true;
        }
        if let (Some(axis), Some(value)) = (self.axis_y, snap.y) {
            self.contact.y = axis.normalise(value);
            self.contact.moved = true;
        }
        match snap.tracking_id {
            Some(id) => self.contact.set_tracking_id(id),
            None => self.contact.set_active(snap.touching),
        }
        if !self.left_button_is_contact() {
            self.set_left_button(snap.left_button);
        }
        finish_frame(self, ctx, out);
    }

    /// `BTN_LEFT` on a direct or absolute device presses at the absolute position.
    fn left_button_is_contact(&self) -> bool {
        matches!(self.kind, AbsKind::Touchscreen | AbsKind::AbsolutePointer)
    }

    fn set_left_button(&mut self, down: bool) {
        if self.left_down != down {
            self.left_down = down;
            if down {
                self.mouse_down_edge = true;
            } else {
                self.mouse_up_edge = true;
            }
        }
    }

    /// Close the current protocol A contact.
    fn end_protocol_a_contact(&mut self) {
        let (x, y) = (self.pending_x.take(), self.pending_y.take());
        if x.is_some() || y.is_some() {
            self.frame_contacts
                .push((x.unwrap_or(self.contact.x), y.unwrap_or(self.contact.y)));
        }
    }

    /// Protocol A has no contact identity: follow the contact nearest to the last position.
    fn apply_protocol_a_frame(&mut self) {
        self.end_protocol_a_contact();
        let (cx, cy) = (self.contact.x, self.contact.y);
        let dist = |c: &(f32, f32)| (c.0 - cx).powi(2) + (c.1 - cy).powi(2);
        let primary = if self.contact.active {
            self.frame_contacts
                .iter()
                .copied()
                .min_by(|a, b| dist(a).total_cmp(&dist(b)))
        } else {
            self.frame_contacts.first().copied()
        };
        if self.touch_released {
            self.contact.set_active(false);
        } else if let Some((x, y)) = primary {
            self.contact.x = x;
            self.contact.y = y;
            self.contact.moved = true;
            self.contact.set_active(true);
        } else if self.mt_sync_seen {
            // An empty contact report means that every finger is up.
            self.contact.set_active(false);
        }
        self.clear_protocol_a_frame();
    }
}

/// A device that sends at least one key the GUI understands.
fn is_keyboard(caps: &DeviceCaps) -> bool {
    (1..BTN_LEFT).any(|code| test_bit(&caps.keys, code) && map_linux_keycode(code).is_some())
}

#[cfg(target_os = "linux")]
fn read_bits(fd: i32, request: libc::c_ulong, bits: &mut [u8]) -> bool {
    unsafe { libc::ioctl(fd, request as _, bits.as_mut_ptr()) >= 0 }
}

#[cfg(target_os = "linux")]
fn query_abs_info(fd: i32, code: u16) -> Option<InputAbsInfo> {
    let mut info = InputAbsInfo::default();
    let rc = unsafe { libc::ioctl(fd, eviocgabs(code) as _, &mut info as *mut InputAbsInfo) };
    (rc >= 0).then_some(info)
}

/// Value of an `ABS_MT_*` code in slot 0 (`struct input_mt_request_layout` with one slot).
#[cfg(target_os = "linux")]
fn query_slot0(fd: i32, code: u16) -> Option<i32> {
    let mut request = [i32::from(code), 0];
    let len = std::mem::size_of_val(&request);
    let rc = unsafe { libc::ioctl(fd, eviocgmtslots(len) as _, request.as_mut_ptr()) };
    (rc >= 0).then_some(request[1])
}

#[cfg(target_os = "linux")]
fn query_abs_axis(fd: i32, code: u16) -> Option<AbsAxis> {
    let info = query_abs_info(fd, code)?;
    (info.maximum > info.minimum).then_some(AbsAxis {
        min: info.minimum,
        max: info.maximum,
    })
}

#[cfg(target_os = "linux")]
fn any_key_held(fd: i32) -> bool {
    let mut keys = [0u8; 96];
    read_bits(fd, eviocgkey(keys.len()), &mut keys) && keys.iter().any(|&byte| byte != 0)
}

/// Discard typed input that is still queued on the console, so that no shell reads it.
#[cfg(target_os = "linux")]
fn flush_tty_input() {
    unsafe {
        if libc::isatty(libc::STDIN_FILENO) == 1 {
            libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH);
        }
    }
    let console = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open("/dev/tty0");
    if let Ok(tty) = console {
        unsafe {
            libc::tcflush(tty.as_raw_fd(), libc::TCIFLUSH);
        }
    }
}

/// Pointer state shared by all devices.
struct PointerContext {
    rotation: DisplayRotation,
    include_keys: bool,
    mouse_x: f32,
    mouse_y: f32,
    mouse_visible: bool,
    screen_w: f32,
    screen_h: f32,
}

impl PointerContext {
    fn move_mouse(&mut self, dx: f32, dy: f32, out: &mut Vec<InputEvent>) {
        self.mouse_visible = true;
        self.mouse_x = (self.mouse_x + dx).clamp(0.0, 1.0);
        self.mouse_y = (self.mouse_y + dy).clamp(0.0, 1.0);
        out.push(InputEvent::PointerMove {
            x: self.mouse_x,
            y: self.mouse_y,
            is_mouse: true,
        });
    }
}

pub struct EvdevReader {
    devices: HashMap<PathBuf, DeviceState>,
    last_scan: Instant,
    ctx: PointerContext,
}

impl EvdevReader {
    /// `include_keys` also takes exclusive keyboard access, so typed keys do not reach the console.
    pub fn new(
        rotation: DisplayRotation,
        include_keys: bool,
        screen_w: u32,
        screen_h: u32,
    ) -> Self {
        let mut reader = Self {
            devices: HashMap::new(),
            last_scan: Instant::now(),
            ctx: PointerContext {
                rotation,
                include_keys,
                mouse_x: 0.5,
                mouse_y: 0.5,
                mouse_visible: false,
                screen_w: screen_w.max(1) as f32,
                screen_h: screen_h.max(1) as f32,
            },
        };
        reader.scan_devices();
        reader
    }

    pub fn mouse_cursor(&self) -> Option<(f32, f32)> {
        self.ctx
            .mouse_visible
            .then_some((self.ctx.mouse_x, self.ctx.mouse_y))
    }

    fn scan_devices(&mut self) {
        let Ok(entries) = fs::read_dir("/dev/input") else {
            return;
        };
        let mut seen = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if !name_str.starts_with("event") {
                continue;
            }
            let path = entry.path();
            seen.push(path.clone());
            if let std::collections::hash_map::Entry::Vacant(e) = self.devices.entry(path) {
                if let Some(dev) = DeviceState::open(e.key(), self.ctx.include_keys) {
                    e.insert(dev);
                }
            }
        }
        self.devices.retain(|p, _| seen.contains(p));
        self.last_scan = Instant::now();
    }

    pub fn poll(&mut self) -> Vec<InputEvent> {
        if self.last_scan.elapsed() >= Duration::from_millis(1200) {
            self.scan_devices();
        }

        let mut out = Vec::new();
        let mut dead = Vec::new();
        let event_size = std::mem::size_of::<RawInputEvent>();
        let mut buf = [0u8; 24 * 32];

        for (path, dev) in &mut self.devices {
            loop {
                match dev.file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let count = n / event_size;
                        for i in 0..count {
                            let raw = unsafe {
                                std::ptr::read_unaligned(
                                    buf.as_ptr().add(i * event_size) as *const RawInputEvent
                                )
                            };
                            process_raw_event(dev, raw, &mut self.ctx, &mut out);
                            if dev.needs_resync {
                                // The rest of this batch is older than the live state.
                                let snap = dev.query_snapshot();
                                dev.resync(snap, &mut self.ctx, &mut out);
                                break;
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        dead.push(path.clone());
                        break;
                    }
                }
            }
        }

        for p in dead {
            self.devices.remove(&p);
        }

        out
    }

    /// End the keyboard grab without leaking keystrokes to the console.
    #[cfg(target_os = "linux")]
    fn release_keyboards(&mut self) {
        // A key still held here would auto-repeat on the console once the grab ends.
        let deadline = Instant::now() + KEY_RELEASE_WAIT;
        while Instant::now() < deadline
            && self
                .devices
                .values()
                .any(|dev| dev.grabbed && any_key_held(dev.file.as_raw_fd()))
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        for dev in self.devices.values_mut().filter(|dev| dev.grabbed) {
            unsafe {
                libc::ioctl(dev.file.as_raw_fd(), EVIOCGRAB as _, 0 as libc::c_int);
            }
            dev.grabbed = false;
        }
        flush_tty_input();
    }
}

impl Drop for EvdevReader {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if self.ctx.include_keys {
            self.release_keyboards();
        }
    }
}

fn process_raw_event(
    dev: &mut DeviceState,
    ev: RawInputEvent,
    ctx: &mut PointerContext,
    out: &mut Vec<InputEvent>,
) {
    if dev.dropped {
        // Events up to the next SYN_REPORT belong to a frame with missing parts.
        if ev.type_ == EV_SYN && ev.code == SYN_REPORT {
            dev.dropped = false;
            dev.needs_resync = true;
        }
        return;
    }

    match ev.type_ {
        EV_ABS => process_abs_event(dev, ev),
        EV_REL => match ev.code {
            REL_X => dev.rel_dx += ev.value,
            REL_Y => dev.rel_dy += ev.value,
            REL_WHEEL => dev.rel_wheel += ev.value,
            _ => {}
        },
        EV_KEY => match ev.code {
            BTN_TOUCH if dev.has_mt => dev.touch_released = ev.value == 0,
            BTN_TOUCH => dev.contact.set_active(ev.value != 0),
            BTN_LEFT if dev.left_button_is_contact() => {
                if !dev.has_mt {
                    dev.contact.set_active(ev.value != 0);
                }
            }
            BTN_LEFT => dev.set_left_button(ev.value != 0),
            code if ctx.include_keys && (ev.value == 1 || ev.value == 2) => {
                if let Some(key) = map_linux_keycode(code) {
                    out.push(InputEvent::Key(KeyEvent::new(key, KeyModifiers::NONE)));
                }
            }
            _ => {}
        },
        EV_SYN => match ev.code {
            SYN_REPORT => {
                if dev.has_mt && !dev.has_slots {
                    dev.apply_protocol_a_frame();
                }
                finish_frame(dev, ctx, out);
            }
            SYN_MT_REPORT => {
                dev.mt_sync_seen = true;
                dev.end_protocol_a_contact();
            }
            SYN_DROPPED => {
                dev.discard_frame();
                dev.dropped = true;
            }
            _ => {}
        },
        _ => {}
    }
}

fn process_abs_event(dev: &mut DeviceState, ev: RawInputEvent) {
    let in_primary_slot = dev.has_slots && dev.mt_slot == 0;
    match ev.code {
        ABS_MT_SLOT => dev.mt_slot = ev.value,
        ABS_MT_TRACKING_ID if in_primary_slot => dev.contact.set_tracking_id(ev.value),
        ABS_X | ABS_MT_POSITION_X if dev.has_mt == (ev.code == ABS_MT_POSITION_X) => {
            let Some(axis) = dev.axis_x else { return };
            let x = axis.normalise(ev.value);
            if !dev.has_mt || in_primary_slot {
                dev.contact.x = x;
                dev.contact.moved = true;
            } else if !dev.has_slots {
                dev.pending_x = Some(x);
            }
        }
        ABS_Y | ABS_MT_POSITION_Y if dev.has_mt == (ev.code == ABS_MT_POSITION_Y) => {
            let Some(axis) = dev.axis_y else { return };
            let y = axis.normalise(ev.value);
            if !dev.has_mt || in_primary_slot {
                dev.contact.y = y;
                dev.contact.moved = true;
            } else if !dev.has_slots {
                dev.pending_y = Some(y);
            }
        }
        _ => {}
    }
}

/// Turn the state collected since the last frame into pointer events.
fn finish_frame(dev: &mut DeviceState, ctx: &mut PointerContext, out: &mut Vec<InputEvent>) {
    match dev.kind {
        AbsKind::Touchscreen | AbsKind::AbsolutePointer => emit_contact(&dev.contact, ctx, out),
        AbsKind::Touchpad => {
            let c = &dev.contact;
            // A new contact sets the origin. Only motion inside one contact moves the cursor.
            let prev = dev.pad_prev.filter(|_| c.active && c.transitions == 0);
            if let Some((prev_x, prev_y)) = prev.filter(|&prev| prev != (c.x, c.y)) {
                ctx.move_mouse(
                    (c.x - prev_x) * TOUCHPAD_GAIN,
                    (c.y - prev_y) * TOUCHPAD_GAIN,
                    out,
                );
            }
            dev.pad_prev = c.active.then_some((c.x, c.y));
        }
        AbsKind::None => {}
    }
    dev.contact.commit();

    if dev.rel_dx != 0 || dev.rel_dy != 0 {
        ctx.move_mouse(
            dev.rel_dx as f32 / ctx.screen_w,
            dev.rel_dy as f32 / ctx.screen_h,
            out,
        );
        dev.rel_dx = 0;
        dev.rel_dy = 0;
    }

    if dev.mouse_down_edge {
        ctx.mouse_visible = true;
        out.push(InputEvent::PointerDown {
            x: ctx.mouse_x,
            y: ctx.mouse_y,
            is_mouse: true,
        });
        dev.mouse_down_edge = false;
    }
    if dev.mouse_up_edge {
        out.push(InputEvent::PointerUp {
            x: ctx.mouse_x,
            y: ctx.mouse_y,
            is_mouse: true,
        });
        dev.mouse_up_edge = false;
    }
    if dev.rel_wheel != 0 {
        out.push(InputEvent::ScrollWheel(dev.rel_wheel));
        dev.rel_wheel = 0;
    }
}

fn emit_contact(c: &Contact, ctx: &mut PointerContext, out: &mut Vec<InputEvent>) {
    let (x, y) = rotate_norm(c.x, c.y, ctx.rotation);
    let down = InputEvent::PointerDown {
        x,
        y,
        is_mouse: false,
    };
    let up = InputEvent::PointerUp {
        x,
        y,
        is_mouse: false,
    };

    match (c.reported, c.active) {
        (false, true) => out.push(down),
        (true, false) => out.push(up),
        // Press and release inside one frame is a complete tap.
        (false, false) if c.transitions > 0 => out.extend([down, up]),
        // Release and press inside one frame: end the old contact where it was.
        (true, true) if c.transitions > 0 => {
            let (old_x, old_y) = rotate_norm(c.reported_x, c.reported_y, ctx.rotation);
            out.push(InputEvent::PointerUp {
                x: old_x,
                y: old_y,
                is_mouse: false,
            });
            out.push(down);
        }
        (true, true) if c.moved => out.push(InputEvent::PointerMove {
            x,
            y,
            is_mouse: false,
        }),
        _ => {}
    }
    if c.transitions > 0 {
        ctx.mouse_visible = false;
    }
}

pub fn rotate_norm(x: f32, y: f32, rotation: DisplayRotation) -> (f32, f32) {
    match rotation {
        DisplayRotation::Deg0 => (x, y),
        DisplayRotation::Deg90 => (y, 1.0 - x),
        DisplayRotation::Deg180 => (1.0 - x, 1.0 - y),
        DisplayRotation::Deg270 => (1.0 - y, x),
    }
}

fn map_linux_keycode(code: u16) -> Option<KeyCode> {
    match code {
        1 => Some(KeyCode::Esc),
        2 => Some(KeyCode::Char('1')),
        3 => Some(KeyCode::Char('2')),
        4 => Some(KeyCode::Char('3')),
        5 => Some(KeyCode::Char('4')),
        6 => Some(KeyCode::Char('5')),
        7 => Some(KeyCode::Char('6')),
        8 => Some(KeyCode::Char('7')),
        9 => Some(KeyCode::Char('8')),
        10 => Some(KeyCode::Char('9')),
        11 => Some(KeyCode::Char('0')),
        12 | 74 => Some(KeyCode::Char('-')),
        13 | 78 => Some(KeyCode::Char('+')),
        14 => Some(KeyCode::Backspace),
        18 => Some(KeyCode::Char('e')),
        19 => Some(KeyCode::Char('r')),
        23 => Some(KeyCode::Char('i')),
        25 => Some(KeyCode::Char('p')),
        28 | 96 => Some(KeyCode::Enter),
        31 => Some(KeyCode::Char('s')),
        36 => Some(KeyCode::Char('j')),
        37 => Some(KeyCode::Char('k')),
        45 => Some(KeyCode::Char('x')),
        47 => Some(KeyCode::Char('v')),
        48 => Some(KeyCode::Char('b')),
        49 => Some(KeyCode::Char('n')),
        57 => Some(KeyCode::Char(' ')),
        71 => Some(KeyCode::Char('7')),
        72 => Some(KeyCode::Char('8')),
        73 => Some(KeyCode::Char('9')),
        75 => Some(KeyCode::Char('4')),
        76 => Some(KeyCode::Char('5')),
        77 => Some(KeyCode::Char('6')),
        79 => Some(KeyCode::Char('1')),
        80 => Some(KeyCode::Char('2')),
        81 => Some(KeyCode::Char('3')),
        82 => Some(KeyCode::Char('0')),
        103 => Some(KeyCode::Up),
        104 => Some(KeyCode::PageUp),
        108 => Some(KeyCode::Down),
        109 => Some(KeyCode::PageDown),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_maps_corners_consistently() {
        assert_eq!(rotate_norm(0.2, 0.8, DisplayRotation::Deg0), (0.2, 0.8));
        let (x90, y90) = rotate_norm(0.0, 0.0, DisplayRotation::Deg90);
        assert!((x90 - 0.0).abs() < 1e-5 && (y90 - 1.0).abs() < 1e-5);
        let (x180, y180) = rotate_norm(0.25, 0.75, DisplayRotation::Deg180);
        assert!((x180 - 0.75).abs() < 1e-5 && (y180 - 0.25).abs() < 1e-5);
        let (x270, y270) = rotate_norm(0.0, 0.0, DisplayRotation::Deg270);
        assert!((x270 - 1.0).abs() < 1e-5 && (y270 - 0.0).abs() < 1e-5);
    }

    #[test]
    fn maps_common_linux_keycodes() {
        assert_eq!(map_linux_keycode(28), Some(KeyCode::Enter));
        assert_eq!(map_linux_keycode(57), Some(KeyCode::Char(' ')));
        assert_eq!(map_linux_keycode(103), Some(KeyCode::Up));
        assert_eq!(map_linux_keycode(108), Some(KeyCode::Down));
        assert_eq!(map_linux_keycode(25), Some(KeyCode::Char('p')));
        assert_eq!(map_linux_keycode(23), Some(KeyCode::Char('i')));
    }

    const AXIS: AbsAxis = AbsAxis { min: 0, max: 1000 };
    const SYN: (u16, u16, i32) = (EV_SYN, SYN_REPORT, 0);
    const MT_SYNC: (u16, u16, i32) = (EV_SYN, SYN_MT_REPORT, 0);
    const DROPPED: (u16, u16, i32) = (EV_SYN, SYN_DROPPED, 0);
    const MT_B_AXES: [u16; 6] = [
        ABS_X,
        ABS_Y,
        ABS_MT_SLOT,
        ABS_MT_POSITION_X,
        ABS_MT_POSITION_Y,
        ABS_MT_TRACKING_ID,
    ];

    fn caps(props: &[u16], abs: &[u16], keys: &[u16]) -> DeviceCaps {
        fn set(bits: &mut [u8], codes: &[u16]) {
            for &code in codes {
                bits[usize::from(code / 8)] |= 1 << (code % 8);
            }
        }
        let mut caps = DeviceCaps::default();
        set(&mut caps.props, props);
        set(&mut caps.abs, abs);
        set(&mut caps.keys, keys);
        caps
    }

    fn device(caps: &DeviceCaps) -> DeviceState {
        let axes =
            |x, y| (test_bit(&caps.abs, x) && test_bit(&caps.abs, y)).then_some((AXIS, AXIS));
        DeviceState::new(
            File::open("/dev/null").unwrap(),
            caps,
            axes(ABS_X, ABS_Y),
            axes(ABS_MT_POSITION_X, ABS_MT_POSITION_Y),
        )
    }

    fn touchscreen_b() -> DeviceState {
        device(&caps(&[INPUT_PROP_DIRECT], &MT_B_AXES, &[BTN_TOUCH]))
    }

    fn context() -> PointerContext {
        PointerContext {
            rotation: DisplayRotation::Deg0,
            include_keys: true,
            mouse_x: 0.5,
            mouse_y: 0.5,
            mouse_visible: false,
            screen_w: 1000.0,
            screen_h: 1000.0,
        }
    }

    fn replay(
        dev: &mut DeviceState,
        ctx: &mut PointerContext,
        events: &[(u16, u16, i32)],
    ) -> Vec<InputEvent> {
        let mut out = Vec::new();
        for &(type_, code, value) in events {
            let raw = RawInputEvent {
                type_,
                code,
                value,
                ..RawInputEvent::default()
            };
            process_raw_event(dev, raw, ctx, &mut out);
        }
        out
    }

    fn down(x: f32, y: f32) -> InputEvent {
        InputEvent::PointerDown {
            x,
            y,
            is_mouse: false,
        }
    }

    fn up(x: f32, y: f32) -> InputEvent {
        InputEvent::PointerUp {
            x,
            y,
            is_mouse: false,
        }
    }

    fn moved(x: f32, y: f32) -> InputEvent {
        InputEvent::PointerMove {
            x,
            y,
            is_mouse: false,
        }
    }

    #[test]
    fn classifies_absolute_devices() {
        let kind = |c: &DeviceCaps| device(c).kind;
        let xy = [ABS_X, ABS_Y];
        let pad_keys = [BTN_LEFT, BTN_TOUCH, BTN_TOOL_FINGER];
        assert_eq!(touchscreen_b().kind, AbsKind::Touchscreen);
        assert_eq!(
            kind(&caps(&[INPUT_PROP_POINTER], &MT_B_AXES, &pad_keys)),
            AbsKind::Touchpad
        );
        assert_eq!(kind(&caps(&[], &xy, &pad_keys)), AbsKind::Touchpad);
        // Legacy resistive panel without INPUT_PROP_DIRECT.
        assert_eq!(kind(&caps(&[], &xy, &[BTN_TOUCH])), AbsKind::Touchscreen);
        // QEMU usb-tablet.
        assert_eq!(kind(&caps(&[], &xy, &[BTN_LEFT])), AbsKind::AbsolutePointer);
        // Joystick or accelerometer, then a keyboard.
        assert_eq!(kind(&caps(&[], &xy, &[])), AbsKind::None);
        assert_eq!(kind(&caps(&[], &[], &[28])), AbsKind::None);
    }

    #[test]
    fn touchscreen_protocol_b_reports_press_move_release() {
        let (mut dev, mut ctx) = (touchscreen_b(), context());
        let out = replay(
            &mut dev,
            &mut ctx,
            &[
                (EV_ABS, ABS_MT_TRACKING_ID, 7),
                (EV_ABS, ABS_MT_POSITION_X, 200),
                (EV_ABS, ABS_MT_POSITION_Y, 400),
                (EV_KEY, BTN_TOUCH, 1),
                SYN,
                // A second finger must not move the primary contact.
                (EV_ABS, ABS_MT_SLOT, 1),
                (EV_ABS, ABS_MT_TRACKING_ID, 8),
                (EV_ABS, ABS_MT_POSITION_X, 900),
                SYN,
                (EV_ABS, ABS_MT_SLOT, 0),
                (EV_ABS, ABS_MT_POSITION_X, 300),
                SYN,
                (EV_ABS, ABS_MT_TRACKING_ID, -1),
                (EV_KEY, BTN_TOUCH, 0),
                SYN,
            ],
        );
        assert_eq!(out, [down(0.2, 0.4), moved(0.3, 0.4), up(0.3, 0.4)]);
    }

    #[test]
    fn single_touch_and_absolute_tablet_still_press() {
        for button in [BTN_TOUCH, BTN_LEFT] {
            let mut dev = device(&caps(&[], &[ABS_X, ABS_Y], &[button]));
            let out = replay(
                &mut dev,
                &mut context(),
                &[
                    (EV_ABS, ABS_X, 100),
                    (EV_ABS, ABS_Y, 600),
                    (EV_KEY, button, 1),
                    SYN,
                    (EV_KEY, button, 0),
                    SYN,
                ],
            );
            assert_eq!(out, [down(0.1, 0.6), up(0.1, 0.6)]);
        }
    }

    #[test]
    fn tap_inside_one_frame_is_not_lost() {
        let out = replay(
            &mut touchscreen_b(),
            &mut context(),
            &[
                (EV_ABS, ABS_MT_TRACKING_ID, 7),
                (EV_ABS, ABS_MT_POSITION_X, 200),
                (EV_ABS, ABS_MT_POSITION_Y, 400),
                (EV_ABS, ABS_MT_TRACKING_ID, -1),
                SYN,
            ],
        );
        assert_eq!(out, [down(0.2, 0.4), up(0.2, 0.4)]);
    }

    #[test]
    fn touchpad_moves_cursor_and_presses_only_with_button() {
        let pad = caps(
            &[INPUT_PROP_POINTER],
            &MT_B_AXES,
            &[BTN_LEFT, BTN_TOUCH, BTN_TOOL_FINGER],
        );
        let (mut dev, mut ctx) = (device(&pad), context());
        // Rest a finger, then lift it: no pointer event at all.
        let out = replay(
            &mut dev,
            &mut ctx,
            &[
                (EV_ABS, ABS_MT_TRACKING_ID, 1),
                (EV_ABS, ABS_MT_POSITION_X, 100),
                (EV_ABS, ABS_MT_POSITION_Y, 100),
                (EV_KEY, BTN_TOUCH, 1),
                SYN,
                (EV_ABS, ABS_MT_TRACKING_ID, -1),
                (EV_KEY, BTN_TOUCH, 0),
                SYN,
            ],
        );
        assert!(out.is_empty(), "resting finger produced {out:?}");

        // A new contact elsewhere does not jump the cursor. Only motion moves it.
        let out = replay(
            &mut dev,
            &mut ctx,
            &[
                (EV_ABS, ABS_MT_TRACKING_ID, 2),
                (EV_ABS, ABS_MT_POSITION_X, 800),
                SYN,
                (EV_ABS, ABS_MT_POSITION_X, 900),
                SYN,
                (EV_KEY, BTN_LEFT, 1),
                SYN,
                (EV_KEY, BTN_LEFT, 0),
                SYN,
            ],
        );
        assert_eq!(out.len(), 3, "{out:?}");
        let InputEvent::PointerMove { x, y, is_mouse } = out[0] else {
            panic!("expected cursor motion, got {:?}", out[0]);
        };
        assert!(is_mouse && (x - (0.5 + 0.1 * TOUCHPAD_GAIN)).abs() < 1e-4 && y == 0.5);
        assert!(matches!(
            out[1..],
            [
                InputEvent::PointerDown { is_mouse: true, .. },
                InputEvent::PointerUp { is_mouse: true, .. }
            ]
        ));
    }

    #[test]
    fn protocol_a_touchscreen_without_slots_or_tracking_ids() {
        let axes = [ABS_MT_POSITION_X, ABS_MT_POSITION_Y];
        let mut dev = device(&caps(&[INPUT_PROP_DIRECT], &axes, &[]));
        let mut ctx = context();
        let out = replay(
            &mut dev,
            &mut ctx,
            &[
                (EV_ABS, ABS_MT_POSITION_X, 200),
                (EV_ABS, ABS_MT_POSITION_Y, 300),
                MT_SYNC,
                SYN,
                // Two contacts in swapped order: follow the one near the first press.
                (EV_ABS, ABS_MT_POSITION_X, 900),
                (EV_ABS, ABS_MT_POSITION_Y, 900),
                MT_SYNC,
                (EV_ABS, ABS_MT_POSITION_X, 210),
                (EV_ABS, ABS_MT_POSITION_Y, 300),
                MT_SYNC,
                SYN,
                // Empty contact report: every finger is up.
                MT_SYNC,
                SYN,
            ],
        );
        assert_eq!(out, [down(0.2, 0.3), moved(0.21, 0.3), up(0.21, 0.3)]);

        // Some protocol A drivers signal the release only through BTN_TOUCH.
        let out = replay(
            &mut dev,
            &mut ctx,
            &[
                (EV_ABS, ABS_MT_POSITION_X, 500),
                (EV_ABS, ABS_MT_POSITION_Y, 500),
                (EV_KEY, BTN_TOUCH, 1),
                SYN,
                (EV_KEY, BTN_TOUCH, 0),
                SYN,
            ],
        );
        assert_eq!(out, [down(0.5, 0.5), up(0.5, 0.5)]);
    }

    #[test]
    fn syn_dropped_resynchronises_instead_of_losing_the_tap() {
        let (mut dev, mut ctx) = (touchscreen_b(), context());
        let press = [
            (EV_ABS, ABS_MT_TRACKING_ID, 7),
            (EV_ABS, ABS_MT_POSITION_X, 200),
            (EV_ABS, ABS_MT_POSITION_Y, 400),
            SYN,
        ];
        assert_eq!(replay(&mut dev, &mut ctx, &press), [down(0.2, 0.4)]);

        // The release is lost. Events before the next SYN_REPORT are not trusted.
        let lost = [
            (EV_ABS, ABS_MT_POSITION_X, 999),
            DROPPED,
            (EV_ABS, ABS_MT_POSITION_X, 5),
            SYN,
        ];
        assert!(replay(&mut dev, &mut ctx, &lost).is_empty());
        assert!(dev.needs_resync);
        let released = DeviceSnapshot {
            tracking_id: Some(-1),
            x: Some(200),
            y: Some(400),
            ..DeviceSnapshot::default()
        };
        let mut out = Vec::new();
        dev.resync(released, &mut ctx, &mut out);
        assert_eq!(out, [up(0.2, 0.4)]);
        assert!(!dev.needs_resync);

        // Another finger is down after the gap: finish the old tap, then start the new one.
        replay(&mut dev, &mut ctx, &press);
        replay(&mut dev, &mut ctx, &[DROPPED, SYN]);
        let other_finger = DeviceSnapshot {
            tracking_id: Some(9),
            x: Some(700),
            y: Some(700),
            slot: 1,
            ..DeviceSnapshot::default()
        };
        out.clear();
        dev.resync(other_finger, &mut ctx, &mut out);
        assert_eq!(out, [up(0.2, 0.4), down(0.7, 0.7)]);
        assert_eq!(dev.mt_slot, 1);
    }

    #[test]
    fn press_lost_in_a_dropped_frame_is_still_reported() {
        let (mut dev, mut ctx) = (touchscreen_b(), context());
        let partial = [(EV_ABS, ABS_MT_TRACKING_ID, 3), DROPPED, SYN];
        assert!(replay(&mut dev, &mut ctx, &partial).is_empty());
        let held = DeviceSnapshot {
            tracking_id: Some(3),
            x: Some(100),
            y: Some(100),
            ..DeviceSnapshot::default()
        };
        let mut out = Vec::new();
        dev.resync(held, &mut ctx, &mut out);
        assert_eq!(out, [down(0.1, 0.1)]);
    }

    #[test]
    fn grabs_only_devices_with_keys_the_gui_reads() {
        assert!(is_keyboard(&caps(&[], &[], &[23, 28])));
        // A mouse and a power button stay shared.
        assert!(!is_keyboard(&caps(&[], &[], &[BTN_LEFT])));
        assert!(!is_keyboard(&caps(&[], &[], &[116])));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ioctl_numbers_match_the_kernel_headers() {
        assert_eq!(eviocgprop(4), 0x8004_4509);
        assert_eq!(eviocgmtslots(8), 0x8008_450a);
        assert_eq!(eviocgkey(96), 0x8060_4518);
    }
}
