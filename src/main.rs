#![windows_subsystem = "windows"]
mod apps;
mod render;
mod win;

use apps::{App, State};
use egui::{
    Color32, ColorImage, FontId, Painter, Pos2, Rect, TextureFilter, TextureHandle, TextureId, TextureOptions,
    text::{LayoutJob, TextWrapping},
    pos2, vec2,
};
use render::Surface;
use std::{
    collections::HashMap,
    f32::consts::FRAC_PI_2,
    sync::{Arc, Mutex},
    time::Instant,
};
use windows::Win32::Foundation::RECT;

const BASE: f32 = 30.0; // resting icon size (points), close to the native taskbar's
const MAX_SCALE: f32 = 2.0; // icon size right under the cursor
const GAP: f32 = 12.0;
const RANGE: f32 = (BASE + GAP) * 3.0; // magnification spreads ~3 icons each side
const SPREAD: f32 = BASE * (MAX_SCALE - 1.0) * 2.0; // max growth of the magnified dock past its resting width, per side
const WIN_H: f32 = BASE * MAX_SCALE + 90.0; // room above the taskbar for magnified icons, bounce and the name label
const BOUNCE_SECS: f64 = 1.2;
const ACCENT: Color32 = Color32::from_rgb(96, 205, 255); // Windows 11 dark-mode accent
const IDLE_MS: u32 = 50; // cursor polling while nothing moves: we get no mouse events over transparent pixels
const FULL_UV: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
const ICON_TEXTURE: TextureOptions = TextureOptions::LINEAR.with_mipmap_mode(Some(TextureFilter::Linear));

// Window previews, sized like the native taskbar's (points).
const PREVIEW_DELAY: f64 = 0.35; // hover time on an icon before its previews open
const PREVIEW_GRACE: f64 = 0.3; // time to cross the gap between an icon and its previews
const THUMB_W: f32 = 200.0; // largest picture of a window; each card hugs its picture, like the taskbar's
const THUMB_H: f32 = 120.0;
const CARD_MIN_W: f32 = 140.0; // room for the icon, some title and the close button over a tall, narrow picture
const CARD_GAP: f32 = 4.0;
const CARD_PAD: f32 = 8.0;
const TITLE_H: f32 = 40.0;
const CLOSE: f32 = 24.0; // close button on a hovered preview card

/// macOS-style falloff: MAX_SCALE at the cursor, easing down to 1.0 at RANGE.
fn magnify(dist: f32) -> f32 {
    1.0 + (MAX_SCALE - 1.0) * ((dist / RANGE).clamp(0.0, 1.0) * FRAC_PI_2).cos()
}

/// Each window has its own egui context, so each keeps its own textures of the app icons it shows.
fn sync_icons(ctx: &egui::Context, icons: &mut HashMap<String, TextureHandle>, apps: &[App]) {
    icons.retain(|k, _| apps.iter().any(|a| &a.key == k));
    for a in apps {
        if let (false, Some(icon)) = (icons.contains_key(&a.key), &a.icon) {
            let tex = ctx.load_texture(&a.key, ColorImage::from_rgba_premultiplied(icon.0, &icon.1), ICON_TEXTURE);
            icons.insert(a.key.clone(), tex);
        }
    }
}

#[derive(Clone, Copy)]
struct Entry<'a> {
    key: &'a str,
    name: &'a str,
    tex: Option<TextureId>,
    running: bool,
    active: bool,
    badge: bool,
}

enum Action {
    Click(String),
    /// Right-click on an icon, over the taskbar it came from.
    Menu(String, win::Hwnd),
    Activate(win::Hwnd),
    CloseWindow(win::Hwnd),
}

// Vector versions of the native Start / Search / Task View icons, so they stay sharp when magnified.
fn draw_start(p: &Painter, r: Rect) {
    let tile = r.shrink(r.width() * 0.14);
    let (half, g) = (tile.width() / 2.0, r.width() * 0.025);
    for (dx, dy, c) in [(0.0, 0.0, (86, 190, 255)), (1.0, 0.0, (60, 170, 250)), (0.0, 1.0, (20, 140, 235)), (1.0, 1.0, (0, 120, 215))] {
        let min = tile.min + vec2(dx * half + g, dy * half + g);
        p.rect_filled(Rect::from_min_size(min, vec2(half - 2.0 * g, half - 2.0 * g)), r.width() * 0.03, Color32::from_rgb(c.0, c.1, c.2));
    }
}

fn draw_search(p: &Painter, r: Rect) {
    let s = r.width();
    let (c, rad) = (r.min + vec2(s * 0.44, s * 0.44), s * 0.24);
    p.line_segment([c + vec2(rad, rad) * 0.72, r.min + vec2(s * 0.84, s * 0.84)], (s * 0.1, Color32::from_rgb(30, 110, 200)));
    p.circle_stroke(c, rad, (s * 0.09, ACCENT));
}

