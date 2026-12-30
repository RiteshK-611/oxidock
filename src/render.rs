//! Draws egui shapes on the CPU into a layered window. No GPU driver gets loaded, and fully transparent
//! pixels let the mouse through to whatever is underneath.
use crate::win::{Canvas, Hwnd};
use egui::{
    Color32, FontData, FontFamily, LayerId, Painter, Pos2, RawInput, Rect, TextureId, ViewportId,
    epaint::{
        ClippedPrimitive, ImageData, ImageDelta, Primitive, Vertex,
        text::{FontInsert, FontPriority, InsertFontFamily},
    },
    vec2,
};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::OnceLock,
};
use windows::Win32::Foundation::RECT;

/// One egui context drawing into one window.
pub struct Surface {
    pub ctx: egui::Context,
    textures: HashMap<TextureId, Texture>,
    canvas: Option<Canvas>,
    last: u64,
}

impl Surface {
    pub fn new() -> Self {
        let ctx = egui::Context::default();
        if let Some(font) = segoe() {
            let family = InsertFontFamily { family: FontFamily::Proportional, priority: FontPriority::Highest };
            ctx.add_font(FontInsert::new("Segoe UI", FontData::from_static(font), vec![family]));
        }
        if let Some(font) = segoe_icons() {
            let family = InsertFontFamily { family: icons(), priority: FontPriority::Highest };
            ctx.add_font(FontInsert::new("Segoe Fluent Icons", FontData::from_static(font), vec![family]));
        }
        Self { ctx, textures: HashMap::new(), canvas: None, last: 0 }
    }

    /// Paints window `h` covering `rect` (physical px) at `scale` px per point.
    /// The window is only redrawn when the picture changed, so idle frames cost next to nothing.
    pub fn frame(&mut self, h: Hwnd, rect: RECT, scale: f32, time: f64, mut paint: impl FnMut(&Painter)) {
        let (w, ht) = (rect.right - rect.left, rect.bottom - rect.top);
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(w as f32, ht as f32) / scale)),
            time: Some(time),
            ..Default::default()
        };
        input.viewports.entry(ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
        let out = self.ctx.run_pass(input, |ctx| paint(&ctx.layer_painter(LayerId::background())));
        let ppp = out.pixels_per_point;
        let prims = self.ctx.tessellate(out.shapes, ppp);
        for (id, deltas) in &out.textures_delta.set {
            deltas.iter().for_each(|d| self.set_texture(*id, d));
        }
        let key = frame_hash(&prims, rect);
        if key != self.last || !out.textures_delta.set.is_empty() {
            self.last = key;
            if self.canvas.as_ref().is_none_or(|c| (c.w, c.h) != (w, ht)) {
                self.canvas = Some(Canvas::new(w, ht));
            }
            let canvas = self.canvas.as_mut().unwrap();
            let buf = canvas.pixels();
            buf.fill(0);
            prims.iter().for_each(|p| draw(buf, w, ht, ppp, p, &self.textures));
            canvas.show(h, rect.left, rect.top);
        }
        for id in &out.textures_delta.free {
            self.textures.remove(id);
        }
    }

    fn set_texture(&mut self, id: TextureId, delta: &ImageDelta) {
        let ImageData::Color(img) = &delta.image;
        let [w, h] = img.resolution();
        match (delta.pos, self.textures.get_mut(&id)) {
            (Some([x0, y0]), Some(t)) => {
                let base = &mut t.levels[0];
                for y in 0..h {
                    base.px[(y0 + y) * base.w + x0..][..w].copy_from_slice(&img.pixels()[y * w..][..w]);
                }
                t.rebuild();
            }
            _ => {
                let mut t = Texture { levels: vec![Level { w, h, px: img.pixels().to_vec() }], mipmaps: delta.options.mipmap_mode.is_some() };
                t.rebuild();
                self.textures.insert(id, t);
            }
        }
    }
}

/// Segoe UI, so text matches the native taskbar. Read once and shared by every window's context.
fn segoe() -> Option<&'static [u8]> {
    static FONT: OnceLock<Option<&'static [u8]>> = OnceLock::new();
    *FONT.get_or_init(|| system_font("segoeui.ttf"))
}

/// Windows 11's own icon font, the one its menus draw their icons with.
fn segoe_icons() -> Option<&'static [u8]> {
    static FONT: OnceLock<Option<&'static [u8]>> = OnceLock::new();
    *FONT.get_or_init(|| system_font("SegoeIcons.ttf"))
}

