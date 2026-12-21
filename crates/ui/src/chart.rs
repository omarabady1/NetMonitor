//! Anti-aliased real-time speed chart renderer using `tiny-skia`.

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint,
    PathBuilder, Pixmap, Point, Shader, SpreadMode, Stroke, Transform,
};

/// Single 1-second download/upload speed sample.
#[derive(Debug, Clone, Copy, Default)]
pub struct RateSample {
    /// Download rate in bytes per second.
    pub down_bps: u64,
    /// Upload rate in bytes per second.
    pub up_bps: u64,
}

/// Renders a dual-series (Download + Upload) real-time area chart into a
/// [`slint::Image`] and returns `(image, y_max_bps)`.
pub fn render_speed_chart(
    samples: &[RateSample],
    capacity: usize,
    width: u32,
    height: u32,
    is_dark: bool,
) -> (Image, u64) {
    let w = width.max(64);
    let h = height.max(32);
    let mut pixmap = Pixmap::new(w, h).expect("valid chart pixmap");

    let raw_max = samples
        .iter()
        .map(|s| s.down_bps.max(s.up_bps))
        .max()
        .unwrap_or(0);
    let y_max = nice_ceil_bps(raw_max);

    draw_grid(&mut pixmap, w as f32, h as f32, is_dark);

    if samples.len() >= 2 {
        let (down_stroke, down_top, up_stroke, up_top) = if is_dark {
            (
                Color::from_rgba8(45, 212, 191, 255),
                Color::from_rgba8(45, 212, 191, 78),
                Color::from_rgba8(129, 140, 248, 255),
                Color::from_rgba8(129, 140, 248, 60),
            )
        } else {
            (
                Color::from_rgba8(13, 148, 136, 255),
                Color::from_rgba8(13, 148, 136, 60),
                Color::from_rgba8(79, 70, 229, 255),
                Color::from_rgba8(79, 70, 229, 46),
            )
        };

        draw_series(
            &mut pixmap,
            samples,
            capacity,
            y_max,
            |s| s.up_bps,
            up_stroke,
            up_top,
            2.0,
        );
        draw_series(
            &mut pixmap,
            samples,
            capacity,
            y_max,
            |s| s.down_bps,
            down_stroke,
            down_top,
            2.5,
        );
    }

    let buf =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(pixmap.data(), w, h);
    (Image::from_rgba8(buf), y_max)
}