fn draw_task_view(p: &Painter, r: Rect) {
    let s = r.width();
    let at = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_min_max(r.min + vec2(s * x0, s * y0), r.min + vec2(s * x1, s * y1));
    p.rect_filled(at(0.36, 0.16, 0.86, 0.62), s * 0.06, Color32::from_gray(110));
    p.rect_filled(at(0.14, 0.36, 0.64, 0.84), s * 0.06, Color32::from_gray(235));
}

fn system_name(id: &str) -> &'static str {
    match id {
        "StartButton" => "Start",
        "SearchButton" => "Search",
        _ => "Task View",
    }
}

/// What every window draws from in one frame.
struct Tick<'a> {
    now: f64,
    dt: f32,
    apps: &'a [App],
    fg: win::Hwnd,
    bounces: &'a HashMap<String, f64>,
    clicks: &'a [(win::Hwnd, bool)],
}

/// The app icon under the cursor, and where its previews open (physical px: centre x, bottom y).
struct Hover {
    key: String,
    running: bool,
    anchor: (i32, i32),
}

/// The dock on one monitor, drawn over that monitor's native taskbar buttons.
struct Bar {
    monitor: win::Monitor,
    hwnd: win::Hwnd,
    surface: Surface,
    icons: HashMap<String, TextureHandle>,
    hovering: bool,
    last_x: f32,
    scales: HashMap<String, f32>,
    cut: Option<(win::Hwnd, RECT)>,
    shift: (i32, i32),
}

impl Drop for Bar {
    fn drop(&mut self) {
        win::destroy_window(self.hwnd);
    }
}

impl Bar {
    fn new(monitor: win::Monitor) -> Self {
        let hwnd = win::create_window(false);
        win::set_shown(hwnd, true);
        Self {
            monitor,
            hwnd,
            surface: Surface::new(),
            icons: HashMap::new(),
            hovering: false,
            last_x: 0.0,
            scales: HashMap::new(),
            cut: None,
            shift: (0, 0),
        }
    }

    fn scale(&self, key: &str) -> f32 {
        self.scales.get(key).copied().unwrap_or(1.0)
    }

