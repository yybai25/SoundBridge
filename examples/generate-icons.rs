//! Rebuild SoundBridge's multi-resolution ICO files and PNG logo using Windows GDI+.

use std::{env, fs, io, path::PathBuf, ptr};
use windows::Win32::Graphics::GdiPlus as gd;
use windows::Win32::System::Com::{
    STREAM_SEEK_END, STREAM_SEEK_SET, StructuredStorage::CreateStreamOnHGlobal,
};
use windows::core::GUID;

const APP_SIZES: &[u16] = &[16, 20, 24, 32, 40, 48, 64, 256];
const TRAY_SIZES: &[u16] = &[16, 20, 24, 32, 40, 48];
const PNG_ENCODER: GUID = GUID::from_u128(0x557cf406_1a04_11d3_9a73_0000f81ef32e);
// GDI+ PixelFormat32bppARGB (indexed format id, bpp, GDI, alpha and canonical flags).
const ARGB32: i32 = 0x26200A;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn check(status: gd::Status) -> io::Result<()> {
    if status == gd::Ok {
        Ok(())
    } else {
        Err(io::Error::other(format!("GDI+ status {}", status.0)))
    }
}

struct GdiPlus(usize);
impl GdiPlus {
    fn start() -> Result<Self> {
        let mut token = 0;
        let input = gd::GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        // SAFETY: the version-1 startup struct and token storage are valid for this call.
        check(unsafe { gd::GdiplusStartup(&mut token, &input, ptr::null_mut()) })?;
        Ok(Self(token))
    }
}
impl Drop for GdiPlus {
    fn drop(&mut self) {
        // SAFETY: all drawing objects are dropped before the startup token.
        unsafe { gd::GdiplusShutdown(self.0) }
    }
}

struct Object<T> {
    ptr: *mut T,
    release: unsafe fn(*mut T) -> gd::Status,
}
impl<T> Object<T> {
    /// # Safety
    /// On success, create must return an owned GDI+ object compatible with release.
    unsafe fn new(
        create: impl FnOnce(*mut *mut T) -> gd::Status,
        release: unsafe fn(*mut T) -> gd::Status,
    ) -> Result<Self> {
        let mut ptr = ptr::null_mut();
        check(create(&mut ptr))?;
        Ok(Self { ptr, release })
    }
}
impl<T> Drop for Object<T> {
    fn drop(&mut self) {
        // SAFETY: new pairs each owned handle with the matching GDI+ destructor.
        unsafe {
            (self.release)(self.ptr);
        }
    }
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, diameter: f32) -> Result<Object<gd::GpPath>> {
    // SAFETY: path is uniquely owned, and its four arcs are drawn before it is released.
    unsafe {
        let path = Object::new(
            |out| gd::GdipCreatePath(gd::FillModeAlternate, out),
            gd::GdipDeletePath,
        )?;
        for (x, y, angle) in [
            (x, y, 180.),
            (x + w - diameter, y, 270.),
            (x + w - diameter, y + h - diameter, 0.),
            (x, y + h - diameter, 90.),
        ] {
            // The app tile's arcs anchored to either axis were snapped to whole pixels.
            let (x, y, diameter) = if x == 0. || y == 0. {
                (
                    x.round_ties_even(),
                    y.round_ties_even(),
                    diameter.round_ties_even(),
                )
            } else {
                (x, y, diameter)
            };
            check(gd::GdipAddPathArc(
                path.ptr, x, y, diameter, diameter, angle, 90.,
            ))?;
        }
        check(gd::GdipClosePathFigure(path.ptr))?;
        Ok(path)
    }
}

fn pen(color: u32, width: f32) -> Result<Object<gd::GpPen>> {
    // SAFETY: the created pen is kept alive for each cap and join operation.
    unsafe {
        let pen = Object::new(
            |out| gd::GdipCreatePen1(color, width, gd::UnitWorld, out),
            gd::GdipDeletePen,
        )?;
        check(gd::GdipSetPenStartCap(pen.ptr, gd::LineCapRound))?;
        check(gd::GdipSetPenEndCap(pen.ptr, gd::LineCapRound))?;
        Ok(pen)
    }
}

#[derive(Clone, Copy)]
enum Icon {
    App,
    Tray { color: u32, wave_alpha: u8 },
}

fn glyph(
    g: &Object<gd::GpGraphics>,
    origin: f32,
    size: f32,
    color: u32,
    wave_alpha: u8,
) -> Result<()> {
    let width = (size * 0.085).max(1.4);
    let outline = pen(0xff00_0000 | color, width)?;
    let waves = pen(u32::from(wave_alpha) << 24 | color, width)?;
    let pos = |part| origin + size * part;
    let body = rounded_rect(pos(0.12), pos(0.10), size * 0.34, size * 0.8, size * 0.18)?;
    // SAFETY: the graphics, pens, and path are live on this drawing thread.
    unsafe {
        check(gd::GdipSetPenLineJoin(outline.ptr, gd::LineJoinRound))?;
        check(gd::GdipDrawPath(g.ptr, outline.ptr, body.ptr))?;
        check(gd::GdipDrawLine(
            g.ptr,
            outline.ptr,
            pos(0.25),
            pos(0.76),
            pos(0.33),
            pos(0.76),
        ))?;
        for radius in [size * 0.17, size * 0.33] {
            // The original art used the integer overload for the two wave arcs.
            let start = (pos(0.5) - radius).round_ties_even() as i32;
            let diameter = (2. * radius).round_ties_even() as i32;
            check(gd::GdipDrawArcI(
                g.ptr, waves.ptr, start, start, diameter, diameter, -48., 96.,
            ))?;
        }
    }
    Ok(())
}

