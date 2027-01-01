//! Draws text into pictures: quote bubbles and memes. Everything happens in this process, no
//! outside service sees the messages.

use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use cosmic_text::{
    Align, Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, Style, SwashCache, Weight,
    Wrap, fontdb,
};
use image::imageops::FilterType;
use image::{DynamicImage, Rgba, RgbaImage, imageops};

use crate::imaging::decode;
use crate::util::lock;

/// Open Sans for text and a plain emoji font, so that this works on a bare server. Other scripts
/// and colorful emoji come from the fonts of the system, if it has them.
static FONTS: LazyLock<Mutex<(FontSystem, SwashCache)>> = LazyLock::new(|| {
    let mut db = fontdb::Database::new();
    let mut add = |font: &'static [u8]| {
        db.load_font_source(fontdb::Source::Binary(Arc::new(font)));
    };
    add(include_bytes!("../assets/OpenSans-Regular.ttf"));
    add(include_bytes!("../assets/OpenSans-Italic.ttf"));
    add(include_bytes!("../assets/OpenSans-Bold.ttf"));
    add(include_bytes!("../assets/OpenSans-ExtraBold.ttf"));
    add(include_bytes!("../assets/NotoEmoji-Regular.ttf"));
    db.load_system_fonts();
    // Android
    db.load_fonts_dir("/system/fonts");
    let names = db.faces().flat_map(|f| &f.families).map(|(n, _)| n);
    let color = names.filter(|n| n.contains("Color Emoji")).min().cloned();
    let _ = EMOJI.set(color.unwrap_or_else(|| "Noto Emoji".into()));
    db.set_sans_serif_family("Open Sans");
    // Whatever fixed-width font there is. Without any, code just looks like other text.
    let known = ["DejaVu Sans Mono", "Noto Sans Mono", "Liberation Mono", "Droid Sans Mono"];
    let fixed = known.iter().find(|n| db.faces().any(|f| f.families.iter().any(|(x, _)| x == *n)));
    db.set_monospace_family(*fixed.unwrap_or(&"Open Sans"));
    Mutex::new((FontSystem::new_with_locale_and_db("id".into(), db), SwashCache::new()))
});

/// Family used for emoji. Named explicitly, because many text fonts contain a few emoji of their
/// own, and leaving the choice to font fallback gives a mix of styles.
static EMOJI: OnceLock<String> = OnceLock::new();

fn is_emoji(c: char) -> bool {
    matches!(c as u32,
        0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x231A..=0x231B | 0x23E9..=0x23FA | 0x2B05..=0x2B55
        // Joiners and variants, which belong to the emoji before them.
        | 0xFE0F | 0x200D | 0xE0020..=0xE007F)
}