fn draw_grid(pixmap: &mut Pixmap, w: f32, h: f32, is_dark: bool) {
    let mut paint = Paint::default();
    paint.set_color(if is_dark {
        Color::from_rgba8(255, 255, 255, 18)
    } else {
        Color::from_rgba8(15, 23, 42, 20)
    });
    let stroke = Stroke {
        width: 1.0,
        ..Default::default()
    };

    for frac in [0.25f32, 0.50, 0.75] {
        let y = (h * frac).round() + 0.5;
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, y);
        pb.line_to(w, y);
        if let Some(path) = pb.finish() {
            pixmap.stroke_path(
                &path,
                &paint,
                &stroke,
                Transform::identity(),
                None,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_series(
    pixmap: &mut Pixmap,
    samples: &[RateSample],
    capacity: usize,
    y_max: u64,
    extract: impl Fn(&RateSample) -> u64,
    line_color: Color,
    fill_top: Color,
    stroke_width: f32,
) {
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let pad_top = 8.0f32;
    let pad_bottom = 4.0f32;
    let plot_h = (h - pad_top - pad_bottom).max(1.0);
    let slots = capacity.max(2) as f32;
    let step_x = w / (slots - 1.0);
    let offset = capacity.saturating_sub(samples.len()) as f32;

    let mut line_pb = PathBuilder::new();
    let mut area_pb = PathBuilder::new();
    let mut first_x = 0.0f32;
    let mut last_x = 0.0f32;

    for (i, sample) in samples.iter().enumerate() {
        let x = ((offset + i as f32) * step_x).clamp(0.0, w);
        let ratio =
            (extract(sample) as f64 / y_max.max(1) as f64).clamp(0.0, 1.0);
        let y = pad_top + plot_h * (1.0 - ratio as f32);
        if i == 0 {
            first_x = x;
            line_pb.move_to(x, y);
            area_pb.move_to(x, h);
            area_pb.line_to(x, y);
        } else {
            line_pb.line_to(x, y);
            area_pb.line_to(x, y);
        }
        last_x = x;
    }

    area_pb.line_to(last_x, h);
    area_pb.line_to(first_x, h);
    area_pb.close();

    if let Some(area) = area_pb.finish()
        && let Some(shader) = make_vertical_gradient(pad_top, h, fill_top)
    {
        let paint = Paint {
            shader,
            anti_alias: true,
            ..Default::default()
        };
        pixmap.fill_path(
            &area,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    if let Some(line) = line_pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(line_color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: stroke_width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&line, &paint, &stroke, Transform::identity(), None);
    }
}

fn make_vertical_gradient(
    top: f32,
    bottom: f32,
    top_color: Color,
) -> Option<Shader<'static>> {
    let transparent = Color::from_rgba(
        top_color.red(),
        top_color.green(),
        top_color.blue(),
        0.0,
    )?;
    LinearGradient::new(
        Point::from_xy(0.0, top),
        Point::from_xy(0.0, bottom),
        vec![
            GradientStop::new(0.0, top_color),
            GradientStop::new(1.0, transparent),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    )
}

/// Single historical time bucket for stacked usage bar charts.
#[derive(Debug, Clone, Copy, Default)]
pub struct UsageBucket {
    /// Downloaded bytes in this bucket.
    pub bytes_down: u64,
    /// Uploaded bytes in this bucket.
    pub bytes_up: u64,
}

/// Renders a stacked Download + Upload bar chart into a [`slint::Image`] and
/// returns `(image, y_max_bytes)`.
pub fn render_usage_bar_chart(
    buckets: &[UsageBucket],
    width: u32,
    height: u32,
    is_dark: bool,
) -> (Image, u64) {
    let w = width.max(64);
    let h = height.max(32);
    let mut pixmap = Pixmap::new(w, h).expect("valid chart pixmap");

    let raw_max = buckets
        .iter()
        .map(|b| b.bytes_down.saturating_add(b.bytes_up))
        .max()
        .unwrap_or(0);
    let y_max = nice_ceil_bytes(raw_max);

    draw_grid(&mut pixmap, w as f32, h as f32, is_dark);

    if !buckets.is_empty() {
        let (down_color, up_color) = if is_dark {
            (
                Color::from_rgba8(45, 212, 191, 225),
                Color::from_rgba8(129, 140, 248, 225),
            )
        } else {
            (
                Color::from_rgba8(13, 148, 136, 225),
                Color::from_rgba8(79, 70, 229, 225),
            )
        };
        draw_stacked_bars(&mut pixmap, buckets, y_max, down_color, up_color);
    }

    let buf =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(pixmap.data(), w, h);
    (Image::from_rgba8(buf), y_max)
}

fn draw_stacked_bars(
    pixmap: &mut Pixmap,
    buckets: &[UsageBucket],
    y_max: u64,
    down_color: Color,
    up_color: Color,
) {
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let pad_top = 10.0f32;
    let pad_bottom = 4.0f32;
    let plot_h = (h - pad_top - pad_bottom).max(1.0);
    let n = buckets.len().max(1) as f32;
    let slot_w = w / n;
    let gap = (slot_w * 0.24).clamp(2.0, 14.0);
    let bar_w = (slot_w - gap).max(2.0);
    let base_y = h - pad_bottom;

    let mut down_paint = Paint::default();
    down_paint.set_color(down_color);
    down_paint.anti_alias = true;

    let mut up_paint = Paint::default();
    up_paint.set_color(up_color);
    up_paint.anti_alias = true;

    for (i, bucket) in buckets.iter().enumerate() {
        let total = bucket.bytes_down.saturating_add(bucket.bytes_up);
        if total == 0 {
            continue;
        }
        let x = i as f32 * slot_w + gap * 0.5;
        let down_h = ((bucket.bytes_down as f64 / y_max.max(1) as f64)
            .clamp(0.0, 1.0) as f32)
            * plot_h;
        let up_h = ((bucket.bytes_up as f64 / y_max.max(1) as f64)
            .clamp(0.0, 1.0) as f32)
            * plot_h;

        let down_h = if bucket.bytes_down > 0 {
            down_h.max(2.0)
        } else {
            0.0
        };
        let up_h = if bucket.bytes_up > 0 {
            up_h.max(2.0)
        } else {
            0.0
        };

        if down_h > 0.0 {
            fill_rect(
                pixmap,
                x,
                (base_y - down_h).max(pad_top),
                bar_w,
                down_h.min(plot_h),
                &down_paint,
            );
        }
        if up_h > 0.0 {
            let up_bottom = (base_y - down_h).max(pad_top);
            let up_top = (up_bottom - up_h).max(pad_top);
            let clamped_h = (up_bottom - up_top).max(0.0);
            if clamped_h > 0.0 {
                fill_rect(pixmap, x, up_top, bar_w, clamped_h, &up_paint);
            }
        }
    }
}

fn fill_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    paint: &Paint<'_>,
) {
    if let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) {
        pixmap.fill_rect(rect, paint, Transform::identity(), None);
    }
}

/// Snaps `peak_bytes` upward to a clean Y-axis ceiling for usage bar charts.
pub fn nice_ceil_bytes(peak_bytes: u64) -> u64 {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    const LADDER: &[u64] = &[
        100 * KB,
        512 * KB,
        MB,
        5 * MB,
        10 * MB,
        25 * MB,
        50 * MB,
        100 * MB,
        250 * MB,
        512 * MB,
        GB,
        2 * GB,
        5 * GB,
        10 * GB,
        25 * GB,
        50 * GB,
        100 * GB,
        250 * GB,
        500 * GB,
        1024 * GB,
    ];
    let target = peak_bytes.saturating_add(peak_bytes / 10);
    for &step in LADDER {
        if target <= step {
            return step;
        }
    }
    target.max(1024 * GB)
}

/// Snaps `peak_bps` upward to a clean chart Y-axis ceiling so the scale stays
/// visually steady during live updates.
pub fn nice_ceil_bps(peak_bps: u64) -> u64 {
    const LADDER: &[u64] = &[
        10 * 1024,
        25 * 1024,
        50 * 1024,
        100 * 1024,
        250 * 1024,
        512 * 1024,
        1024 * 1024,
        2 * 1024 * 1024,
        5 * 1024 * 1024,
        10 * 1024 * 1024,
        25 * 1024 * 1024,
        50 * 1024 * 1024,
        100 * 1024 * 1024,
        250 * 1024 * 1024,
        512 * 1024 * 1024,
        1024 * 1024 * 1024,
    ];
    let target = peak_bps.saturating_add(peak_bps / 8);
    for &step in LADDER {
        if target <= step {
            return step;
        }
    }
    target.max(1024 * 1024 * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nice_ceil_picks_clean_steps() {
        assert_eq!(nice_ceil_bps(0), 10 * 1024);
        assert_eq!(nice_ceil_bps(400 * 1024), 512 * 1024);
        assert_eq!(nice_ceil_bps(3_500_000), 5 * 1024 * 1024);
    }

    #[test]
    fn renders_chart_without_panicking() {
        let samples = vec![
            RateSample {
                down_bps: 100_000,
                up_bps: 20_000,
            },
            RateSample {
                down_bps: 500_000,
                up_bps: 40_000,
            },
            RateSample {
                down_bps: 300_000,
                up_bps: 15_000,
            },
        ];
        let (_img, y_max) = render_speed_chart(&samples, 300, 600, 160, true);
        assert!(y_max >= 500_000);
    }

    #[test]
    fn renders_usage_bar_chart_without_panicking() {
        let buckets = vec![
            UsageBucket {
                bytes_down: 10 * 1024 * 1024,
                bytes_up: 2 * 1024 * 1024,
            },
            UsageBucket::default(),
            UsageBucket {
                bytes_down: 40 * 1024 * 1024,
                bytes_up: 5 * 1024 * 1024,
            },
        ];
        let (_img, y_max) = render_usage_bar_chart(&buckets, 800, 220, false);
        assert!(y_max >= 45 * 1024 * 1024);
    }
}