    /// Draws the dock and queues clicks. `preview` is the app whose previews are open from this bar, and
    /// `hold` keeps the dock as it is while the cursor is over them. Returns whether something is still
    /// animating, and the hovered icon.
    fn show(
        &mut self,
        f: &Tick,
        taskbar: Option<&win::Taskbar>,
        preview: Option<&str>,
        hold: bool,
        actions: &mut Vec<Action>,
    ) -> (bool, Option<Hover>) {
        let ppp = self.monitor.scale;
        // Pinned to the bottom of its monitor in physical pixels (points differ per monitor DPI).
        let m = self.monitor.rect;
        let win_rect = RECT { top: m.bottom - (WIN_H * ppp).round() as i32, ..m };
        let taskbar = taskbar.filter(|_| !win::fullscreen_on(m));
        // Task View and full-screen apps sit above the dock, so give the taskbar its own buttons back meanwhile.
        let cut = taskbar.map(|t| (t.hwnd, t.hole));
        if let Some((h, _)) = self.cut.filter(|c| Some(c.0) != cut.map(|c| c.0)) {
            win::restore_taskbar(h);
        }
        if let Some(t) = taskbar {
            win::cut_hole(t, cut != self.cut);
        }
        self.cut = cut;
        let Some(tb) = taskbar else {
            self.hovering = false;
            self.surface.frame(self.hwnd, win_rect, ppp, f.now, |_| {}); // show nothing, like the taskbar itself
            return (false, None);
        };

        sync_icons(&self.surface.ctx, &mut self.icons, f.apps);
        let system = tb.system.iter().map(|&k| Entry { key: k, name: system_name(k), tex: None, running: false, active: false, badge: false });
        let apps = f.apps.iter().map(|a| Entry {
            key: &a.key,
            name: &a.name,
            tex: self.icons.get(&a.key).map(|t| t.id()),
            running: !a.windows.is_empty(),
            active: a.windows.contains(&f.fg),
            badge: a.badge,
        });
        // Each taskbar's own Start / Search / Task View buttons come first, as on the native taskbar.
        let entries: Vec<Entry> = system.chain(apps).collect();

        // An auto-hiding taskbar slides away from where it was read: follow it, and leave it the mouse until it's back.
        let now_at = win::window_rect(tb.hwnd);
        let shift = (now_at.left - tb.rect.left, now_at.top - tb.rect.top);
        let sliding = std::mem::replace(&mut self.shift, shift) != shift;
        let local = |x: i32, y: i32| pos2((x - win_rect.left) as f32 / ppp, (y - win_rect.top) as f32 / ppp);
        let local_rect = |r: RECT| Rect::from_min_max(local(r.left + shift.0, r.top + shift.1), local(r.right + shift.0, r.bottom + shift.1));
        let (cover, hole) = (local_rect(tb.cover), local_rect(tb.hole));
        let (bottom, cx) = (cover.bottom(), cover.center().x);
        let pad = ((cover.height() - BASE) / 2.0).max(2.0); // centre icons vertically in the taskbar
        // Global cursor, so we still see it over transparent pixels, which don't get mouse events.
        let cur = win::cursor().map(|(x, y)| local(x, y));

        // Active anywhere in the hole cut into the taskbar. Once active, the zone grows to the magnified
        // height so moving up over big icons doesn't drop out.
        let zone_top = if self.hovering { bottom - pad * 2.0 - BASE * MAX_SCALE } else { hole.top() };
        let over = cur.filter(|c| shift == (0, 0) && hole.x_range().contains(c.x) && (zone_top..=bottom).contains(&c.y));
        self.hovering = hold || over.is_some();
        if let Some(c) = over.filter(|_| !hold) {
            self.last_x = c.x;
        }

        // Ease each icon toward its target scale (measured from resting positions, so layout changes don't feed back).
        let n = entries.len() as f32;
        let rest_left = cx - (n * BASE + (n - 1.0).max(0.0) * GAP) / 2.0;
        let k = 1.0 - (-f.dt * 18.0).exp();
        let mut animating = sliding;
        self.scales.retain(|key, _| entries.iter().any(|e| e.key == key));
        for (i, e) in entries.iter().enumerate() {
            let center = rest_left + i as f32 * (BASE + GAP) + BASE / 2.0;
            let target = if self.hovering { magnify((self.last_x - center).abs()) } else { 1.0 };
            let s = self.scales.entry(e.key.to_string()).or_insert(1.0);
            *s += (target - *s) * k;
            animating |= (target - *s).abs() > 0.002;
        }

        // Lay the icons out left to right from the magnified width, centred on the taskbar buttons.
        let w = entries.iter().map(|e| BASE * self.scale(e.key)).sum::<f32>() + GAP * (n - 1.0).max(0.0);
        let mut x = cx - w / 2.0;
        let mut hovered = None;
        let rects: Vec<Rect> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let s = BASE * self.scale(e.key);
                let lift = f.bounces.get(e.key).map_or(0.0, |t0| {
                    let t = (f.now - t0).min(BOUNCE_SECS);
                    ((t * std::f64::consts::PI * 3.0).sin().abs() * (BASE * 0.4) as f64 * (1.0 - t / BOUNCE_SECS)) as f32
                });
                if over.is_some_and(|c| (x - GAP / 2.0..x + s + GAP / 2.0).contains(&c.x)) && !hold {
                    hovered = Some(i);
                }
                let r = Rect::from_min_size(pos2(x, bottom - pad - s - lift), vec2(s, s));
                x += s + GAP;
                r
            })
            .collect();
        // Over the previews, their icon stays the hovered one.
        let hovered = if hold { entries.iter().position(|e| Some(e.key) == preview) } else { hovered };

        for &(_, right) in f.clicks.iter().filter(|c| c.0 == self.hwnd) {
            match hovered {
                Some(i) if right => actions.push(Action::Menu(entries[i].key.to_string(), tb.hwnd)),
                Some(i) => actions.push(Action::Click(entries[i].key.to_string())),
                None => {}
            }
        }

        let [left, right] = tb.colors.map(|c| Color32::from_rgb(c[0], c[1], c[2]));
        let edge = Color32::from_rgb(tb.edge[0], tb.edge[1], tb.edge[2]);
        self.surface.frame(self.hwnd, win_rect, ppp, f.now, |p| {
            // Left-to-right gradient, so the patch blends into the taskbar's wallpaper-tinted background.
            // Painted 1px past the hole on the sides so rounding never shows the desktop through it.
            let px = 1.0 / ppp;
            let paint = Rect::from_min_max(pos2(hole.left() - px, hole.top()), pos2(hole.right() + px, cover.bottom()));
            let mut bg = egui::Mesh::default();
            for (pos, c) in [(paint.left_top(), left), (paint.right_top(), right), (paint.right_bottom(), right), (paint.left_bottom(), left)] {
                bg.colored_vertex(pos, c);
            }
            bg.add_triangle(0, 1, 2);
            bg.add_triangle(0, 2, 3);
            // The taskbar's own top edge line, which the hole cuts away; drawn under the icons so they can grow over it.
            bg.add_colored_rect(Rect::from_min_size(paint.min, vec2(paint.width(), px)), edge);
            p.add(bg);

            for (e, &r) in entries.iter().zip(&rects) {
                let s = r.width();
                match (e.key, e.tex) {
                    ("StartButton", _) => draw_start(p, r),
                    ("SearchButton", _) => draw_search(p, r),
                    ("TaskViewButton", _) => draw_task_view(p, r),
                    // Native app icons are 24pt in a 30pt-ish slot; match that so apps and system buttons line up.
                    (_, Some(t)) => {
                        p.image(t, r.shrink(s * 0.1), FULL_UV, Color32::WHITE);
                    }
                    (_, None) => {
                        p.rect_filled(r.shrink(s * 0.1), s * 0.16, Color32::from_gray(90));
                        p.text(r.center(), egui::Align2::CENTER_CENTER, e.name.chars().next().unwrap_or('?'), FontId::proportional(s * 0.5), Color32::WHITE);
                    }
                }
                // The taskbar only tells us a badge is there, not its count or image, so show a dot like macOS does.
                if e.badge {
                    p.circle(pos2(r.right() - s * 0.16, r.top() + s * 0.16), s * 0.14, Color32::from_rgb(220, 45, 45), (s * 0.04, Color32::from_gray(32)));
                }
                // Same indicators as the native taskbar: short grey dash when running, longer accent line when in front.
                if e.running {
                    let (len, color) = if e.active { (16.0, ACCENT) } else { (6.0, Color32::from_gray(160)) };
                    p.rect_filled(Rect::from_center_size(pos2(r.center().x, bottom - 2.5), vec2(len, 3.0)), 1.5, color);
                }
            }

            // The name label, unless the app's previews are open instead.
            if let Some(i) = hovered.filter(|&i| Some(entries[i].key) != preview) {
                let r = rects[i];
                let galley = p.layout_no_wrap(entries[i].name.to_string(), FontId::proportional(13.0), Color32::WHITE);
                let label = Rect::from_center_size(pos2(r.center().x, r.top() - 18.0), galley.size() + vec2(16.0, 8.0));
                p.rect_filled(label, 6.0, Color32::from_rgba_unmultiplied(28, 28, 32, 230));
                p.galley(label.center() - galley.size() / 2.0, galley, Color32::WHITE);
            }
        });

        let hover = hovered.map(|i| {
            let e = entries[i];
            // Previews open above the fully magnified icons.
            let top = bottom - pad - BASE * MAX_SCALE - 12.0;
            let anchor = (win_rect.left + (rects[i].center().x * ppp) as i32, win_rect.top + (top * ppp) as i32);
            Hover { key: e.key.to_string(), running: e.running, anchor }
        });
        (animating, hover)
    }
}