/// Splits text wherever it changes between emoji and everything else.
fn runs(s: &str) -> Vec<(&str, bool)> {
    let mut out = vec![];
    let (mut start, mut kind) = (0, None);
    for (i, c) in s.char_indices() {
        let k = is_emoji(c);
        if kind.is_some_and(|x| x != k) {
            out.push((&s[start..i], !k));
            start = i;
        }
        kind = Some(k);
    }
    if let Some(k) = kind {
        out.push((&s[start..], k));
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Look {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub link: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Quote {
    pub name: String,
    /// Picks the color of the name.
    pub seed: i64,
    pub avatar: Option<Vec<u8>>,
    pub text: Vec<(String, Look)>,
    /// Name and text of the message this one answers.
    pub reply: Option<(String, String)>,
    pub picture: Option<Vec<u8>>,
}

/// Drawn at twice the final size, then scaled down: that gives smooth edges for free.
const S: f32 = 2.0;
const WIDTH: f32 = 512.0 * S;
const AVATAR: f32 = 68.0 * S;
const GAP: f32 = 12.0 * S;
const PAD: f32 = 20.0 * S;
const BUBBLE: Rgba<u8> = Rgba([33, 37, 46, 255]);
const TEXT: Color = Color::rgb(245, 246, 250);
const DIM: Color = Color::rgb(180, 186, 200);
const LINK: Color = Color::rgb(110, 184, 255);
const NAMES: [[u8; 3]; 7] = [
    [255, 133, 121],
    [255, 180, 92],
    [190, 150, 255],
    [128, 214, 118],
    [98, 212, 227],
    [101, 189, 243],
    [255, 134, 178],
];

struct Label {
    buffer: Buffer,
    width: f32,
    height: f32,
}

fn label(
    fonts: &mut FontSystem,
    spans: &[(&str, Attrs<'_>)],
    size: f32,
    max: f32,
    wrap: Wrap,
    align: Option<Align>,
) -> Label {
    let mut buffer = Buffer::new(fonts, Metrics::new(size, size * 1.32));
    buffer.set_wrap(fonts, wrap);
    buffer.set_size(fonts, Some(max), None);
    let emoji = EMOJI.get().map_or("Noto Emoji", String::as_str);
    let spans = spans.iter().flat_map(|(t, a)| {
        runs(t).into_iter().map(move |(part, e)| match e {
            true => (part, Attrs::new().family(Family::Name(emoji))),
            false => (part, a.clone()),
        })
    });
    buffer.set_rich_text(fonts, spans, &Attrs::new(), Shaping::Advanced, align);
    buffer.shape_until_scroll(fonts, false);
    let (mut width, mut height) = (0f32, 0f32);
    for run in buffer.layout_runs() {
        width = width.max(run.line_w);
        height = height.max(run.line_top + run.line_height);
    }
    Label { buffer, width: width.min(max), height }
}

fn blend(img: &mut RgbaImage, x: i32, y: i32, c: [u8; 3], alpha: f32) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 || alpha <= 0.0 {
        return;
    }
    let p = img.get_pixel_mut(x as u32, y as u32);
    let below = p[3] as f32 / 255.0;
    let out = alpha + below * (1.0 - alpha);
    for i in 0..3 {
        let v = c[i] as f32 * alpha + p[i] as f32 * below * (1.0 - alpha);
        p[i] = (v / out).round() as u8;
    }
    p[3] = (out * 255.0).round() as u8;
}

impl Label {
    fn draw(
        &self,
        img: &mut RgbaImage,
        f: &mut (FontSystem, SwashCache),
        x: f32,
        y: f32,
        c: Color,
    ) {
        let (x, y) = (x.round() as i32, y.round() as i32);
        self.buffer.draw(&mut f.0, &mut f.1, c, |dx, dy, w, h, c| {
            for py in 0..h as i32 {
                for px in 0..w as i32 {
                    let alpha = c.a() as f32 / 255.0;
                    blend(img, x + dx + px, y + dy + py, [c.r(), c.g(), c.b()], alpha);
                }
            }
        });
    }
}

/// How much of a pixel lies in a rounded rectangle, from 0 to 1.
fn coverage(px: f32, py: f32, w: f32, h: f32, r: f32) -> f32 {
    let r = r.min(w / 2.0).min(h / 2.0);
    let dx = (px + 0.5 - w / 2.0).abs() - (w / 2.0 - r);
    let dy = (py + 0.5 - h / 2.0).abs() - (h / 2.0 - r);
    let outside = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r;
    (0.5 - outside).clamp(0.0, 1.0)
}

fn rect(img: &mut RgbaImage, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba<u8>) {
    for py in 0..h.ceil() as i32 {
        for px in 0..w.ceil() as i32 {
            let a = coverage(px as f32, py as f32, w, h, r) * c[3] as f32 / 255.0;
            blend(img, x as i32 + px, y as i32 + py, [c[0], c[1], c[2]], a);
        }
    }
}

/// Places a picture with rounded corners.
fn paste(img: &mut RgbaImage, top: &RgbaImage, x: f32, y: f32, r: f32) {
    let (w, h) = (top.width() as f32, top.height() as f32);
    for (px, py, p) in top.enumerate_pixels() {
        let a = coverage(px as f32, py as f32, w, h, r) * p[3] as f32 / 255.0;
        blend(img, x as i32 + px as i32, y as i32 + py as i32, [p[0], p[1], p[2]], a);
    }
}

fn attrs(l: Look) -> Attrs<'static> {
    let mut a = Attrs::new();
    if l.bold {
        a = a.weight(Weight::BOLD);
    }
    if l.italic {
        a = a.style(Style::Italic);
    }
    if l.code {
        a = a.family(Family::Monospace).color(LINK);
    }
    if l.link {
        a = a.color(LINK);
    }
    a
}

fn initials(name: &str) -> String {
    let letters = name.split_whitespace().filter_map(|w| w.chars().find(|c| c.is_alphanumeric()));
    let s: String = letters.take(2).flat_map(char::to_uppercase).collect();
    if s.is_empty() { "?".into() } else { s }
}

/// Everything about one message whose size is known.
struct Laid {
    name: Option<Label>,
    reply: Option<(Label, Label)>,
    picture: Option<RgbaImage>,
    text: Option<Label>,
    width: f32,
    height: f32,
}

fn lay(fonts: &mut FontSystem, q: &Quote, first: bool) -> Laid {
    let room = WIDTH - AVATAR - GAP - 2.0 * PAD;
    let bold = Attrs::new().weight(Weight::BOLD);
    let one_line = |fonts: &mut FontSystem, s: &str, a: Attrs<'_>, size: f32| {
        let s = s.replace('\n', " ");
        let mut n = s.chars().count();
        loop {
            // Shortened until it fits, as chat apps do.
            let cut: String = match n < s.chars().count() {
                true => s.chars().take(n).chain(['…']).collect(),
                false => s.clone(),
            };
            let l = label(fonts, &[(&cut, a.clone())], size, f32::MAX, Wrap::None, None);
            if l.width <= room - 14.0 * S || n < 4 {
                return l;
            }
            n = n * 9 / 10;
        }
    };
    let name = first.then(|| one_line(fonts, &q.name, bold.clone(), 23.0 * S));
    let reply = q.reply.as_ref().map(|(who, what)| {
        (one_line(fonts, who, bold, 19.0 * S), one_line(fonts, what, Attrs::new(), 19.0 * S))
    });
    let picture = q.picture.as_deref().and_then(|b| decode(b).ok()).map(|p| {
        let (w, h) = (p.width() as f32, p.height() as f32);
        let k = (room / w).min(400.0 * S / h);
        let side = |x: f32| ((x * k).round() as u32).max(1);
        p.resize_exact(side(w), side(h), FilterType::CatmullRom).to_rgba8()
    });
    let spans: Vec<_> = q.text.iter().map(|(t, l)| (t.as_str(), attrs(*l))).collect();
    let empty = q.text.iter().all(|(t, _)| t.trim().is_empty());
    // A few big emoji look better than small ones in a big bubble.
    let all: String = q.text.iter().map(|x| x.0.as_str()).collect();
    let big = all.chars().count() <= 4 && !all.chars().any(|c| c.is_alphanumeric());
    let size = if big { 64.0 * S } else { 26.0 * S };
    let text = (!empty).then(|| label(fonts, &spans, size, room, Wrap::WordOrGlyph, None));

    let (mut width, mut height) = (0f32, 0f32);
    let mut add = |w: f32, h: f32| {
        width = width.max(w);
        height += h;
    };
    if let Some(l) = &name {
        add(l.width, l.height + 4.0 * S);
    }
    if let Some((a, b)) = &reply {
        add(a.width.max(b.width) + 14.0 * S, a.height + b.height + 10.0 * S);
    }
    if let Some(p) = &picture {
        add(p.width() as f32, p.height() as f32 + if text.is_some() { 10.0 * S } else { 0.0 });
    }
    if let Some(l) = &text {
        add(l.width, l.height);
    }
    Laid { name, reply, picture, text, width: width + 2.0 * PAD, height: height + 1.6 * PAD }
}

/// Messages as chat bubbles on a transparent background.
pub fn quote(items: &[Quote]) -> Result<RgbaImage> {
    if items.is_empty() {
        bail!("tidak ada pesan");
    }
    let mut fonts = lock(&FONTS);
    let same =
        |a: Option<&Quote>, b: &Quote| a.is_some_and(|a| a.seed == b.seed && a.name == b.name);
    let laid: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(i, q)| lay(&mut fonts.0, q, i == 0 || !same(items.get(i - 1), q)))
        .collect();
    let gap = 6.0 * S;
    let width = laid.iter().map(|l| l.width).fold(0.0, f32::max) + AVATAR + GAP;
    let height: f32 = laid.iter().map(|l| l.height.max(AVATAR * 0.8) + gap).sum::<f32>() - gap;
    let height = height.max(AVATAR);
    if height > 12_000.0 {
        bail!("isinya terlalu panjang untuk satu gambar");
    }
    let mut img = RgbaImage::new(width.ceil() as u32, height.ceil() as u32);

    let mut y = 0.0;
    for (i, (q, l)) in items.iter().zip(&laid).enumerate() {
        let color = NAMES[q.seed.rem_euclid(7) as usize];
        let tint = Color::rgb(color[0], color[1], color[2]);
        let h = l.height.max(AVATAR * 0.8);
        let x = AVATAR + GAP;
        rect(&mut img, x, y, l.width, h, 22.0 * S, BUBBLE);

        // The avatar stands next to the last message of a row by the same person.
        if !same(items.get(i + 1), q) {
            let top = (y + h - AVATAR).max(0.0);
            match q.avatar.as_deref().and_then(|b| decode(b).ok()) {
                Some(p) => {
                    let side = AVATAR as u32;
                    let p = p.resize_to_fill(side, side, FilterType::Lanczos3).to_rgba8();
                    paste(&mut img, &p, 0.0, top, AVATAR / 2.0);
                }
                None => {
                    let c = Rgba([color[0], color[1], color[2], 255]);
                    rect(&mut img, 0.0, top, AVATAR, AVATAR, AVATAR / 2.0, c);
                    let bold = Attrs::new().weight(Weight::BOLD);
                    let text = initials(&q.name);
                    let spans = [(text.as_str(), bold)];
                    let l = label(&mut fonts.0, &spans, 28.0 * S, f32::MAX, Wrap::None, None);
                    let (lx, ly) = ((AVATAR - l.width) / 2.0, top + (AVATAR - l.height) / 2.0);
                    l.draw(&mut img, &mut fonts, lx, ly, Color::rgb(255, 255, 255));
                }
            }
        }

        let x = x + PAD;
        let mut ty = y + 0.8 * PAD;
        if let Some(n) = &l.name {
            n.draw(&mut img, &mut fonts, x, ty, tint);
            ty += n.height + 4.0 * S;
        }
        if let Some((who, what)) = &l.reply {
            let bar = Rgba([color[0], color[1], color[2], 255]);
            rect(&mut img, x, ty, 4.0 * S, who.height + what.height, 2.0 * S, bar);
            who.draw(&mut img, &mut fonts, x + 14.0 * S, ty, tint);
            what.draw(&mut img, &mut fonts, x + 14.0 * S, ty + who.height, DIM);
            ty += who.height + what.height + 10.0 * S;
        }
        if let Some(p) = &l.picture {
            paste(&mut img, p, x, ty, 12.0 * S);
            ty += p.height() as f32 + 10.0 * S;
        }
        if let Some(t) = &l.text {
            t.draw(&mut img, &mut fonts, x, ty, TEXT);
        }
        y += h + gap;
    }
    Ok(img)
}

/// White capitals with a black outline at the top and the bottom of a picture.
pub fn meme(picture: &[u8], top: &str, bottom: &str) -> Result<RgbaImage> {
    let img = decode(picture)?;
    // Small pictures are enlarged so that the letters come out sharp.
    let k = (1280.0 / img.width().max(img.height()) as f32).clamp(1.0, 4.0);
    let (w, h) = ((img.width() as f32 * k) as u32, (img.height() as f32 * k) as u32);
    let img = if w > 1280 || h > 1280 {
        img.resize(1280, 1280, FilterType::Lanczos3)
    } else {
        img.resize_exact(w.max(1), h.max(1), FilterType::Lanczos3)
    };
    let mut img = img.to_rgba8();
    let (w, h) = (img.width() as f32, img.height() as f32);
    let mut fonts = lock(&FONTS);
    for (text, at_top) in [(top, true), (bottom, false)] {
        let text = text.trim().to_uppercase();
        if text.is_empty() {
            continue;
        }
        // The largest size at which the text takes up at most a third of the height.
        let mut size = w.min(h) / 7.0;
        let l = loop {
            let a = Attrs::new().weight(Weight::EXTRA_BOLD);
            let spans = [(text.as_str(), a)];
            let l = label(&mut fonts.0, &spans, size, w * 0.94, Wrap::Word, Some(Align::Center));
            if l.height <= h / 3.0 || size < 14.0 {
                break l;
            }
            size *= 0.88;
        };
        let x = w * 0.03;
        let y = if at_top { h * 0.02 } else { h * 0.98 - l.height };
        let mut mask = RgbaImage::new(img.width(), img.height());
        l.draw(&mut mask, &mut fonts, x, y, Color::rgb(255, 255, 255));
        let border = (size / 14.0).max(2.0);
        let ring: Vec<(i32, i32)> = (0..20)
            .map(|i| (i as f32 / 20.0 * std::f32::consts::TAU).sin_cos())
            .map(|(s, c)| ((s * border).round() as i32, (c * border).round() as i32))
            .collect();
        let inked: Vec<_> =
            mask.enumerate_pixels().filter(|p| p.2[3] > 0).map(|(x, y, p)| (x, y, *p)).collect();
        for (x, y, p) in &inked {
            for (dx, dy) in &ring {
                blend(&mut img, *x as i32 + dx, *y as i32 + dy, [0, 0, 0], p[3] as f32 / 255.0);
            }
        }
        for (x, y, p) in &inked {
            blend(&mut img, *x as i32, *y as i32, [p[0], p[1], p[2]], p[3] as f32 / 255.0);
        }
    }
    Ok(img)
}

/// A QR code with its quiet zone, large enough to scan from a screen.
pub fn qr(text: &str) -> Result<RgbaImage> {
    let code =
        qrcode::QrCode::new(text.as_bytes()).ok().context("teks terlalu panjang untuk QR")?;
    let n = code.width() as u32;
    let colors = code.to_colors();
    let small = RgbaImage::from_fn(n + 8, n + 8, |x, y| {
        let inside = (4..n + 4).contains(&x) && (4..n + 4).contains(&y);
        let dark = inside && colors[((y - 4) * n + x - 4) as usize] == qrcode::Color::Dark;
        if dark { Rgba([0, 0, 0, 255]) } else { Rgba([255, 255, 255, 255]) }
    });
    let k = (900 / (n + 8)).max(4);
    Ok(imageops::resize(&small, (n + 8) * k, (n + 8) * k, FilterType::Nearest))
}

/// Contents of all QR codes in a picture.
pub fn read_qr(picture: &[u8]) -> Result<Vec<String>> {
    let img = decode(picture)?;
    let try_size = |img: &DynamicImage| -> Vec<String> {
        let g = img.to_luma8();
        let (w, h) = (g.width() as usize, g.height() as usize);
        let mut p = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
            g.get_pixel(x as u32, y as u32)[0]
        });
        p.detect_grids().iter().filter_map(|g| g.decode().ok()).map(|(_, s)| s).collect()
    };
    // Photos of a code often read better when they are smaller, as noise averages out.
    for side in [1600, 1000, 600] {
        let found = if img.width().max(img.height()) > side {
            try_size(&img.resize(side, side, FilterType::Triangle))
        } else {
            try_size(&img)
        };
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(vec![])
}