/// The font family for Segoe Fluent Icons glyphs (Private Use Area code points, e.g. '\u{E7E8}' for power).
pub fn icons() -> FontFamily {
    FontFamily::Name("icons".into())
}

fn system_font(file: &str) -> Option<&'static [u8]> {
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    std::fs::read(format!("{dir}\\Fonts\\{file}")).ok().map(|b| &*Box::leak(b.into_boxed_slice()))
}

fn frame_hash(prims: &[ClippedPrimitive], rect: RECT) -> u64 {
    let mut h = DefaultHasher::new();
    (rect.left, rect.top, rect.right, rect.bottom).hash(&mut h);
    for p in prims {
        let c = p.clip_rect;
        [c.min.x, c.min.y, c.max.x, c.max.y].map(f32::to_bits).hash(&mut h);
        if let Primitive::Mesh(m) = &p.primitive {
            m.texture_id.hash(&mut h);
            m.indices.hash(&mut h);
            for v in &m.vertices {
                [v.pos.x, v.pos.y, v.uv.x, v.uv.y].map(f32::to_bits).hash(&mut h);
                v.color.hash(&mut h);
            }
        }
    }
    h.finish()
}

/// Premultiplied RGBA texels; mip levels (each half the size) only for textures that ask for them,
/// so icons shrunk far below their size don't shimmer.
struct Texture {
    levels: Vec<Level>,
    mipmaps: bool,
}

struct Level {
    w: usize,
    h: usize,
    px: Vec<Color32>,
}

impl Texture {
    fn rebuild(&mut self) {
        self.levels.truncate(1);
        while self.mipmaps && self.levels.last().is_some_and(|l| l.w > 1 || l.h > 1) {
            let half = self.levels.last().unwrap().half();
            self.levels.push(half);
        }
    }
}