/// Live previews of a running app's windows, shown above its icon while hovered, like the native taskbar's.
/// Windows draws the previews into our window itself; we only draw the panel and titles around them.
struct Preview {
    hwnd: win::Hwnd,
    surface: Surface,
    icons: HashMap<String, TextureHandle>,
    open: Option<Open>,
    visible: bool,
    pending: Option<(String, f64)>,
    left_at: Option<f64>,
    /// Icon that was just clicked: its previews stay closed until the cursor leaves it, like the taskbar's.
    muted: Option<String>,
    rect: RECT,
}

struct Open {
    key: String,
    bar: usize,
    monitor: win::Monitor,
    anchor: (i32, i32),
    thumbs: Vec<(win::Hwnd, Option<win::Thumb>)>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.open = None; // thumbnails go before their window
        win::destroy_window(self.hwnd);
    }
}

impl Preview {
    fn new() -> Self {
        let hwnd = win::create_window(false);
        Self {
            hwnd,
            surface: Surface::new(),
            icons: HashMap::new(),
            open: None,
            visible: false,
            pending: None,
            left_at: None,
            muted: None,
            rect: RECT::default(),
        }
    }

    fn mute(&mut self, key: String) {
        self.close();
        self.muted = Some(key);
    }

    fn contains(&self, cur: Option<(i32, i32)>) -> bool {
        let r = self.rect;
        self.visible && cur.is_some_and(|(x, y)| (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y))
    }

    /// The app whose previews are open from bar `bar`.
    fn key_on(&self, bar: usize) -> Option<&str> {
        self.open.as_ref().filter(|o| o.bar == bar).map(|o| o.key.as_str())
    }

    fn close(&mut self) {
        self.open = None;
        self.pending = None;
        self.left_at = None;
        if std::mem::replace(&mut self.visible, false) {
            win::set_shown(self.hwnd, false);
        }
    }

    /// Opens, switches or closes the previews from what the cursor is over, then draws them.
    fn update(&mut self, f: &Tick, hover: Option<(usize, win::Monitor, Hover)>, in_previews: bool, actions: &mut Vec<Action>) {
        let hover = hover.filter(|(_, _, h)| h.running);
        if hover.as_ref().map(|h| &h.2.key) != self.muted.as_ref() {
            self.muted = None;
        }
        match hover.filter(|(_, _, h)| Some(&h.key) != self.muted.as_ref()) {
            Some((bar, monitor, h)) => {
                self.left_at = None;
                if self.open.as_ref().is_none_or(|o| o.key != h.key) {
                    let since = match &self.pending {
                        Some((k, t)) if *k == h.key => *t,
                        _ => f.now,
                    };
                    self.pending = Some((h.key.clone(), since));
                    // Once previews are open, moving to another icon switches them at once, like the taskbar.
                    if self.open.is_some() || f.now - since >= PREVIEW_DELAY {
                        self.open = Some(Open { key: h.key, bar, monitor, anchor: h.anchor, thumbs: Vec::new() });
                    }
                }
            }
            None if in_previews => self.left_at = None,
            None => {
                self.pending = None;
                if self.open.is_some() && f.now - *self.left_at.get_or_insert(f.now) > PREVIEW_GRACE {
                    self.close();
                }
            }
        }
        self.draw(f, actions);
    }

