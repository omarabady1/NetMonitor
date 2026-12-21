//! Direct Windows executable icon extraction into Slint RGBA pixel buffers.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};

use protocol::AppKey;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use tiny_skia::{
    Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDIBits, GetObjectW, HBITMAP,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetIconInfo, HICON, ICONINFO,
};
use windows::core::PCWSTR;

/// Caches extracted Windows executable icons as native [`slint::Image`]s.
pub struct IconCache {
    cache: HashMap<String, Option<SharedPixelBuffer<Rgba8Pixel>>>,
    fallback_app: SharedPixelBuffer<Rgba8Pixel>,
    fallback_system: SharedPixelBuffer<Rgba8Pixel>,
    fallback_unknown: SharedPixelBuffer<Rgba8Pixel>,
}

impl IconCache {
    /// Creates an [`IconCache`] with pre-rendered crisp vector fallback icons.
    pub fn new() -> Self {
        Self {
            cache: HashMap::new(),
            fallback_app: render_fallback_badge(
                Color::from_rgba8(71, 85, 105, 255),
                true,
            ),
            fallback_system: render_fallback_badge(
                Color::from_rgba8(13, 148, 136, 255),
                false,
            ),
            fallback_unknown: render_fallback_badge(
                Color::from_rgba8(100, 116, 139, 200),
                false,
            ),
        }
    }

    /// Returns a [`slint::Image`] for the given `app_key` and optional
    /// `exe_path`, extracting and caching the `.exe` icon on first lookup.
    pub fn icon_for(&mut self, app_key: &str, exe_path: Option<&str>) -> Image {
        if let Some(path) = exe_path {
            let key = path.to_lowercase();
            let entry = self
                .cache
                .entry(key)
                .or_insert_with(|| extract_exe_icon(path));
            if let Some(buf) = entry {
                return Image::from_rgba8(buf.clone());
            }
        }
        if app_key == AppKey::SYSTEM {
            Image::from_rgba8(self.fallback_system.clone())
        } else if app_key == AppKey::UNKNOWN {
            Image::from_rgba8(self.fallback_unknown.clone())
        } else {
            Image::from_rgba8(self.fallback_app.clone())
        }
    }
}

fn extract_exe_icon(exe_path: &str) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let wide: Vec<u16> =
        exe_path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut info = SHFILEINFOW::default();
    let res = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if res == 0 || info.hIcon.is_invalid() {
        return None;
    }
    let buf = hicon_to_buffer(info.hIcon);
    let _ = unsafe { DestroyIcon(info.hIcon) };
    buf
}

fn hicon_to_buffer(hicon: HICON) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let mut icon_info = ICONINFO::default();
    unsafe { GetIconInfo(hicon, &mut icon_info).ok()? };

    let result = if !icon_info.hbmColor.is_invalid() {
        extract_color_bitmap(icon_info.hbmColor, icon_info.hbmMask)
    } else {
        None
    };

    if !icon_info.hbmColor.is_invalid() {
        let _ = unsafe { DeleteObject(icon_info.hbmColor.into()) };
    }
    if !icon_info.hbmMask.is_invalid() {
        let _ = unsafe { DeleteObject(icon_info.hbmMask.into()) };
    }
    result
}

fn extract_color_bitmap(
    hbm_color: HBITMAP,
    hbm_mask: HBITMAP,
) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let mut bmp: BITMAP = unsafe { zeroed() };
    let got = unsafe {
        GetObjectW(
            hbm_color.into(),
            size_of::<BITMAP>() as i32,
            Some((&mut bmp as *mut BITMAP).cast::<c_void>()),
        )
    };
    if got == 0 || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 {
        return None;
    }

    let width = bmp.bmWidth as u32;
    let height = bmp.bmHeight as u32;
    let mut pixels = read_bgra_pixels(hbm_color, width, height)?;

    let has_alpha = pixels.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
    if !has_alpha {
        apply_mask_alpha(&mut pixels, hbm_mask, width, height);
    }

    for px in pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &pixels, width, height,
    ))
}

fn read_bgra_pixels(hbm: HBITMAP, width: u32, height: u32) -> Option<Vec<u8>> {
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return None;
    }
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut buf = vec![0u8; (width * height * 4) as usize];
    let lines = unsafe {
        GetDIBits(
            dc,
            hbm,
            0,
            height,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    let _ = unsafe { DeleteDC(dc) };
    (lines > 0).then_some(buf)
}

fn apply_mask_alpha(
    pixels: &mut [u8],
    hbm_mask: HBITMAP,
    width: u32,
    height: u32,
) {
    if !hbm_mask.is_invalid()
        && let Some(mask) = read_bgra_pixels(hbm_mask, width, height)
    {
        for (px, m) in pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(mask.as_chunks::<4>().0.iter())
        {
            px[3] = if m[0] == 0 { 255 } else { 0 };
        }
        return;
    }
    for px in pixels.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
}

fn render_fallback_badge(
    accent: Color,
    is_window: bool,
) -> SharedPixelBuffer<Rgba8Pixel> {
    let size = 32u32;
    let mut pixmap = Pixmap::new(size, size).expect("valid 32x32 pixmap");

    let mut bg = Paint::default();
    bg.set_color(accent);
    bg.anti_alias = true;
    if let Some(rect) = rounded_rect_path(2.0, 2.0, 28.0, 28.0, 7.0) {
        pixmap.fill_path(
            &rect,
            &bg,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    let mut fg = Paint::default();
    fg.set_color(Color::from_rgba8(248, 250, 252, 235));
    fg.anti_alias = true;
    let stroke = Stroke {
        width: 2.0,
        ..Default::default()
    };
    if is_window {
        if let Some(frame) = rounded_rect_path(8.0, 9.0, 16.0, 14.0, 2.5) {
            pixmap.stroke_path(
                &frame,
                &fg,
                &stroke,
                Transform::identity(),
                None,
            );
        }
        let mut pb = PathBuilder::new();
        pb.move_to(8.0, 13.5);
        pb.line_to(24.0, 13.5);
        if let Some(line) = pb.finish() {
            pixmap.stroke_path(
                &line,
                &fg,
                &stroke,
                Transform::identity(),
                None,
            );
        }
    } else if let Some(inner) = rounded_rect_path(10.0, 10.0, 12.0, 12.0, 6.0) {
        pixmap.stroke_path(&inner, &fg, &stroke, Transform::identity(), None);
    }

    SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(pixmap.data(), size, size)
}

fn rounded_rect_path(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    pb.finish()
}
