//! Draws lines of text on a rounded background into a layered window: the
//! speed meter's pill beside the RustyFiles dock, and the meter's hover tip.
//!
//! Neither has the taskbar behind it, so they bring their own background and
//! are composited with per-pixel alpha instead of a color key.

use std::ffi::c_void;

use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Transform};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BITMAPINFO,
    BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, GdiFlush, GetTextExtentPoint32W, HDC,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};

use crate::taskbar_widget::create_segoe_font;

/// The dock's own background colors for when its glass is unavailable.
const DARK_FILL: (u8, u8, u8) = (0x1C, 0x1C, 0x1E);
const LIGHT_FILL: (u8, u8, u8) = (0xF5, 0xF5, 0xF7);

/// Dimensions of a bubble, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    font_px: i32,
    pad_x: i32,
    pad_y: i32,
    radius: f32,
    dark_alpha: u8,
    light_alpha: u8,
    align_right: bool,
}

impl Style {
    /// A translucent pill `height` tall holding `line_count` lines.
    pub fn pill(line_count: usize, height: i32) -> Self {
        let two_lines = line_count > 1;
        let font_share = if two_lines { 28 } else { 35 };
        Self {
            font_px: (height * font_share / 100).max(6),
            pad_x: height * 3 / 10,
            // Pull two lines together so they clear the rounded ends.
            pad_y: if two_lines { height / 10 } else { 0 },
            radius: height as f32 / 2.0,
            dark_alpha: 0xB8,
            light_alpha: 0xC7,
            align_right: true,
        }
    }

    /// A nearly opaque tooltip at `dpi`.
    pub fn tip(dpi: i32) -> Self {
        let scale = |px: i32| (px * dpi + 48) / 96;
        Self {
            font_px: scale(12),
            pad_x: scale(12),
            pad_y: scale(8),
            radius: scale(8) as f32,
            dark_alpha: 0xF2,
            light_alpha: 0xF7,
            align_right: false,
        }
    }

    /// Height of a bubble with `line_count` lines.
    pub fn height(&self, line_count: usize) -> i32 {
        line_count as i32 * self.font_px * 3 / 2 + 2 * self.pad_y
    }
}

/// One line of the readout with its color packed as a Win32 `COLORREF`.
pub struct Line {
    /// Text to draw.
    pub text: String,
    /// Text color.
    pub color: u32,
}

/// Width of the bubble for `lines`, never narrower than `sample` needs, so it
/// keeps its size while the numbers change.
pub fn measure(lines: &[Line], sample: &str, style: &Style) -> i32 {
    let dc = unsafe { CreateCompatibleDC(None) };
    let font = create_segoe_font(style.font_px, ANTIALIASED_QUALITY);
    let old = unsafe { SelectObject(dc, font.into()) };
    let widest = lines
        .iter()
        .map(|line| line.text.as_str())
        .chain([sample])
        .map(|text| text_width(dc, text))
        .max()
        .unwrap_or(0);
    unsafe {
        SelectObject(dc, old);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(dc);
    }
    widest + 2 * style.pad_x
}

/// Moves the layered window to `rect` and paints the bubble in it.
pub fn draw(
    hwnd: HWND,
    rect: RECT,
    lines: &[Line],
    style: &Style,
    light: bool,
) -> windows::core::Result<()> {
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    let Some(background) = render_background(w, h, style, light) else {
        return Ok(());
    };

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    unsafe {
        let dc = CreateCompatibleDC(None);
        let bitmap = match CreateDIBSection(
            Some(dc),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        ) {
            Ok(bitmap) => bitmap,
            Err(err) => {
                let _ = DeleteDC(dc);
                return Err(err);
            }
        };
        let old = SelectObject(dc, bitmap.into());

        draw_text_mask(dc, lines, style, w, h);
        let _ = GdiFlush();
        let pixels = std::slice::from_raw_parts_mut(
            bits.cast::<u8>(),
            (w * h * 4) as usize,
        );
        composite(pixels, background.data(), lines, w as usize, h as usize);

        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        let updated = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&POINT {
                x: rect.left,
                y: rect.top,
            }),
            Some(&SIZE { cx: w, cy: h }),
            Some(dc),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        updated
    }
}

fn text_width(dc: HDC, text: &str) -> i32 {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut extent = SIZE::default();
    let _ = unsafe { GetTextExtentPoint32W(dc, &wide, &mut extent) };
    extent.cx
}