impl Level {
    fn half(&self) -> Level {
        let (w, h) = ((self.w / 2).max(1), (self.h / 2).max(1));
        let at = |x: usize, y: usize| self.px[y.min(self.h - 1) * self.w + x.min(self.w - 1)].to_array();
        let px = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w * 2, i / w * 2);
                let q = [at(x, y), at(x + 1, y), at(x, y + 1), at(x + 1, y + 1)];
                let [r, g, b, a] = std::array::from_fn(|k| ((q.iter().map(|p| p[k] as u16).sum::<u16>() + 2) / 4) as u8);
                Color32::from_rgba_premultiplied(r, g, b, a)
            })
            .collect();
        Level { w, h, px }
    }

    /// Bilinear sample, clamped to the edges.
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let x = (u * self.w as f32 - 0.5).clamp(0.0, (self.w - 1) as f32);
        let y = (v * self.h as f32 - 0.5).clamp(0.0, (self.h - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let px = |x: usize, y: usize| self.px[y * self.w + x].to_array().map(f32::from);
        let (a, b, c, d) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
        std::array::from_fn(|i| (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy)
    }
}

/// Rasterises one egui primitive into a premultiplied BGRA buffer of `w` x `h` px.
fn draw(buf: &mut [u8], w: i32, h: i32, ppp: f32, cp: &ClippedPrimitive, textures: &HashMap<TextureId, Texture>) {
    // The dock never paints clear rects or callbacks.
    let Primitive::Mesh(mesh) = &cp.primitive else { return };
    let Some(tex) = textures.get(&mesh.texture_id) else { return };
    let c = cp.clip_rect;
    let px = |v: f32| (v * ppp).round().max(0.0) as i32; // saturates for an infinite clip
    let clip = [px(c.min.x), px(c.min.y), px(c.max.x).min(w), px(c.max.y).min(h)];
    for t in mesh.indices.as_chunks::<3>().0 {
        let v = [t[0], t[1], t[2]].map(|i| &mesh.vertices[i as usize]);
        triangle(buf, w, clip, ppp, v, tex);
    }
}

fn triangle(buf: &mut [u8], w: i32, clip: [i32; 4], ppp: f32, v: [&Vertex; 3], tex: &Texture) {
    type P = (f32, f32);
    let edge = |a: P, b: P, p: P| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
    // A pixel centre exactly on an edge belongs to only one of the two triangles sharing it,
    // so seams of translucent shapes aren't blended twice.
    let inside = |e: f32, from: P, to: P| e > 0.0 || (e == 0.0 && (to.1, to.0) > (from.1, from.0));
    let [a, mut b, mut c] = v;
    let pos = |v: &Vertex| (v.pos.x * ppp, v.pos.y * ppp);
    let mut area = edge(pos(a), pos(b), pos(c));
    if area < 0.0 {
        (b, c, area) = (c, b, -area); // egui mixes winding orders
    }
    if area == 0.0 {
        return;
    }
    let (pa, pb, pc) = (pos(a), pos(b), pos(c));
    let x0 = pa.0.min(pb.0).min(pc.0).floor().max(clip[0] as f32) as i32;
    let y0 = pa.1.min(pb.1).min(pc.1).floor().max(clip[1] as f32) as i32;
    let x1 = (pa.0.max(pb.0).max(pc.0).ceil() as i32).min(clip[2]);
    let y1 = (pa.1.max(pb.1).max(pc.1).ceil() as i32).min(clip[3]);

    // Untextured shapes all point at one white texel: sample it once.
    let flat = (a.uv == b.uv && b.uv == c.uv).then(|| tex.levels[0].sample(a.uv.x, a.uv.y));
    // Mip level from how many texels land on each pixel.
    let level = {
        let base = &tex.levels[0];
        let uv = |v: &Vertex| (v.uv.x * base.w as f32, v.uv.y * base.h as f32);
        let ratio = (edge(uv(a), uv(b), uv(c)).abs() / area).sqrt();
        &tex.levels[(ratio.log2().floor().max(0.0) as usize).min(tex.levels.len() - 1)]
    };
    let rgba = |v: &Vertex| v.color.to_array().map(f32::from);
    let (ca, cb, cc) = (rgba(a), rgba(b), rgba(c));

    for y in y0..y1 {
        for x in x0..x1 {
            let p = (x as f32 + 0.5, y as f32 + 0.5);
            let (ea, eb, ec) = (edge(pb, pc, p), edge(pc, pa, p), edge(pa, pb, p));
            if !(inside(ea, pb, pc) && inside(eb, pc, pa) && inside(ec, pa, pb)) {
                continue;
            }
            let (wa, wb, wc) = (ea / area, eb / area, ec / area);
            let texel = flat.unwrap_or_else(|| {
                let (u, v) = (wa * a.uv.x + wb * b.uv.x + wc * c.uv.x, wa * a.uv.y + wb * b.uv.y + wc * c.uv.y);
                level.sample(u, v)
            });
            let src: [f32; 4] = std::array::from_fn(|k| (wa * ca[k] + wb * cb[k] + wc * cc[k]) * texel[k] / 255.0);
            let i = ((y * w + x) * 4) as usize;
            let d = &mut buf[i..i + 4];
            let keep = 1.0 - src[3] / 255.0;
            for (k, s) in [(0, src[2]), (1, src[1]), (2, src[0]), (3, src[3])] {
                d[k] = (s + d[k] as f32 * keep + 0.5).min(255.0) as u8; // BGRA
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Mesh, epaint::WHITE_UV};

    fn white() -> HashMap<TextureId, Texture> {
        let white = Level { w: 1, h: 1, px: vec![Color32::WHITE] };
        HashMap::from([(TextureId::default(), Texture { levels: vec![white], mipmaps: false })])
    }

    #[test]
    fn translucent_quad_blends_each_pixel_once() {
        let mut mesh = Mesh::default();
        mesh.add_colored_rect(Rect::from_min_max(Pos2::new(1.0, 1.0), Pos2::new(5.0, 5.0)), Color32::from_rgba_premultiplied(0, 0, 100, 100));
        assert!(mesh.vertices.iter().all(|v| v.uv == WHITE_UV));
        let mut buf = vec![0u8; 6 * 6 * 4];
        let prim = ClippedPrimitive { clip_rect: Rect::EVERYTHING, primitive: Primitive::Mesh(mesh) };
        draw(&mut buf, 6, 6, 1.0, &prim, &white());
        for y in 0..6 {
            for x in 0..6 {
                let px = &buf[(y * 6 + x) * 4..][..4];
                let inside = (1..5).contains(&x) && (1..5).contains(&y);
                assert_eq!(px, if inside { [100, 0, 0, 100] } else { [0, 0, 0, 0] }, "pixel {x},{y}"); // BGRA
            }
        }
    }

    #[test]
    fn mip_levels_halve_down_to_one_texel() {
        let mut t = Texture { levels: vec![Level { w: 8, h: 4, px: vec![Color32::WHITE; 32] }], mipmaps: true };
        t.rebuild();
        assert_eq!(t.levels.iter().map(|l| (l.w, l.h)).collect::<Vec<_>>(), [(8, 4), (4, 2), (2, 1), (1, 1)]);
        assert_eq!(t.levels[3].px[0], Color32::WHITE);
    }
}
