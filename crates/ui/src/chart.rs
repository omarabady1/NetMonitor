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
}
