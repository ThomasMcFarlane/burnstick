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

/// Position of one colour channel inside a pixel word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Channel {
    offset: u32,
    length: u32,
}

impl Channel {
    const fn new(offset: u32, length: u32) -> Self {
        Self { offset, length }
    }

    /// Scale an 8-bit value to the channel width and move it into place.
    fn pack(self, value: u8) -> u32 {
        let v = u32::from(value);
        let scaled = if self.length <= 8 {
            v >> (8 - self.length)
        } else {
            // Repeat the high bits so that 255 maps to the channel maximum.
            (v << (self.length - 8)) | (v >> (16 - self.length))
        };
        scaled << self.offset
    }
}

/// Pixel layout reported by the driver in `fb_var_screeninfo`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PixelFormat {
    bytes: usize,
    red: Channel,
    green: Channel,
    blue: Channel,
    /// Bits that must be set for an opaque pixel.
    alpha_mask: u32,
}

impl PixelFormat {
    fn from_var(vinfo: &FbVarScreenInfo) -> Option<Self> {
        let bpp = vinfo.bits_per_pixel;
        let bytes = match bpp {
            15 | 16 => 2,
            24 => 3,
            32 => 4,
            _ => return None,
        };
        let channel = |field: FbBitfield| Channel::new(field.offset, field.length);
        let mut rgb = [
            channel(vinfo.red),
            channel(vinfo.green),
            channel(vinfo.blue),
        ];
        if rgb.iter().all(|c| c.length == 0) {
            // The driver left the layout empty: use the usual one for this depth.
            rgb = match bpp {
                15 => [Channel::new(10, 5), Channel::new(5, 5), Channel::new(0, 5)],
                16 => [Channel::new(11, 5), Channel::new(5, 6), Channel::new(0, 5)],
                _ => [Channel::new(16, 8), Channel::new(8, 8), Channel::new(0, 8)],
            };
        }
        let word_bits = bytes as u32 * 8;
        let fits = |c: &Channel| {
            (1..=16).contains(&c.length)
                && c.offset
                    .checked_add(c.length)
                    .is_some_and(|end| end <= word_bits)
        };
        if !rgb.iter().all(fits) {
            return None;
        }
        let [red, green, blue] = rgb;
        let alpha = channel(vinfo.transp);
        let alpha_mask = if fits(&alpha) {
            ((1u32 << alpha.length) - 1) << alpha.offset
        } else {
            0
        };
        Some(Self {
            bytes,
            red,
            green,
            blue,
            alpha_mask,
        })
    }

    fn pack(&self, r: u8, g: u8, b: u8) -> u32 {
        self.red.pack(r) | self.green.pack(g) | self.blue.pack(b) | self.alpha_mask
    }

    /// 32 bpp with blue in the lowest byte, the most common layout.
    fn is_bgrx8888(&self) -> bool {
        self.bytes == 4
            && self.red == Channel::new(16, 8)
            && self.green == Channel::new(8, 8)
            && self.blue == Channel::new(0, 8)
    }
}

/// Geometry and pixel format needed to copy a logical RGBA frame to video memory.
#[derive(Clone, Copy, Debug)]
struct FbLayout {
    phys_w: u32,
    phys_h: u32,
    line_length: usize,
    format: PixelFormat,
    rotation: DisplayRotation,
}

impl FbLayout {
    fn logical_size(&self) -> (u32, u32) {
        match self.rotation {
            DisplayRotation::Deg0 | DisplayRotation::Deg180 => (self.phys_w, self.phys_h),
            DisplayRotation::Deg90 | DisplayRotation::Deg270 => (self.phys_h, self.phys_w),
        }
    }

    /// Copy the logical rows of `rgba` that differ from `shown` to `dst`, then update `shown`.
    ///
    /// A `shown` buffer of another size means that nothing valid is on screen, so every row is
    /// copied. Returns the number of copied rows.
    fn blit_changed_rows(&self, rgba: &[u8], shown: &mut Vec<u8>, dst: &mut [u8]) -> usize {
        let (lw, lh) = self.logical_size();
        let row_len = lw as usize * 4;
        let frame_len = row_len * lh as usize;
        if row_len == 0 || rgba.len() < frame_len {
            return 0;
        }
        let rgba = &rgba[..frame_len];
        let full = shown.len() != frame_len;
        if full {
            shown.clear();
            shown.resize(frame_len, 0);
        }
        let mut copied = 0;
        let rows = rgba
            .chunks_exact(row_len)
            .zip(shown.chunks_exact_mut(row_len));
        for (ly, (src, old)) in rows.enumerate() {
            if full || src != &*old {
                self.blit_row(ly, src, dst);
                old.copy_from_slice(src);
                copied += 1;
            }
        }
        copied
    }