    fn draw(&mut self, f: &Tick, actions: &mut Vec<Action>) {
        let Some(o) = &self.open else { return };
        let Some(app) = f.apps.iter().find(|a| a.key == o.key).filter(|a| !a.windows.is_empty()) else {
            return self.close(); // its last window closed
        };
        let o = self.open.as_mut().unwrap();
        let (s, m) = (o.monitor.scale, o.monitor.rect);
        // Sorted by handle, so cards don't swap places as focus moves between the windows.
        let mut windows = app.windows.clone();
        windows.sort();
        // shortcut: windows past the monitor's width get no card, add the taskbar's list mode if that ever matters.
        let fit = (((m.right - m.left) as f32 / s + CARD_GAP) / (THUMB_W + 2.0 * CARD_PAD + CARD_GAP)) as usize;
        windows.truncate(fit.max(1));
        if !o.thumbs.iter().map(|t| t.0).eq(windows.iter().copied()) {
            o.thumbs = windows.iter().map(|&w| (w, win::Thumb::new(self.hwnd, w))).collect();
        }

        // Each picture fits in THUMB_W x THUMB_H; all cards share the tallest one's height.
        let srcs: Vec<Option<RECT>> = o.thumbs.iter().map(|t| t.1.as_ref().and_then(|t| t.source_rect())).collect();
        let pics: Vec<egui::Vec2> = srcs
            .iter()
            .map(|r| {
                let src = r.map_or(vec2(16.0, 9.0), |r| vec2((r.right - r.left) as f32, (r.bottom - r.top) as f32));
                src * (THUMB_W / src.x).min(THUMB_H / src.y)
            })
            .collect();
        let pic_h = pics.iter().fold(0.0f32, |h, p| h.max(p.y));
        let card_h = TITLE_H + pic_h + CARD_PAD;
        let mut x = 0.0;
        let cards: Vec<Rect> = pics
            .iter()
            .map(|p| {
                let r = Rect::from_min_size(pos2(x, 0.0), vec2((p.x + 2.0 * CARD_PAD).max(CARD_MIN_W), card_h));
                x = r.right() + CARD_GAP;
                r
            })
            .collect();
        let size = vec2(x - CARD_GAP, card_h);
        let (w, h) = ((size.x * s).round() as i32, (size.y * s).round() as i32);
        let margin = (8.0 * s) as i32;
        let left = (o.anchor.0 - w / 2).min(m.right - w - margin).max(m.left + margin);
        self.rect = RECT { left, top: o.anchor.1 - h, right: left + w, bottom: o.anchor.1 };
        let cur = win::cursor().map(|(x, y)| pos2((x - left) as f32 / s, (y - self.rect.top) as f32 / s));
        let hovered = cur.and_then(|c| cards.iter().position(|r| r.contains(c)));
        // The close button sits in the title row of the hovered card.
        let close_btn = |card: &Rect| Rect::from_min_size(pos2(card.right() - 4.0 - CLOSE, card.top() + (TITLE_H - CLOSE) / 2.0), vec2(CLOSE, CLOSE));
        let on_close = hovered.is_some_and(|i| cur.is_some_and(|c| close_btn(&cards[i]).contains(c)));
        if let Some(i) = hovered
            && f.clicks.iter().any(|&(h, right)| h == self.hwnd && !right)
        {
            actions.push(if on_close { Action::CloseWindow(windows[i]) } else { Action::Activate(windows[i]) });
        }

        for (((_, thumb), card), (pic, src)) in o.thumbs.iter().zip(&cards).zip(pics.iter().zip(&srcs)) {
            let Some(t) = thumb else { continue };
            let r = Rect::from_center_size(pos2(card.center().x, card.top() + TITLE_H + pic_h / 2.0), *pic);
            let px = |v: f32| (v * s).round() as i32;
            t.place(RECT { left: px(r.left()), top: px(r.top()), right: px(r.right()), bottom: px(r.bottom()) }, *src);
        }

        sync_icons(&self.surface.ctx, &mut self.icons, std::slice::from_ref(app));
        let icon = self.icons.get(&app.key).map(|t| t.id());
        let titles: Vec<String> = windows.iter().map(|&w| win::window_title(w)).collect();
        self.surface.frame(self.hwnd, self.rect, s, f.now, |p| {
            let panel = Rect::from_min_size(Pos2::ZERO, size);
            p.rect_filled(panel, 8.0, Color32::from_rgb(44, 44, 44));
            for (i, (card, title)) in cards.iter().zip(&titles).enumerate() {
                let hot = hovered == Some(i);
                if hot {
                    p.rect_filled(*card, 8.0, Color32::from_gray(62));
                    let b = close_btn(card);
                    if on_close {
                        p.rect_filled(b, 4.0, Color32::from_rgb(196, 43, 28));
                    }
                    let (c, d) = (b.center(), CLOSE * 0.18);
                    let stroke = (1.2, Color32::WHITE);
                    p.line_segment([c + vec2(-d, -d), c + vec2(d, d)], stroke);
                    p.line_segment([c + vec2(-d, d), c + vec2(d, -d)], stroke);
                }
                let icon_rect = Rect::from_min_size(card.min + vec2(CARD_PAD, (TITLE_H - 16.0) / 2.0), vec2(16.0, 16.0));
                if let Some(t) = icon {
                    p.image(t, icon_rect, FULL_UV, Color32::WHITE);
                }
                let x = icon_rect.right() + 8.0;
                let right = if hot { close_btn(card).left() - 4.0 } else { card.right() - CARD_PAD };
                let mut job = LayoutJob::simple_singleline(title.clone(), FontId::proportional(12.0), Color32::WHITE);
                job.wrap = TextWrapping::truncate_at_width(right - x);
                let galley = p.layout_job(job);
                p.galley(pos2(x, card.top() + (TITLE_H - galley.size().y) / 2.0), galley, Color32::WHITE);
            }
            // Last, so a hovered card's fill doesn't hide it.
            p.rect_stroke(panel, 8.0, (1.0, Color32::from_gray(70)), egui::StrokeKind::Inside);
        });
        if !std::mem::replace(&mut self.visible, true) {
            win::set_shown(self.hwnd, true);
        }
    }
}

