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
const BTN_TOUCH: u16 = 0x14a;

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

struct DeviceState {
    file: File,
    abs_x: Option<AbsAxis>,
    abs_y: Option<AbsAxis>,
    abs_mt_x: Option<AbsAxis>,
    abs_mt_y: Option<AbsAxis>,
    has_mt: bool,
    // Pending state for current SYN_REPORT frame
    mt_slot: i32,
    mt_active: bool,
    mt_down_edge: bool,
    mt_up_edge: bool,
    mt_moved: bool,
    mt_x: f32,
    mt_y: f32,
    st_active: bool,
    st_down_edge: bool,
    st_up_edge: bool,
    st_moved: bool,
    st_x: f32,
    st_y: f32,
    rel_dx: i32,
    rel_dy: i32,
    rel_wheel: i32,
    mouse_down_edge: bool,
    mouse_up_edge: bool,
}

impl DeviceState {
    #[cfg(target_os = "linux")]
    fn open(path: &Path) -> Option<Self> {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .ok()?;

        let fd = file.as_raw_fd();
        let mut ev_bits = [0u8; 4];
        let rc = unsafe { libc::ioctl(fd, eviocgbit(0, ev_bits.len()) as _, ev_bits.as_mut_ptr()) };
        if rc < 0 {
            return None;
        }

        let has_ev = |ev: u16| -> bool {
            let byte = (ev / 8) as usize;
            let bit = ev % 8;
            byte < ev_bits.len() && (ev_bits[byte] & (1 << bit)) != 0
        };

        let has_abs = has_ev(EV_ABS);
        let has_rel = has_ev(EV_REL);
        let has_key = has_ev(EV_KEY);
        if !has_abs && !has_rel && !has_key {
            return None;
        }

        let mut abs_x = None;
        let mut abs_y = None;
        let mut abs_mt_x = None;
        let mut abs_mt_y = None;

        if has_abs {
            let mut abs_bits = [0u8; 8];
            let rc = unsafe {
                libc::ioctl(
                    fd,
                    eviocgbit(EV_ABS as u8, abs_bits.len()) as _,
                    abs_bits.as_mut_ptr(),
                )
            };
            if rc >= 0 {
                let has_abs_code = |code: u16| -> bool {
                    let byte = (code / 8) as usize;
                    let bit = code % 8;
                    byte < abs_bits.len() && (abs_bits[byte] & (1 << bit)) != 0
                };
                if has_abs_code(ABS_X) {
                    abs_x = query_abs_axis(fd, ABS_X);
                }
                if has_abs_code(ABS_Y) {
                    abs_y = query_abs_axis(fd, ABS_Y);
                }
                if has_abs_code(ABS_MT_POSITION_X) {
                    abs_mt_x = query_abs_axis(fd, ABS_MT_POSITION_X);
                }
                if has_abs_code(ABS_MT_POSITION_Y) {
                    abs_mt_y = query_abs_axis(fd, ABS_MT_POSITION_Y);
                }
            }
        }

        let has_mt = abs_mt_x.is_some() && abs_mt_y.is_some();

        Some(Self {
            file,
            abs_x,
            abs_y,
            abs_mt_x,
            abs_mt_y,
            has_mt,
            mt_slot: 0,
            mt_active: false,
            mt_down_edge: false,
            mt_up_edge: false,
            mt_moved: false,
            mt_x: 0.5,
            mt_y: 0.5,
            st_active: false,
            st_down_edge: false,
            st_up_edge: false,
            st_moved: false,
            st_x: 0.5,
            st_y: 0.5,
            rel_dx: 0,
            rel_dy: 0,
            rel_wheel: 0,
            mouse_down_edge: false,
            mouse_up_edge: false,
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn open(_path: &Path) -> Option<Self> {
        None
    }
}

#[cfg(target_os = "linux")]
fn query_abs_axis(fd: i32, code: u16) -> Option<AbsAxis> {
    let mut info = InputAbsInfo::default();
    let rc = unsafe { libc::ioctl(fd, eviocgabs(code) as _, &mut info as *mut InputAbsInfo) };
    if rc >= 0 && info.maximum > info.minimum {
        Some(AbsAxis {
            min: info.minimum,
            max: info.maximum,
        })
    } else {
        None
    }
}

pub struct EvdevReader {
    devices: HashMap<PathBuf, DeviceState>,
    last_scan: Instant,
    rotation: DisplayRotation,
    include_keys: bool,
    mouse_x: f32,
    mouse_y: f32,
    mouse_visible: bool,
    screen_w: f32,
    screen_h: f32,
}

impl EvdevReader {
    pub fn new(
        rotation: DisplayRotation,
        include_keys: bool,
        screen_w: u32,
        screen_h: u32,
    ) -> Self {
        let mut reader = Self {
            devices: HashMap::new(),
            last_scan: Instant::now() - Duration::from_secs(10),
            rotation,
            include_keys,
            mouse_x: 0.5,
            mouse_y: 0.5,
            mouse_visible: false,
            screen_w: screen_w.max(1) as f32,
            screen_h: screen_h.max(1) as f32,
        };
        reader.scan_devices();
        reader
    }

    pub fn mouse_cursor(&self) -> Option<(f32, f32)> {
        if self.mouse_visible {
            Some((self.mouse_x, self.mouse_y))
        } else {
            None
        }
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
                if let Some(dev) = DeviceState::open(e.key()) {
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
                            process_raw_event(
                                dev,
                                raw,
                                self.rotation,
                                self.include_keys,
                                &mut self.mouse_x,
                                &mut self.mouse_y,
                                &mut self.mouse_visible,
                                self.screen_w,
                                self.screen_h,
                                &mut out,
                            );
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
}

#[allow(clippy::too_many_arguments)]
fn process_raw_event(
    dev: &mut DeviceState,
    ev: RawInputEvent,
    rotation: DisplayRotation,
    include_keys: bool,
    mouse_x: &mut f32,
    mouse_y: &mut f32,
    mouse_visible: &mut bool,
    screen_w: f32,
    screen_h: f32,
    out: &mut Vec<InputEvent>,
) {
    match ev.type_ {
        EV_ABS => match ev.code {
            ABS_MT_SLOT => {
                dev.mt_slot = ev.value;
            }
            ABS_MT_TRACKING_ID if dev.mt_slot == 0 => {
                if ev.value >= 0 {
                    if !dev.mt_active {
                        dev.mt_active = true;
                        dev.mt_down_edge = true;
                    }
                } else if dev.mt_active {
                    dev.mt_active = false;
                    dev.mt_up_edge = true;
                }
            }
            ABS_MT_POSITION_X if dev.mt_slot == 0 => {
                if let Some(axis) = dev.abs_mt_x {
                    dev.mt_x = axis.normalise(ev.value);
                    dev.mt_moved = true;
                }
            }
            ABS_MT_POSITION_Y if dev.mt_slot == 0 => {
                if let Some(axis) = dev.abs_mt_y {
                    dev.mt_y = axis.normalise(ev.value);
                    dev.mt_moved = true;
                }
            }
            ABS_X if !dev.has_mt => {
                if let Some(axis) = dev.abs_x {
                    dev.st_x = axis.normalise(ev.value);
                    dev.st_moved = true;
                }
            }
            ABS_Y if !dev.has_mt => {
                if let Some(axis) = dev.abs_y {
                    dev.st_y = axis.normalise(ev.value);
                    dev.st_moved = true;
                }
            }
            _ => {}
        },
        EV_REL => match ev.code {
            REL_X => dev.rel_dx += ev.value,
            REL_Y => dev.rel_dy += ev.value,
            REL_WHEEL => dev.rel_wheel += ev.value,
            _ => {}
        },
        EV_KEY => match ev.code {
            BTN_TOUCH => {
                if !dev.has_mt {
                    if ev.value != 0 {
                        if !dev.st_active {
                            dev.st_active = true;
                            dev.st_down_edge = true;
                        }
                    } else if dev.st_active {
                        dev.st_active = false;
                        dev.st_up_edge = true;
                    }
                }
            }
            BTN_LEFT => {
                if dev.abs_x.is_some() && dev.abs_y.is_some() && !dev.has_mt {
                    // Absolute USB tablet (e.g. QEMU -device usb-tablet)
                    if ev.value != 0 {
                        if !dev.st_active {
                            dev.st_active = true;
                            dev.st_down_edge = true;
                        }
                    } else if dev.st_active {
                        dev.st_active = false;
                        dev.st_up_edge = true;
                    }
                } else if ev.value != 0 {
                    dev.mouse_down_edge = true;
                } else {
                    dev.mouse_up_edge = true;
                }
            }
            code if include_keys && (ev.value == 1 || ev.value == 2) => {
                if let Some(key) = map_linux_keycode(code) {
                    out.push(InputEvent::Key(KeyEvent::new(key, KeyModifiers::NONE)));
                }
            }
            _ => {}
        },
        EV_SYN if ev.code == SYN_REPORT => {
            if dev.has_mt {
                let (lx, ly) = rotate_norm(dev.mt_x, dev.mt_y, rotation);
                if dev.mt_down_edge {
                    *mouse_visible = false;
                    out.push(InputEvent::PointerDown {
                        x: lx,
                        y: ly,
                        is_mouse: false,
                    });
                }
                if dev.mt_up_edge {
                    out.push(InputEvent::PointerUp {
                        x: lx,
                        y: ly,
                        is_mouse: false,
                    });
                } else if !dev.mt_down_edge && dev.mt_moved && dev.mt_active {
                    out.push(InputEvent::PointerMove {
                        x: lx,
                        y: ly,
                        is_mouse: false,
                    });
                }
                dev.mt_down_edge = false;
                dev.mt_up_edge = false;
                dev.mt_moved = false;
            } else if dev.abs_x.is_some() && dev.abs_y.is_some() {
                let (lx, ly) = rotate_norm(dev.st_x, dev.st_y, rotation);
                if dev.st_down_edge {
                    *mouse_visible = false;
                    out.push(InputEvent::PointerDown {
                        x: lx,
                        y: ly,
                        is_mouse: false,
                    });
                }
                if dev.st_up_edge {
                    out.push(InputEvent::PointerUp {
                        x: lx,
                        y: ly,
                        is_mouse: false,
                    });
                } else if !dev.st_down_edge && dev.st_moved && dev.st_active {
                    out.push(InputEvent::PointerMove {
                        x: lx,
                        y: ly,
                        is_mouse: false,
                    });
                }
                dev.st_down_edge = false;
                dev.st_up_edge = false;
                dev.st_moved = false;
            }

            if dev.rel_dx != 0 || dev.rel_dy != 0 {
                *mouse_visible = true;
                *mouse_x = (*mouse_x + (dev.rel_dx as f32 / screen_w)).clamp(0.0, 1.0);
                *mouse_y = (*mouse_y + (dev.rel_dy as f32 / screen_h)).clamp(0.0, 1.0);
                out.push(InputEvent::PointerMove {
                    x: *mouse_x,
                    y: *mouse_y,
                    is_mouse: true,
                });
                dev.rel_dx = 0;
                dev.rel_dy = 0;
            }

            if dev.mouse_down_edge {
                *mouse_visible = true;
                out.push(InputEvent::PointerDown {
                    x: *mouse_x,
                    y: *mouse_y,
                    is_mouse: true,
                });
                dev.mouse_down_edge = false;
            }
            if dev.mouse_up_edge {
                out.push(InputEvent::PointerUp {
                    x: *mouse_x,
                    y: *mouse_y,
                    is_mouse: true,
                });
                dev.mouse_up_edge = false;
            }
            if dev.rel_wheel != 0 {
                out.push(InputEvent::ScrollWheel(dev.rel_wheel));
                dev.rel_wheel = 0;
            }
        }
        _ => {}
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
    }
}