pub fn png(img: RgbaImage) -> Result<Vec<u8>> {
    let mut out = std::io::Cursor::new(vec![]);
    DynamicImage::ImageRgba8(img).write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

/// Without transparency, as photos have none.
pub fn jpeg(img: &RgbaImage) -> Result<Vec<u8>> {
    let mut out = vec![];
    let rgb = DynamicImage::ImageRgba8(img.clone()).to_rgb8();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92).encode_image(&rgb)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(name: &str, seed: i64, text: &str) -> Quote {
        Quote {
            name: name.into(),
            seed,
            text: vec![(text.into(), Look::default())],
            ..Quote::default()
        }
    }

    /// Writes the pictures to `DRAW_OUT`, if set, to look at them.
    fn keep(name: &str, img: &RgbaImage) {
        if let Ok(dir) = std::env::var("DRAW_OUT") {
            img.save(std::path::Path::new(&dir).join(name)).unwrap();
        }
    }

    #[test]
    fn emoji_runs() {
        assert_eq!(runs("a 🎉🔥 b"), [("a ", false), ("🎉🔥", true), (" b", false)]);
        assert_eq!(runs("👨\u{200D}👩"), [("👨\u{200D}👩", true)]);
        assert_eq!(runs("12"), [("12", false)]);
        assert!(runs("").is_empty());
    }

    #[test]
    fn quotes() {
        let short = quote(&[q("Budi", 3, "Halo")]).unwrap();
        keep("short.png", &short);
        let photo =
            png(RgbaImage::from_fn(300, 200, |x, y| Rgba([x as u8, y as u8, 150, 255]))).unwrap();
        let long = Quote {
            reply: Some(("Sari Dewi".into(), "Kapan rilis versi barunya? ".repeat(5))),
            text: vec![
                ("Besok pagi, ".into(), Look::default()),
                ("insyaallah ".into(), Look { bold: true, ..Look::default() }),
                ("semoga lancar ".into(), Look { italic: true, ..Look::default() }),
                ("cargo build".into(), Look { code: true, ..Look::default() }),
                (" 🎉🔥 lihat ".into(), Look::default()),
                ("https://contoh.com".into(), Look { link: true, ..Look::default() }),
            ],
            avatar: Some(photo.clone()),
            ..q("Pew", 1, "")
        };
        let img = quote(&[
            long,
            Quote { picture: Some(photo.clone()), avatar: Some(photo), ..q("Pew", 1, "Fotonya:") },
            q("Андрей 陈", 5, "привет! 你好 مرحبا สวัสดี"),
            q("Budi", 3, "😂😂"),
        ])
        .unwrap();
        keep("long.png", &img);
        assert!(img.width() as f32 <= WIDTH && img.height() > short.height());
        // Transparent outside, opaque inside the bubble.
        assert_eq!(short.get_pixel(short.width() - 1, 0)[3], 0);
        assert_eq!(short.get_pixel(short.width() - 40, short.height() / 2)[3], 255);
        assert!(quote(&[]).is_err());
        assert_eq!(initials("budi santoso x"), "BS");
        assert_eq!(initials("🔥"), "?");
    }

    #[test]
    fn long_words_do_not_overflow() {
        let img = quote(&[q(
            "Nama yang amat sangat panjang sekali sampai tidak muat",
            0,
            &"a".repeat(200),
        )])
        .unwrap();
        keep("wrap.png", &img);
        assert!(img.width() as f32 <= WIDTH);
    }

    #[test]
    fn memes() {
        let photo =
            png(RgbaImage::from_fn(400, 300, |x, y| Rgba([90, (x / 2) as u8, y as u8, 255])))
                .unwrap();
        let img = meme(&photo, "ketika kode jalan", "di percobaan pertama tanpa error sama sekali")
            .unwrap();
        keep("meme.png", &img);
        assert_eq!(img.width(), 1280);
        assert!(img.pixels().any(|p| p.0 == [255, 255, 255, 255]));
        assert!(jpeg(&img).unwrap().starts_with(&[0xff, 0xd8]));
    }

    #[test]
    fn qr_codes_round_trip() {
        let img = qr("https://t.me/contoh?x=é").unwrap();
        keep("qr.png", &img);
        assert_eq!(read_qr(&png(img).unwrap()).unwrap(), ["https://t.me/contoh?x=é"]);
        assert!(read_qr(&png(RgbaImage::new(50, 50)).unwrap()).unwrap().is_empty());
        assert!(qr(&"x".repeat(5000)).is_err());
    }
}