// oxidock's own menu, sized like the taskbar's right-click menu (points).
const MENU_W: f32 = 172.0; // fits the two labels below
const MENU_ROW: f32 = 35.0;
const MENU_ITEMS: [(&str, &str); 2] = [("\u{E73E}", "Start with Windows"), ("\u{E7E8}", "Quit oxidock")]; // check mark, power

/// The tray icon: three rounded squares on a shelf, the middle one bigger, like a magnified dock.
/// White on transparent like Windows 11's own tray icons; BGRA, straight alpha, top row first.
// shortcut: white only, so it's faint on a light taskbar; pick black from the taskbar's colours if that matters.
fn dock_glyph(n: usize) -> Vec<u8> {
    // Rounded rectangles (left, top, right, bottom, corner radius), in units of the icon's size.
    const SHAPES: [[f32; 5]; 4] = [
        [0.03, 0.37, 0.25, 0.59, 0.06],
        [0.33, 0.25, 0.67, 0.59, 0.08],
        [0.75, 0.37, 0.97, 0.59, 0.06],
        [0.03, 0.67, 0.97, 0.75, 0.04],
    ];
    let inside = |x: f32, y: f32| {
        SHAPES.iter().any(|&[l, t, r, b, rad]| {
            let qx = ((x - (l + r) / 2.0).abs() - ((r - l) / 2.0 - rad)).max(0.0);
            let qy = ((y - (t + b) / 2.0).abs() - ((b - t) / 2.0 - rad)).max(0.0);
            qx * qx + qy * qy <= rad * rad
        })
    };
    // 4×4 samples per pixel for smooth edges.
    let at = |p: usize, s: usize| (p as f32 + (s % 4) as f32 * 0.25 + 0.125) / n as f32;
    (0..n * n)
        .flat_map(|i| {
            let hits = (0..16).filter(|&s| inside(at(i % n, s), at(i / n, s / 4))).count();
            [255, 255, 255, (hits * 255 / 16) as u8]
        })
        .collect()
}

/// oxidock's own menu, opened from its tray icon and drawn like the taskbar's right-click menu. Unlike the
/// dock it takes focus, as menus do, so Esc or a click anywhere else closes it.
// shortcut: no arrow-key navigation, add it if the menu grows past two items.
struct Menu {
    hwnd: win::Hwnd,
    surface: Surface,
    /// Where it is (physical px), its scale, and whether Start with Windows is ticked.
    open: Option<(RECT, f32, bool)>,
    shown: bool,
}

impl Drop for Menu {
    fn drop(&mut self) {
        win::remove_tray_icon(self.hwnd);
        win::destroy_window(self.hwnd);
    }
}

impl Menu {
    fn new() -> Self {
        let menu = Self { hwnd: win::create_window(true), surface: Surface::new(), open: None, shown: false };
        menu.add_icon();
        menu
    }

    fn add_icon(&self) {
        let n = win::tray_icon_size();
        win::add_tray_icon(self.hwnd, n, &dock_glyph(n));
    }

    /// Opens just above the taskbar from the cursor, to its right unless the monitor ends there.
    fn open(&mut self, m: win::Monitor, taskbar_top: i32) {
        let Some((x, _)) = win::cursor() else { return };
        let s = m.scale;
        let (w, h) = ((MENU_W * s).round() as i32, (MENU_ROW * MENU_ITEMS.len() as f32 * s).round() as i32);
        let left = if x + w <= m.rect.right { x } else { x - w };
        let bottom = taskbar_top - (2.0 * s).round() as i32;
        win::take_dismissed();
        self.open = Some((RECT { left, top: bottom - h, right: left + w, bottom }, s, win::autostart()));
    }