fn render_background(
    w: i32,
    h: i32,
    style: &Style,
    light: bool,
) -> Option<Pixmap> {
    let mut pixmap =
        Pixmap::new(u32::try_from(w).ok()?, u32::try_from(h).ok()?)?;
    let ((r, g, b), alpha) = if light {
        (LIGHT_FILL, style.light_alpha)
    } else {
        (DARK_FILL, style.dark_alpha)
    };
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(r, g, b, alpha));
    paint.anti_alias = true;

    let (w, h) = (w as f32, h as f32);
    let radius = style.radius.min(w / 2.0).min(h / 2.0);
    // Distance from a corner to the control point approximating its arc.
    let c = radius * (1.0 - 0.552_284_8);
    let mut path = PathBuilder::new();
    path.move_to(radius, 0.0);
    path.line_to(w - radius, 0.0);
    path.cubic_to(w - c, 0.0, w, c, w, radius);
    path.line_to(w, h - radius);
    path.cubic_to(w, h - c, w - c, h, w - radius, h);
    path.line_to(radius, h);
    path.cubic_to(c, h, 0.0, h - c, 0.0, h - radius);
    path.line_to(0.0, radius);
    path.cubic_to(0.0, c, c, 0.0, radius, 0.0);
    path.close();
    pixmap.fill_path(
        &path.finish()?,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
    Some(pixmap)
}

/// Draws the lines white on black, so each pixel holds the text's coverage.
/// GDI cannot write alpha itself.
fn draw_text_mask(dc: HDC, lines: &[Line], style: &Style, w: i32, h: i32) {
    let font = create_segoe_font(style.font_px, ANTIALIASED_QUALITY);
    let line_h = (h - 2 * style.pad_y) / lines.len().max(1) as i32;
    let align = if style.align_right { DT_RIGHT } else { DT_LEFT };
    unsafe {
        let old = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        for (index, line) in (0..).zip(lines) {
            let mut wide: Vec<u16> = line.text.encode_utf16().collect();
            let top = style.pad_y + index * line_h;
            let mut rect = RECT {
                left: style.pad_x,
                top,
                right: w - style.pad_x,
                bottom: top + line_h,
            };
            DrawTextW(
                dc,
                &mut wide,
                &mut rect,
                align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
        SelectObject(dc, old);
        let _ = DeleteObject(font.into());
    }
}

/// Turns the text mask in `pixels` (BGRA) into the finished premultiplied
/// picture: colored text over `background` (premultiplied RGBA).
fn composite(
    pixels: &mut [u8],
    background: &[u8],
    lines: &[Line],
    w: usize,
    h: usize,
) {
    let line_count = lines.len().max(1);
    for (index, (px, bg)) in pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(background.as_chunks::<4>().0)
        .enumerate()
    {
        let row = index / w;
        let line = (row * line_count / h).min(line_count - 1);
        let color = lines.get(line).map_or(0, |line| line.color);
        let [r, g, b, _] = color.to_le_bytes();
        let coverage = u32::from(px[1]);
        let over = |text: u8, under: u8| {
            ((u32::from(text) * coverage
                + u32::from(under) * (255 - coverage)
                + 127)
                / 255) as u8
        };
        *px = [
            over(b, bg[2]),
            over(g, bg[1]),
            over(r, bg[0]),
            over(255, bg[3]),
        ];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(color: u32) -> Line {
        Line {
            text: String::new(),
            color,
        }
    }

    #[test]
    fn composites_text_over_background_as_premultiplied_bgra() {
        // Full, no, and full coverage; the last row belongs to the second line.
        let mut pixels = [
            [255, 255, 255, 0],
            [0, 0, 0, 0],
            [0, 0, 0, 0],
            [255, 255, 255, 0],
        ]
        .concat();
        let background = [10, 20, 30, 184].repeat(4);
        let lines = [line(0x0003_0201), line(0x0006_0504)];
        composite(&mut pixels, &background, &lines, 2, 2);
        assert_eq!(pixels[0..4], [3, 2, 1, 255]);
        assert_eq!(pixels[4..8], [30, 20, 10, 184]);
        assert_eq!(pixels[12..16], [6, 5, 4, 255]);
    }

    #[test]
    fn background_is_a_pill_with_clear_corners() {
        let pixmap =
            render_background(80, 40, &Style::pill(1, 40), false).unwrap();
        let alpha = |x, y| pixmap.pixel(x, y).unwrap().alpha();
        assert_eq!(alpha(0, 0), 0);
        assert_eq!(alpha(79, 39), 0);
        assert_eq!(alpha(40, 20), 0xB8);
        assert_eq!(alpha(40, 1), 0xB8);
    }
}
