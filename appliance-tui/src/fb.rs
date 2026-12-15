use crate::config::DisplayRotation;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;

#[cfg(target_os = "linux")]
const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
#[cfg(target_os = "linux")]
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;
#[cfg(target_os = "linux")]
const KDSETMODE: libc::c_ulong = 0x4B3A;
#[cfg(target_os = "linux")]
const KD_TEXT: libc::c_int = 0x00;
#[cfg(target_os = "linux")]
const KD_GRAPHICS: libc::c_int = 0x01;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FbBitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FbVarScreenInfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: FbBitfield,
    green: FbBitfield,
    blue: FbBitfield,
    transp: FbBitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FbFixScreenInfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    type_: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

impl Default for FbFixScreenInfo {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

pub struct Framebuffer {
    _file: File,
    tty_file: Option<File>,
    ptr: *mut u8,
    map_len: usize,
    phys_w: u32,
    phys_h: u32,
    line_length: usize,
    bpp: u32,
    r_off: u32,
    g_off: u32,
    b_off: u32,
    rotation: DisplayRotation,
}

impl Framebuffer {
    #[cfg(target_os = "linux")]
    pub fn open(path: &str, rotation: DisplayRotation) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let fd = file.as_raw_fd();

        let mut vinfo = FbVarScreenInfo::default();
        if unsafe { libc::ioctl(fd, FBIOGET_VSCREENINFO as _, &mut vinfo) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut finfo = FbFixScreenInfo::default();
        if unsafe { libc::ioctl(fd, FBIOGET_FSCREENINFO as _, &mut finfo) } < 0 {
            return Err(io::Error::last_os_error());
        }

        if vinfo.xres == 0 || vinfo.yres == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "framebuffer reported zero dimensions",
            ));
        }
        if vinfo.bits_per_pixel != 32 && vinfo.bits_per_pixel != 16 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported framebuffer bpp: {}", vinfo.bits_per_pixel),
            ));
        }

        let map_len =
            (finfo.smem_len as usize).max(finfo.line_length as usize * vinfo.yres as usize);
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }

        // Switch active VT to KD_GRAPHICS so kernel console cursor/output stays hidden.
        let tty_file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty0")
            .ok()
            .or_else(|| {
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open("/dev/tty")
                    .ok()
            });
        if let Some(ref tty) = tty_file {
            let _ = unsafe { libc::ioctl(tty.as_raw_fd(), KDSETMODE as _, KD_GRAPHICS) };
        }

        Ok(Self {
            _file: file,
            tty_file,
            ptr: ptr as *mut u8,
            map_len,
            phys_w: vinfo.xres,
            phys_h: vinfo.yres,
            line_length: finfo.line_length as usize,
            bpp: vinfo.bits_per_pixel,
            r_off: vinfo.red.offset,
            g_off: vinfo.green.offset,
            b_off: vinfo.blue.offset,
            rotation,
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn open(_path: &str, _rotation: DisplayRotation) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Linux framebuffer is only supported on Linux",
        ))
    }

    pub fn logical_size(&self) -> (u32, u32) {
        match self.rotation {
            DisplayRotation::Deg0 | DisplayRotation::Deg180 => (self.phys_w, self.phys_h),
            DisplayRotation::Deg90 | DisplayRotation::Deg270 => (self.phys_h, self.phys_w),
        }
    }

    /// Blit a premultiplied RGBA8888 buffer (from `tiny_skia::Pixmap::data()`) to the framebuffer.
    pub fn present_rgba(&mut self, rgba: &[u8]) {
        let (lw, lh) = self.logical_size();
        let expected = (lw as usize) * (lh as usize) * 4;
        if rgba.len() < expected {
            return;
        }

        let fb_slice = unsafe { std::slice::from_raw_parts_mut(self.ptr, self.map_len) };

        if self.rotation == DisplayRotation::Deg0 && self.bpp == 32 {
            // Fast path: row-by-row copy for unrotated 32bpp displays.
            let is_bgra = self.b_off == 0 && self.g_off == 8 && self.r_off == 16;
            let is_rgba = self.r_off == 0 && self.g_off == 8 && self.b_off == 16;

            for y in 0..lh as usize {
                let src_row = &rgba[y * (lw as usize) * 4..(y + 1) * (lw as usize) * 4];
                let dst_start = y * self.line_length;
                let dst_end = dst_start + (lw as usize) * 4;
                if dst_end > fb_slice.len() {
                    break;
                }
                let dst_row = &mut fb_slice[dst_start..dst_end];
                if is_bgra {
                    for (src_px, dst_px) in src_row
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                    {
                        dst_px[0] = src_px[2];
                        dst_px[1] = src_px[1];
                        dst_px[2] = src_px[0];
                        dst_px[3] = 0xff;
                    }
                } else if is_rgba {
                    dst_row.copy_from_slice(src_row);
                } else {
                    for (src_px, dst_px) in src_row
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                    {
                        let word = ((src_px[0] as u32) << self.r_off)
                            | ((src_px[1] as u32) << self.g_off)
                            | ((src_px[2] as u32) << self.b_off);
                        dst_px.copy_from_slice(&word.to_le_bytes());
                    }
                }
            }
            return;
        }

        // General path: supports rotation (90/180/270) and 16bpp RGB565.
        let pw = self.phys_w as usize;
        let ph = self.phys_h as usize;
        let lw_u = lw as usize;
        let lh_u = lh as usize;

        for ly in 0..lh_u {
            for lx in 0..lw_u {
                let (px, py) = match self.rotation {
                    DisplayRotation::Deg0 => (lx, ly),
                    DisplayRotation::Deg90 => (pw - 1 - ly, lx),
                    DisplayRotation::Deg180 => (pw - 1 - lx, ph - 1 - ly),
                    DisplayRotation::Deg270 => (ly, ph - 1 - lx),
                };
                let s_idx = (ly * lw_u + lx) * 4;
                let r = rgba[s_idx];
                let g = rgba[s_idx + 1];
                let b = rgba[s_idx + 2];

                if self.bpp == 32 {
                    let d_idx = py * self.line_length + px * 4;
                    if d_idx + 4 <= fb_slice.len() {
                        let word = ((r as u32) << self.r_off)
                            | ((g as u32) << self.g_off)
                            | ((b as u32) << self.b_off);
                        fb_slice[d_idx..d_idx + 4].copy_from_slice(&word.to_le_bytes());
                    }
                } else {
                    let d_idx = py * self.line_length + px * 2;
                    if d_idx + 2 <= fb_slice.len() {
                        let rgb565: u16 = (((r as u16) >> 3) << 11)
                            | (((g as u16) >> 2) << 5)
                            | ((b as u16) >> 3);
                        fb_slice[d_idx..d_idx + 2].copy_from_slice(&rgb565.to_le_bytes());
                    }
                }
            }
        }
    }
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            if let Some(ref tty) = self.tty_file {
                let _ = unsafe { libc::ioctl(tty.as_raw_fd(), KDSETMODE as _, KD_TEXT) };
            }
            if !self.ptr.is_null() {
                unsafe {
                    libc::munmap(self.ptr as *mut libc::c_void, self.map_len);
                }
            }
        }
    }
}