    fn close(&mut self) {
        self.open = None;
        if std::mem::replace(&mut self.shown, false) {
            win::set_shown(self.hwnd, false);
        }
    }

    /// Draws the open menu; returns the item clicked, if any.
    fn update(&mut self, f: &Tick) -> Option<usize> {
        let (rect, s, ticked) = self.open?;
        if win::take_dismissed() || f.clicks.iter().any(|c| c.0 != self.hwnd) {
            self.close();
            return None;
        }
        let cur = win::cursor().map(|(x, y)| pos2((x - rect.left) as f32 / s, (y - rect.top) as f32 / s));
        let size = vec2(MENU_W, MENU_ROW * MENU_ITEMS.len() as f32);
        let hovered = cur.filter(|c| Rect::from_min_size(Pos2::ZERO, size).contains(*c)).map(|c| (c.y / MENU_ROW) as usize);
        if hovered.is_some() && f.clicks.iter().any(|c| c.0 == self.hwnd) {
            self.close();
            return hovered;
        }
        self.surface.frame(self.hwnd, rect, s, f.now, |p| {
            let panel = Rect::from_min_size(Pos2::ZERO, size);
            p.rect_filled(panel, 8.0, Color32::from_rgb(44, 44, 44));
            for (i, (icon, text)) in MENU_ITEMS.into_iter().enumerate() {
                let row = Rect::from_min_size(pos2(0.0, i as f32 * MENU_ROW), vec2(MENU_W, MENU_ROW));
                if i > 0 {
                    p.hline(0.0..=MENU_W, row.top(), (1.0, Color32::from_gray(62)));
                }
                if hovered == Some(i) {
                    p.rect_filled(row.shrink2(vec2(4.0, 3.0)), 4.0, Color32::from_gray(58));
                }
                // Start with Windows shows its check mark only while on, like Windows' own toggle items.
                if i > 0 || ticked {
                    p.text(pos2(22.0, row.center().y), egui::Align2::CENTER_CENTER, icon, FontId::new(16.0, render::icons()), Color32::WHITE);
                }
                p.text(pos2(42.0, row.center().y), egui::Align2::LEFT_CENTER, text, FontId::proportional(14.0), Color32::WHITE);
            }
            p.rect_stroke(panel, 8.0, (1.0, Color32::from_gray(62)), egui::StrokeKind::Inside);
        });
        if !std::mem::replace(&mut self.shown, true) {
            win::set_shown(self.hwnd, true);
            win::activate(self.hwnd); // focus, so clicking elsewhere or Esc dismisses it
        }
        None
    }
}

struct Dock {
    state: Arc<Mutex<State>>,
    bars: Vec<Bar>,
    preview: Preview,
    menu: Menu,
    monitors: Vec<win::Monitor>,
    bounces: HashMap<String, f64>,
    last_check: f64,
    last_now: f64,
    quit: bool,
}

impl Dock {
    fn new(state: Arc<Mutex<State>>) -> Self {
        Self {
            state,
            bars: Vec::new(),
            preview: Preview::new(),
            menu: Menu::new(),
            monitors: Vec::new(),
            bounces: HashMap::new(),
            last_check: f64::MIN,
            last_now: 0.0,
            quit: false,
        }
    }

    fn click(&mut self, key: &str, apps: &[App], now: f64) {
        self.preview.mute(key.to_string());
        if win::SYSTEM_BUTTONS.contains(&key) {
            return win::press_system(key);
        }
        let Some(app) = apps.iter().find(|a| a.key == key) else { return };
        let fg = win::foreground();
        match (app.windows.as_slice(), app.windows.contains(&fg)) {
            ([], _) => {
                win::launch(&app.launch);
                self.bounces.insert(key.to_string(), now);
            }
            ([only], true) => win::minimize(*only),
            // Bring the bottom-most window up, so repeated clicks cycle through all of them.
            (all, true) => win::activate(*all.last().unwrap()),
            (all, false) => win::activate(all[0]),
        }
    }