    fn blit_row(&self, ly: usize, src: &[u8], dst: &mut [u8]) {
        let src_pixels = src.as_chunks::<4>().0;
        let bytes = self.format.bytes;

        if self.rotation == DisplayRotation::Deg0 {
            let start = ly * self.line_length;
            let Some(dst_row) = dst.get_mut(start..start + src_pixels.len() * bytes) else {
                return;
            };
            if self.format.is_bgrx8888() {
                for (s, d) in src_pixels.iter().zip(dst_row.as_chunks_mut::<4>().0) {
                    *d = [s[2], s[1], s[0], 0xff];
                }
            } else {
                for (s, d) in src_pixels.iter().zip(dst_row.chunks_exact_mut(bytes)) {
                    let word = self.format.pack(s[0], s[1], s[2]).to_le_bytes();
                    d.copy_from_slice(&word[..bytes]);
                }
            }
            return;
        }

        let pw = self.phys_w as usize;
        let ph = self.phys_h as usize;
        for (lx, s) in src_pixels.iter().enumerate() {
            let (px, py) = match self.rotation {
                DisplayRotation::Deg0 => (lx, ly),
                DisplayRotation::Deg90 => (pw - 1 - ly, lx),
                DisplayRotation::Deg180 => (pw - 1 - lx, ph - 1 - ly),
                DisplayRotation::Deg270 => (ly, ph - 1 - lx),
            };
            let idx = py * self.line_length + px * bytes;
            if let Some(d) = dst.get_mut(idx..idx + bytes) {
                let word = self.format.pack(s[0], s[1], s[2]).to_le_bytes();
                d.copy_from_slice(&word[..bytes]);
            }
        }
    }
}