fn draw(g: &Object<gd::GpGraphics>, size: f32, icon: Icon) -> Result<()> {
    if let Icon::Tray { color, wave_alpha } = icon {
        return glyph(g, 0., size, color, wave_alpha);
    }
    let tile = rounded_rect(0., 0., size - 1., size - 1., size * 0.44)?;
    let start = gd::PointF { X: 0., Y: 0. };
    let end = gd::PointF { X: size, Y: size };
    // SAFETY: GpLineGradient is a GpBrush, and the brush owns this GDI+ allocation.
    unsafe {
        let brush: Object<gd::GpBrush> = Object::new(
            |out| {
                gd::GdipCreateLineBrush(
                    &start,
                    &end,
                    0xff2f7bff,
                    0xff8a4dff,
                    gd::WrapModeTile,
                    out.cast(),
                )
            },
            gd::GdipDeleteBrush,
        )?;
        check(gd::GdipFillPath(g.ptr, brush.ptr, tile.ptr))?;
    }
    glyph(g, size * 0.16, size * 0.68, 0xffffff, 255)
}

fn frame(size: u16, icon: Icon) -> Result<Vec<u8>> {
    let dim = i32::from(size);
    // SAFETY: GpBitmap is a GpImage, and requesting a null scan buffer lets GDI+ own the pixels.
    let bitmap: Object<gd::GpImage> = unsafe {
        Object::new(
            |out| gd::GdipCreateBitmapFromScan0(dim, dim, 0, ARGB32, None, out.cast()),
            gd::GdipDisposeImage,
        )?
    };
    // SAFETY: bitmap owns a GpBitmap; specify the assets' 96 DPI independently of monitor scaling.
    check(unsafe { gd::GdipBitmapSetResolution(bitmap.ptr.cast(), 96., 96.) })?;
    {
        // SAFETY: the parent bitmap stays alive for the entire graphics lifetime.
        let g = unsafe {
            Object::new(
                |out| gd::GdipGetImageGraphicsContext(bitmap.ptr, out),
                gd::GdipDeleteGraphics,
            )?
        };
        // SAFETY: all operations target the live graphics context for this bitmap.
        unsafe {
            check(gd::GdipSetSmoothingMode(g.ptr, gd::SmoothingModeAntiAlias))?;
            check(gd::GdipSetPixelOffsetMode(
                g.ptr,
                gd::PixelOffsetModeHighQuality,
            ))?;
            check(gd::GdipGraphicsClear(g.ptr, 0x00ffffff))?;
        }
        draw(&g, f32::from(size), icon)?;
    }
    // SAFETY: the stream owns its newly allocated HGLOBAL and stays alive through the read.
    unsafe {
        let stream = CreateStreamOnHGlobal(Default::default(), true)?;
        check(gd::GdipSaveImageToStream(
            bitmap.ptr,
            &stream,
            &PNG_ENCODER,
            ptr::null(),
        ))?;
        let mut length = 0;
        stream.Seek(0, STREAM_SEEK_END, Some(&mut length))?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let length: u32 = length.try_into()?;
        let mut png = vec![0; length as usize];
        let mut read = 0;
        stream
            .Read(png.as_mut_ptr().cast(), length, Some(&mut read))
            .ok()?;
        if read != length {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        Ok(png)
    }
}

fn frames(sizes: &[u16], icon: Icon) -> Result<Vec<Vec<u8>>> {
    sizes.iter().map(|&size| frame(size, icon)).collect()
}

fn ico(sizes: &[u16], pngs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0, 0, 1, 0];
    out.extend((sizes.len() as u16).to_le_bytes());
    let mut offset = (6 + 16 * sizes.len()) as u32;
    for (&dimension, png) in sizes.iter().zip(pngs) {
        // An ICO directory encodes 256 pixels as zero.
        out.extend([dimension as u8, dimension as u8, 0, 0, 1, 0, 32, 0]);
        out.extend((png.len() as u32).to_le_bytes());
        out.extend(offset.to_le_bytes());
        offset += png.len() as u32;
    }
    for png in pngs {
        out.extend(png);
    }
    out
}

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let out = match args.next() {
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Assets"),
        Some(arg) if arg == "--out-dir" || arg.eq_ignore_ascii_case("-OutDir") => {
            PathBuf::from(args.next().ok_or("missing output directory")?)
        }
        Some(path) => PathBuf::from(path),
    };
    if args.next().is_some() {
        return Err("expected a single output directory".into());
    }
    let _gdiplus = GdiPlus::start()?;
    let tray = out.join("Tray");
    fs::create_dir_all(&tray)?;
    let app = frames(APP_SIZES, Icon::App)?;
    fs::write(out.join("SoundBridge.ico"), ico(APP_SIZES, &app))?;
    fs::write(out.join("Logo.png"), &app[APP_SIZES.len() - 1])?;
    for (theme, color) in [("light", 0x1a1a1a), ("dark", 0xffffff)] {
        for (state, wave_alpha) in [("idle", 90), ("active", 255)] {
            let pngs = frames(TRAY_SIZES, Icon::Tray { color, wave_alpha })?;
            fs::write(
                tray.join(format!("tray-{theme}-{state}.ico")),
                ico(TRAY_SIZES, &pngs),
            )?;
        }
    }
    println!("Icons written to {}", out.display());
    Ok(())
}