    /// One frame of every window. Returns true while something is animating.
    fn frame(&mut self, now: f64) -> bool {
        let dt = (now - self.last_now).min(0.05) as f32;
        self.last_now = now;
        if now - self.last_check > 1.0 {
            self.last_check = now;
            // The watcher is started here, and again if it's ended, so the taskbar always gets restored.
            if !win::watcher_running() {
                spawn_self(&["--guard", &std::process::id().to_string()]);
            }
            let monitors = win::monitors();
            if monitors != self.monitors {
                self.preview.close();
                self.bars = monitors.iter().map(|m| Bar::new(*m)).collect();
                self.monitors = monitors;
            }
        }

        let State { apps, taskbars } = self.state.lock().unwrap().clone();
        let clicks = win::take_clicks();
        self.bounces.retain(|_, t0| now - *t0 < BOUNCE_SECS);
        let f = Tick { now, dt, apps: &apps, fg: win::foreground(), bounces: &self.bounces, clicks: &clicks };
        let taskbar_of = |m: &win::Monitor| {
            taskbars.iter().find(|t| {
                let (x, y) = ((t.cover.left + t.cover.right) / 2, (t.cover.top + t.cover.bottom) / 2);
                (m.rect.left..m.rect.right).contains(&x) && (m.rect.top..m.rect.bottom).contains(&y)
            })
        };

        let in_previews = self.preview.contains(win::cursor());
        let mut actions = Vec::new();
        let mut animating = !self.bounces.is_empty();
        let mut hover = None;
        for (i, bar) in self.bars.iter_mut().enumerate() {
            let preview = self.preview.key_on(i);
            let (a, h) = bar.show(&f, taskbar_of(&bar.monitor), preview, in_previews && preview.is_some(), &mut actions);
            animating |= a;
            hover = hover.or(h.map(|h| (i, bar.monitor, h)));
        }
        self.preview.update(&f, hover, in_previews, &mut actions);
        let (tray_clicked, tray_lost) = win::take_tray();
        if tray_lost {
            self.menu.add_icon();
        }
        // The menu opens above the taskbar the tray icon was clicked on, like the tray's own menus.
        if let Some((x, y)) = win::cursor().filter(|_| tray_clicked)
            && let Some(m) = self.monitors.iter().find(|m| (m.rect.left..m.rect.right).contains(&x) && (m.rect.top..m.rect.bottom).contains(&y))
        {
            self.preview.close();
            self.menu.open(*m, taskbar_of(m).map_or(y, |t| win::window_rect(t.hwnd).top));
        }
        match self.menu.update(&f) {
            Some(0) => win::set_autostart(!win::autostart()),
            Some(1) => self.quit = true,
            _ => {}
        }

        for action in actions {
            match action {
                Action::Click(key) => self.click(&key, &apps, now),
                Action::Menu(key, tray) => {
                    self.preview.mute(key.clone());
                    // System buttons are found by their own ID; apps by their taskbar button's app ID.
                    let id = match apps.iter().find(|a| a.key == key) {
                        Some(a) => a.button.as_ref().map(|b| format!("Appid: {b}")),
                        None => Some(key),
                    };
                    // shortcut: an app whose taskbar button we couldn't match gets no menu; add our own Close/Launch menu if that happens often.
                    if let Some(id) = id {
                        win::show_context_menu(tray, &id);
                    }
                }
                Action::Activate(h) => {
                    self.preview.close();
                    win::activate(h);
                }
                // The card goes once the app list refreshes and the window is really gone (it may ask to save first).
                Action::CloseWindow(h) => win::close_window(h),
            }
        }
        animating
    }
}

/// Gives the taskbars their full shape back when main returns or unwinds.
struct RestoreTaskbars;

impl Drop for RestoreTaskbars {
    fn drop(&mut self) {
        win::restore_taskbars();
    }
}

fn spawn_self(args: &[&str]) {
    let _ = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(args).spawn());
}

fn main() {
    // A killed dock can't clean up, so a detached copy of it waits for the dock to exit and gives the taskbars back.
    let args: Vec<String> = std::env::args().collect();
    match (args.get(1).map(String::as_str), args.get(2)) {
        // Spawned once more so its parent is gone and Task Manager doesn't group (and end) it with the dock.
        (Some("--guard"), Some(pid)) => return spawn_self(&["--watch", pid]),
        (Some("--watch"), Some(pid)) => {
            win::hold_watcher();
            win::wait_for_exit(pid.parse().unwrap_or(0));
            return win::restore_taskbars();
        }
        _ => {}
    }
    win::dpi_aware();
    if win::already_running() {
        return;
    }
    win::com_init(); // UI Automation, for the taskbar buttons' right-click menus
    let _restore = RestoreTaskbars;
    let mut dock = Dock::new(apps::spawn(SPREAD));
    let start = Instant::now();
    while !dock.quit {
        win::pump();
        let animating = dock.frame(start.elapsed().as_secs_f64());
        win::wait(animating, IDLE_MS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnify_falloff() {
        assert_eq!(magnify(0.0), MAX_SCALE);
        assert!((magnify(RANGE) - 1.0).abs() < 1e-6);
        assert!((magnify(RANGE * 5.0) - 1.0).abs() < 1e-6);
        assert!(magnify(RANGE / 2.0) > 1.0 && magnify(RANGE / 2.0) < MAX_SCALE);
    }

    #[test]
    fn dock_glyph_shape() {
        let n = 20;
        let img = dock_glyph(n);
        assert_eq!(img.len(), n * n * 4);
        let alpha = |x: usize, y: usize| img[(y * n + x) * 4 + 3];
        assert_eq!(alpha(0, 0), 0); // transparent corner
        assert_eq!(alpha(10, 8), 255); // inside the big middle square
        assert_eq!(alpha(10, 12), 0); // gap between the squares and the shelf
        assert_eq!(alpha(10, 14), 255); // the shelf
        assert_eq!(alpha(2, 6), 0); // above the small left square: the middle one is taller
    }
}