pub struct Framebuffer {
    _file: File,
    tty_file: Option<File>,
    /// The kernel console is hidden. Otherwise it can draw over rows that count as unchanged.
    console_hidden: bool,
    ptr: *mut u8,
    map_len: usize,
    layout: FbLayout,
    /// Last frame copied to the screen, used to find changed rows.
    shown: Vec<u8>,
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
        let format = PixelFormat::from_var(&vinfo).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "unsupported framebuffer format: {} bpp",
                    vinfo.bits_per_pixel
                ),
            )
        })?;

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
        let console_hidden = tty_file.as_ref().is_some_and(|tty| unsafe {
            libc::ioctl(tty.as_raw_fd(), KDSETMODE as _, KD_GRAPHICS) == 0
        });

        Ok(Self {
            _file: file,
            tty_file,
            console_hidden,
            ptr: ptr as *mut u8,
            map_len,
            layout: FbLayout {
                phys_w: vinfo.xres,
                phys_h: vinfo.yres,
                line_length: finfo.line_length as usize,
                format,
                rotation,
            },
            shown: Vec::new(),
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
        self.layout.logical_size()
    }

    /// Copy the changed rows of a premultiplied RGBA8888 buffer (from
    /// `tiny_skia::Pixmap::data()`) to the framebuffer.
    pub fn present_rgba(&mut self, rgba: &[u8]) {
        if !self.console_hidden {
            self.shown.clear();
        }
        let fb_slice = unsafe { std::slice::from_raw_parts_mut(self.ptr, self.map_len) };
        self.layout
            .blit_changed_rows(rgba, &mut self.shown, fb_slice);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn format(bpp: u32, rgb: [(u32, u32); 3], alpha: (u32, u32)) -> Option<PixelFormat> {
        let field = |(offset, length)| FbBitfield {
            offset,
            length,
            msb_right: 0,
        };
        PixelFormat::from_var(&FbVarScreenInfo {
            bits_per_pixel: bpp,
            red: field(rgb[0]),
            green: field(rgb[1]),
            blue: field(rgb[2]),
            transp: field(alpha),
            ..FbVarScreenInfo::default()
        })
    }

    const RGB565: [(u32, u32); 3] = [(11, 5), (5, 6), (0, 5)];
    const RGB555: [(u32, u32); 3] = [(10, 5), (5, 5), (0, 5)];
    const RGB888: [(u32, u32); 3] = [(16, 8), (8, 8), (0, 8)];

    #[test]
    fn packs_pixels_from_the_reported_channel_layout() {
        let rgb565 = format(16, RGB565, (0, 0)).unwrap();
        assert_eq!(rgb565.pack(255, 0, 0), 0xf800);
        assert_eq!(rgb565.pack(0, 255, 0), 0x07e0);
        assert_eq!(rgb565.pack(0, 0, 255), 0x001f);

        // The same 16 bpp depth with another layout. Some drivers call it 15 bpp.
        for bpp in [15, 16] {
            let rgb555 = format(bpp, RGB555, (0, 0)).unwrap();
            assert_eq!(rgb555.bytes, 2);
            assert_eq!(rgb555.pack(255, 0, 0), 0x7c00);
            assert_eq!(rgb555.pack(0, 255, 0), 0x03e0);
            assert_eq!(rgb555.pack(0, 0, 255), 0x001f);
        }
        let argb1555 = format(16, RGB555, (15, 1)).unwrap();
        assert_eq!(argb1555.pack(0, 0, 0), 0x8000);

        let rgb888 = format(24, RGB888, (0, 0)).unwrap();
        assert_eq!(rgb888.bytes, 3);
        assert_eq!(rgb888.pack(0x12, 0x34, 0x56), 0x12_3456);

        let rgb30 = format(32, [(20, 10), (10, 10), (0, 10)], (0, 0)).unwrap();
        assert_eq!(rgb30.pack(255, 255, 255), 0x3fff_ffff);
    }

    #[test]
    fn empty_layout_uses_the_default_and_bad_layouts_are_rejected() {
        let empty = [(0, 0); 3];
        assert_eq!(format(16, empty, (0, 0)), format(16, RGB565, (0, 0)));
        assert_eq!(format(24, empty, (0, 0)), format(24, RGB888, (0, 0)));
        assert_eq!(format(8, empty, (0, 0)), None);
        // The red channel does not fit in a 16-bit pixel.
        assert_eq!(format(16, RGB888, (0, 0)), None);
    }

    fn layout(bpp: u32, rgb: [(u32, u32); 3], rotation: DisplayRotation) -> FbLayout {
        let format = format(bpp, rgb, (0, 0)).unwrap();
        FbLayout {
            phys_w: 2,
            phys_h: 3,
            // Padded lines, as many drivers report.
            line_length: 2 * format.bytes + 2,
            format,
            rotation,
        }
    }

    #[test]
    fn writes_24_bpp_pixels_with_line_padding() {
        let layout = layout(24, RGB888, DisplayRotation::Deg0);
        let mut rgba = vec![0u8; 2 * 3 * 4];
        rgba[4..8].copy_from_slice(&[0x12, 0x34, 0x56, 0xff]);
        let mut dst = vec![0xaa; layout.line_length * 3];
        layout.blit_changed_rows(&rgba, &mut Vec::new(), &mut dst);
        assert_eq!(dst[..8], [0, 0, 0, 0x56, 0x34, 0x12, 0xaa, 0xaa]);
    }

    #[test]
    fn copies_only_changed_rows() {
        for rotation in [
            DisplayRotation::Deg0,
            DisplayRotation::Deg90,
            DisplayRotation::Deg180,
            DisplayRotation::Deg270,
        ] {
            for (bpp, rgb) in [(16, RGB565), (24, RGB888), (32, RGB888)] {
                let layout = layout(bpp, rgb, rotation);
                let (lw, lh) = layout.logical_size();
                let mut rgba: Vec<u8> = (0..lw * lh * 4).map(|i| (i * 9) as u8).collect();
                let mut shown = Vec::new();
                let mut dst = vec![0u8; layout.line_length * 3];

                let rows = lh as usize;
                assert_eq!(layout.blit_changed_rows(&rgba, &mut shown, &mut dst), rows);
                assert_eq!(layout.blit_changed_rows(&rgba, &mut shown, &mut dst), 0);

                // Change the last logical row. The result must equal a full redraw.
                rgba[(rows - 1) * lw as usize * 4] ^= 0xff;
                assert_eq!(layout.blit_changed_rows(&rgba, &mut shown, &mut dst), 1);
                let mut full = vec![0u8; dst.len()];
                layout.blit_changed_rows(&rgba, &mut Vec::new(), &mut full);
                assert_eq!(dst, full, "{rotation:?} {bpp} bpp");
            }
        }
    }
}
