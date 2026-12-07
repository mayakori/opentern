//! Windows system text has no per-span foreground color. Add a local price image
//! to the native toast while keeping the full accessible text and protocol activation.
use super::alerts::num;
use opentern_series::Rgba;
use resvg::tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Transform};
use skrifa::{
    FontRef, MetadataProvider,
    instance::{LocationRef, Size},
    outline::{DrawSettings, OutlinePen},
};
use std::{
    fs,
    io::Write,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
pub(crate) struct PriceBadge {
    pub caption: String,
    pub color: Rgba,
    pub level: Option<f64>,
    pub market: Option<f64>,
}

struct Pen<'a> {
    path: &'a mut PathBuilder,
    x: f32,
    y: f32,
}
impl OutlinePen for Pen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to(self.x + x, self.y - y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(self.x + x, self.y - y);
    }
    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        self.path.quad_to(self.x + a, self.y - b, self.x + x, self.y - y);
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.path
            .cubic_to(self.x + a, self.y - b, self.x + c, self.y - d, self.x + x, self.y - y);
    }
    fn close(&mut self) {
        self.path.close();
    }
}

fn draw_text(
    canvas: &mut Pixmap,
    font: &FontRef<'_>,
    text: &str,
    (x, y): (f32, f32),
    pixels: f32,
    width: f32,
    color: Color,
) -> Option<()> {
    let chars = font.charmap();
    let location = LocationRef::default();
    let measures = font.glyph_metrics(Size::new(pixels), location);
    let advance: f32 = text.chars().filter_map(|c| measures.advance_width(chars.map(c)?)).sum();
    let size = Size::new(pixels * (width / advance.max(1.0)).min(1.0));
    let metrics = font.glyph_metrics(size, location);
    let glyphs = font.outline_glyphs();
    let mut path = PathBuilder::new();
    let mut pen = Pen { path: &mut path, x, y };
    for ch in text.chars() {
        let id = chars.map(ch)?;
        if !ch.is_whitespace() {
            glyphs
                .get(id)?
                .draw(DrawSettings::unhinted(size, location), &mut pen)
                .ok()?;
        }
        pen.x += metrics.advance_width(id)?;
    }
    let mut paint = Paint::default();
    paint.set_color(color);
    canvas.fill_path(&path.finish()?, &paint, FillRule::Winding, Transform::identity(), None);
    Some(())
}

impl PriceBadge {
    pub fn image_uri(&self, dir: &Path) -> Option<String> {
        let mut canvas = Pixmap::new(600, 88)?;
        let font = FontRef::new(include_bytes!("../assets/fonts/Inter-SemiBold.ttf")).ok()?;
        let c = self.color;
        // Keep the selected candle color readable even when it is pure white or black.
        let light_ink = (0.2126 * f32::from(c.r()) + 0.7152 * f32::from(c.g()) + 0.0722 * f32::from(c.b())) > 112.0;
        let (bg, caption) = if light_ink {
            (
                Color::from_rgba8(18, 21, 28, 255),
                Color::from_rgba8(179, 187, 200, 255),
            )
        } else {
            (
                Color::from_rgba8(248, 249, 252, 255),
                Color::from_rgba8(75, 82, 95, 255),
            )
        };
        canvas.fill(bg);
        let ink = Color::from_rgba8(c.r(), c.g(), c.b(), c.a());
        let values: Vec<_> = [("Alert level", self.level), ("Market price", self.market)]
            .into_iter()
            .filter_map(|(label, v)| v.filter(|n| n.is_finite()).map(|n| (label, n)))
            .collect();
        if values.is_empty() {
            return None;
        }
        let width = 600.0 / values.len() as f32;
        for (index, (label, value)) in values.into_iter().enumerate() {
            let x = 14.0 + width * index as f32;
            draw_text(&mut canvas, &font, label, (x, 28.0), 20.0, width - 28.0, caption)?;
            draw_text(&mut canvas, &font, &num(value), (x, 70.0), 36.0, width - 28.0, ink)?;
        }
        fs::create_dir_all(dir).ok()?;
        prune_old(dir);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_nanos();
        let path = dir.join(format!("crossing-{}-{stamp}.png", std::process::id()));
        let bytes = canvas.encode_png().ok()?;
        let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&path).ok()?;
        f.write_all(&bytes).ok()?;
        drop(f);
        Some(url::Url::from_file_path(path.canonicalize().ok()?).ok()?.to_string())
    }
}

fn prune_old(dir: &Path) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let Ok(mut last) = LAST.lock() else { return };
    let day = Duration::from_secs(86_400);
    if last.is_some_and(|t| t.elapsed() < day) {
        return;
    }
    *last = Some(Instant::now());
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(key) = name
            .to_str()
            .and_then(|s| s.strip_prefix("crossing-"))
            .and_then(|s| s.strip_suffix(".png"))
        else {
            continue;
        };
        if !key
            .split_once('-')
            .is_some_and(|(pid, ns)| pid.parse::<u32>().is_ok() && ns.parse::<u128>().is_ok())
        {
            continue;
        }
        if entry.file_type().is_ok_and(|t| t.is_file())
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > 8 * day)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}
