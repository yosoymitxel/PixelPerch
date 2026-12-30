//! A tile for every assistant the user keeps (#27), with drag-to-reorder.

use std::collections::HashMap;
use std::time::Instant;

use super::usage::{self, Usage};
use super::{Face, Tile, reordered, tiles};
use crate::config::{Rgba, Theme};
use crate::controls::system;
use crate::events::AppEvent;
use crate::i18n::tr;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::brand::Brands;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::widgets::panel::arc;

const COLUMNS: usize = 7;
const GAP: f32 = 6.0;
const RADIUS: f32 = 16.0;
const TILE_ALPHA: u8 = 0x12;
const LOGO: f32 = 30.0;
const LABEL_H: f32 = 16.0;
/// Between a logo and its name, where the tile is high enough.
const SPACE: f32 = 10.0;

/// The Claude plan's limits, a ring each, beside the tiles. Up to `ROWS`
/// tiles are rows in a column; more keep their grid, and the rings get smaller.
const ROWS: usize = 3;
const SIDE_W: f32 = 160.0;
const NARROW_W: f32 = 104.0;
const RING: f32 = 104.0;
const RINGS: usize = 3;
const PAD: f32 = 14.0;
/// Where the words of a row begin, and its logo's size.
const ROW_WORDS: f32 = 54.0;
const ROW_LOGO: f32 = 26.0;
/// Below this width there is no room for seven tiles in a row.
const FULL_W: f32 = 440.0;
const C_CLAUDE: Rgba = Rgba(0xD9, 0x77, 0x57, 0xFF);
/// From here on, a limit is nearly used up.
const NEARLY: u8 = 90;
const C_NEARLY: Rgba = Rgba(0xFF, 0x6B, 0x62, 0xFF);
const GLYPH_DUET: char = '\u{E9D2}';
const GLYPH_OPEN: char = '\u{E8A7}';

/// A website's tile and an app's until its icon is read.
const GLYPH_SITE: char = '\u{E774}';
const GLYPH_APP: char = '\u{E71D}';

/// Pointer travel (DIP) before a press turns into a reorder drag.
const DRAG_START_DIP: f32 = 6.0;
const SLOT_INSET: f32 = 2.0;
const OVERFLOW_DIP: f32 = 6.0;
const LIFT_GROW: f32 = 2.5;

/// Critically damped spring rates (1/s): framerate-independent.
const OMEGA_SLOT: f32 = 22.0;
const OMEGA_FOLLOW: f32 = 55.0;
const OMEGA_DROP: f32 = 24.0;
const OMEGA_LIFT: f32 = 26.0;
const MAX_DT: f32 = 0.05;
const REST_POS: f32 = 0.15;
const REST_VEL: f32 = 3.0;
const REST_LIFT: f32 = 0.005;
const REST_LIFT_VEL: f32 = 0.05;
const FRAME_MS: u32 = 16;

#[derive(Clone, Copy, Debug, Default)]
struct Spring {
    pos: f32,
    vel: f32,
}

impl Spring {
    fn at(pos: f32) -> Self {
        Self { pos, vel: 0.0 }
    }

    fn snap(&mut self, target: f32) {
        self.pos = target;
        self.vel = 0.0;
    }

    fn step(&mut self, target: f32, omega: f32, dt: f32, rest_dist: f32, rest_vel: f32) -> bool {
        let dt = dt.clamp(0.0, MAX_DT);
        let decay = (-omega * dt).exp();
        let from = self.pos - target;
        let carry = (self.vel + omega * from) * dt;
        self.pos = target + (from + carry) * decay;
        self.vel = (self.vel - omega * carry) * decay;
        let moving = (self.pos - target).abs() > rest_dist || self.vel.abs() > rest_vel;
        if !moving {
            self.snap(target);
        }
        moving
    }
}

#[derive(Clone, Copy, Debug)]
struct Motion {
    x: Spring,
    y: Spring,
    lift: Spring,
}

impl Motion {
    fn at(x: f32, y: f32) -> Self {
        Self { x: Spring::at(x), y: Spring::at(y), lift: Spring::at(0.0) }
    }
}

struct Drag {
    key: String,
    index: usize,
    before: Vec<String>,
    origin: (f32, f32),
    grab: (f32, f32),
    pointer: (f32, f32),
    active: bool,
}

pub struct AiPanel {
    brands: Brands,
    tiles: Vec<Tile>,
    area: Option<RectF>,
    drag: Option<Drag>,
    floating: Option<String>,
    motion: HashMap<String, Motion>,
    last_step: Option<Instant>,
    animating: bool,
    usage: Usage,
}

impl Default for AiPanel {
    fn default() -> Self {
        Self {
            brands: Brands::default(),
            tiles: tiles(&Default::default()),
            area: None,
            drag: None,
            floating: None,
            motion: HashMap::new(),
            last_step: None,
            animating: false,
            usage: Usage::default(),
        }
    }
}

/// Tile number `i` of `n`: up to seven a row, fewer share the width. Beside
/// the limits there is room for five or six, or they are rows.
fn tile(i: usize, n: usize, area: RectF) -> RectF {
    let most = match area.w {
        w if is_column(w) => 1,
        w if w < FULL_W => if n > 15 { 6 } else { 5 },
        _ => COLUMNS,
    };
    let cols = n.clamp(1, most);
    let rows = n.div_ceil(cols).max(1);
    let w = (area.w - GAP * (cols - 1) as f32) / cols as f32;
    let h = (area.h - GAP * (rows - 1) as f32) / rows as f32;
    RectF { x: area.x + (i % cols) as f32 * (w + GAP), y: area.y + (i / cols) as f32 * (h + GAP), w, h }
}

fn is_column(w: f32) -> bool {
    w < SIDE_W + 1.0
}

/// Where the limits, `n` tiles and the row for Duet's credit go. In a grid the
/// limits themselves open Claude's page.
fn split(r: RectF, n: usize) -> (RectF, RectF, Option<RectF>) {
    if n > ROWS {
        let x = NARROW_W + GAP;
        return (RectF { w: NARROW_W, ..r }, RectF { x: r.x + x, w: r.w - x, ..r }, None);
    }
    let side = RectF { x: r.x + r.w - SIDE_W, w: SIDE_W, ..r };
    let row = (r.h - GAP * n as f32) / (n + 1) as f32;
    (RectF { w: r.w - SIDE_W - GAP, ..r }, RectF { h: r.h - row - GAP, ..side }, Some(RectF { y: r.y + r.h - row, h: row, ..side }))
}

/// A row's name, and below it what it is.
fn row_words(p: &mut Painter, r: RectF, name: &str, detail: &str) {
    let theme = p.theme.clone();
    let mid = r.y + r.h / 2.0;
    let line = RectF { x: r.x + ROW_WORDS, w: r.w - ROW_WORDS - 10.0, ..r };
    p.text(name, RectF { y: mid - 17.0, h: 18.0, ..line }, &TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() });
    p.text(detail, RectF { y: mid, h: 16.0, ..line }, &TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() });
}

/// How much is used, as a ring filling `r` (a square); None: not known.
fn draw_ring(p: &mut Painter, r: RectF, used: Option<u8>) {
    let color = if used.is_some_and(|u| u >= NEARLY) { C_NEARLY } else { C_CLAUDE };
    let width = (r.w / 17.0).max(3.5);
    let (cx, cy, radius) = (r.x + r.w / 2.0, r.y + r.h / 2.0, (r.w - width) / 2.0);
    p.stroke(&arc(cx, cy, radius, 1.0), width, Rgba(color.0, color.1, color.2, 0x30));
    if let Some(u) = used.filter(|u| *u > 0) {
        p.stroke(&arc(cx, cy, radius, f32::from(u) / 100.0), width, color);
    }
    let words = used.map_or("\u{2026}".into(), |u| format!("{u}%"));
    let st = TextStyle { size: (r.w * 0.23).max(10.0), weight: 600, color: p.theme.text, align: Align::Center, ..TextStyle::default() };
    p.text(&words, r, &st);
}

fn drag_top_left(pointer: (f32, f32), grab: (f32, f32), size: (f32, f32), area: RectF) -> (f32, f32) {
    let min_x = area.x - OVERFLOW_DIP;
    let max_x = (area.x + area.w - size.0 + OVERFLOW_DIP).max(min_x);
    let min_y = area.y - OVERFLOW_DIP;
    let max_y = (area.y + area.h - size.1 + OVERFLOW_DIP).max(min_y);
    ((pointer.0 - grab.0).clamp(min_x, max_x), (pointer.1 - grab.1).clamp(min_y, max_y))
}

fn target_slot(cx: f32, cy: f32, current: usize, count: usize, area: RectF) -> usize {
    if count <= 1 {
        return 0;
    }
    if let Some(idx) = (0..count).find(|&idx| tile(idx, count, area).inset(SLOT_INSET).contains(cx, cy)) {
        return idx;
    }
    let last = tile(count - 1, count, area);
    if cy >= last.y && cx >= last.x + last.w {
        return count - 1;
    }
    if !area.contains(cx, cy) {
        return (0..count)
            .min_by(|&a, &b| {
                let dist = |idx| {
                    let rect = tile(idx, count, area);
                    (rect.x + rect.w / 2.0 - cx).powi(2) + (rect.y + rect.h / 2.0 - cy).powi(2)
                };
                dist(a).total_cmp(&dist(b))
            })
            .unwrap_or(current);
    }
    current
}

fn same_area(a: RectF, b: RectF) -> bool {
    (a.x - b.x).abs() < 0.5 && (a.y - b.y).abs() < 0.5 && (a.w - b.w).abs() < 0.5 && (a.h - b.h).abs() < 0.5
}

impl AiPanel {
    fn open_tile(&self, index: usize, ctx: &mut Ctx) {
        if let Some(item) = self.tiles.get(index) {
            if super::is_site(&item.target) {
                super::tabs::open(&item.name, &item.target);
            } else if super::opens(&item.target) && !crate::taskbar::pins::invoke_item(&item.target) {
                crate::log::debug("ai: the app did not start");
            }
            ctx.tx.send(AppEvent::CloseIsland);
        }
    }

    fn reset_motion(&mut self) {
        self.floating = None;
        self.motion.clear();
        self.last_step = None;
        self.animating = false;
    }

    fn restore_order(&mut self, before: &[String]) {
        self.tiles.sort_by_key(|item| before.iter().position(|key| key == &item.key).unwrap_or(usize::MAX));
    }

    fn cancel_drag(&mut self) {
        if let Some(drag) = self.drag.take()
            && drag.active
        {
            self.restore_order(&drag.before);
        }
    }

    fn update_drag_order(&mut self, area: RectF) {
        let count = self.tiles.len();
        let Some(drag) = self.drag.as_mut().filter(|drag| drag.active) else { return };
        let sample = tile(0, count, area);
        let (tx, ty) = drag_top_left(drag.pointer, drag.grab, (sample.w, sample.h), area);
        let next = target_slot(tx + sample.w / 2.0, ty + sample.h / 2.0, drag.index, count, area);
        if next != drag.index && drag.index < count && next < count {
            let moved = self.tiles.remove(drag.index);
            self.tiles.insert(next, moved);
            drag.index = next;
        }
    }

    fn step_motion(&mut self, area: RectF, dt: f32, animate: bool) {
        let count = self.tiles.len();
        let dragging_key = self.drag.as_ref().filter(|drag| drag.active).map(|drag| drag.key.as_str());
        if count == 0 || (dragging_key.is_none() && self.motion.is_empty()) {
            self.reset_motion();
            return;
        }
        let sample = tile(0, count, area);
        let drag_target = self.drag.as_ref().filter(|drag| drag.active).map(|drag| {
            drag_top_left(drag.pointer, drag.grab, (sample.w, sample.h), area)
        });
        let mut any_moving = dragging_key.is_some();

        for (idx, item) in self.tiles.iter().enumerate() {
            let slot = tile(idx, count, area);
            let is_dragged = dragging_key == Some(item.key.as_str());
            let (tx, ty, target_lift, omega) = if is_dragged {
                let (dx, dy) = drag_target.unwrap_or((slot.x, slot.y));
                (dx, dy, 1.0, OMEGA_FOLLOW)
            } else if self.floating.as_deref() == Some(item.key.as_str()) {
                (slot.x, slot.y, 0.0, OMEGA_DROP)
            } else {
                (slot.x, slot.y, 0.0, OMEGA_SLOT)
            };
            let state = self.motion.entry(item.key.clone()).or_insert_with(|| Motion::at(slot.x, slot.y));
            if !animate {
                state.x.snap(tx);
                state.y.snap(ty);
                state.lift.snap(target_lift);
            } else {
                any_moving |= state.x.step(tx, omega, dt, REST_POS, REST_VEL);
                any_moving |= state.y.step(ty, omega, dt, REST_POS, REST_VEL);
                any_moving |= state.lift.step(target_lift, OMEGA_LIFT, dt, REST_LIFT, REST_LIFT_VEL);
            }
        }

        self.motion.retain(|key, _| self.tiles.iter().any(|item| &item.key == key));
        self.animating = animate && any_moving;
        if !any_moving {
            self.reset_motion();
        }
    }

    fn draw_tile(&mut self, p: &mut Painter, theme: &Theme, item: &Tile, base: RectF, lift: f32) {
        let lift = lift.clamp(0.0, 1.0);
        let (rect, radius) = if lift > 0.01 {
            let grow = LIFT_GROW * lift;
            (RectF { x: base.x - grow, y: base.y - grow, w: base.w + 2.0 * grow, h: base.h + 2.0 * grow }, RADIUS + lift)
        } else {
            (base, RADIUS)
        };
        if lift > 0.01 {
            let ambient = RectF { x: rect.x - 1.5 * lift, y: rect.y + 5.0 * lift, w: rect.w + 3.0 * lift, h: rect.h + 2.0 * lift };
            p.round_rect(ambient, radius + 1.0, Rgba(0, 0, 0, (24.0 * lift).round() as u8));
            p.round_rect(RectF { y: rect.y + 2.5 * lift, ..rect }, radius, Rgba(0, 0, 0, (42.0 * lift).round() as u8));
            p.round_rect(rect, radius, Rgba(theme.tint.0, theme.tint.1, theme.tint.2, (220.0 * lift).round() as u8));
            let alpha = (TILE_ALPHA as f32 + 22.0 * lift).round() as u8;
            p.round_rect(rect, radius, Rgba(theme.text.0, theme.text.1, theme.text.2, alpha));
            p.sheen(rect, radius, theme.text, (24.0 * lift).round() as u8);
            p.round_rect_stroke(rect, radius, 1.0, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, (130.0 * lift).round() as u8));
        } else {
            p.round_rect(rect, radius, Rgba(theme.text.0, theme.text.1, theme.text.2, TILE_ALPHA));
        }

        if self.area.is_some_and(|a| is_column(a.w)) {
            let size = ROW_LOGO + 2.0 * lift;
            self.draw_logo(p, theme, item, RectF { x: rect.x + 16.0, y: rect.y + (rect.h - size) / 2.0, w: size, h: size });
            let what = if matches!(item.face, Face::App(_)) { tr("PC app") } else { tr("Web") };
            return row_words(p, rect, &item.name, what);
        }
        let logo_size = LOGO + 2.0 * lift;
        let space = SPACE.min((rect.h - logo_size - LABEL_H - 2.0) / 3.0).max(0.0);
        let y = rect.y + (rect.h - logo_size - space - LABEL_H) / 2.0;
        let logo = RectF { x: rect.x + (rect.w - logo_size) / 2.0, y, w: logo_size, h: logo_size };
        self.draw_logo(p, theme, item, logo);
        let name = TextStyle { size: 11.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
        p.text(&item.name, RectF { y: y + logo_size + space, h: LABEL_H, ..rect }, &name);
    }

    fn draw_logo(&mut self, p: &mut Painter, theme: &Theme, item: &Tile, r: RectF) {
        let glyph = r.w * 0.73;
        match &item.face {
            Face::Brand(brand) => self.brands.draw(p, *brand, r),
            Face::App(source) => match crate::ui::app_icons::get(source) {
                Some(bmp) => p.scaled_image(&bmp, r),
                None => p.icon(GLYPH_APP, r, glyph, theme.subtext),
            },
            Face::Site => p.icon(GLYPH_SITE, r, glyph, theme.text),
        }
    }

    /// The limits to show: name, percent used, when it starts again (in words
    /// and just the time). While Claude Code is asked, the two every plan has.
    fn rings(&self) -> Vec<(String, Option<u8>, [String; 2])> {
        let today = chrono::Local::now().date_naive();
        if self.usage.limits.is_empty() {
            return [tr("Session"), tr("Week")].map(|name| (name.into(), None, Default::default())).into();
        }
        self.usage.limits.iter().take(RINGS).map(|l| (l.name().into(), Some(l.used), [l.resets_text(today), l.when(today)])).collect()
    }

    /// A card for each limit, side by side.
    fn draw_limits(&self, p: &mut Painter, r: RectF) {
        let theme = p.theme.clone();
        let back = Rgba(theme.text.0, theme.text.1, theme.text.2, TILE_ALPHA);
        let soft = TextStyle { size: 11.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        if self.usage.limits.is_empty() && !self.usage.asking {
            p.round_rect(r, RADIUS, back);
            return p.text(tr("Claude Code didn't say how much is used"), r.inset(PAD), &soft);
        }
        let rings = self.rings();
        let n = rings.len() as f32;
        let w = (r.w - GAP * (n - 1.0)) / n;
        for (i, (name, used, resets)) in rings.iter().enumerate() {
            let card = RectF { x: r.x + i as f32 * (w + GAP), w, ..r };
            p.round_rect(card, RADIUS, back);
            let inner = card.inset(PAD);
            p.text(name, RectF { h: 18.0, ..inner }, &TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() });
            let foot = RectF { y: inner.y + inner.h - 16.0, h: 16.0, ..inner };
            let room = foot.y - inner.y - 18.0;
            let size = RING.min(inner.w).min(room - 12.0);
            draw_ring(p, RectF { x: card.x + (w - size) / 2.0, y: inner.y + 18.0 + (room - size) / 2.0, w: size, h: size }, *used);
            // Between three there may be room for the time only.
            let fits = p.text_width(&resets[0], &soft) <= foot.w;
            p.text(&resets[usize::from(!fits)], foot, &soft);
        }
    }

    /// All of them in one narrow card, one above the other.
    fn draw_limits_narrow(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, Rgba(theme.text.0, theme.text.1, theme.text.2, TILE_ALPHA));
        hits.push(HitRegion { rect: r, action: Action::ClaudeUsage, drag: false });
        let rings = self.rings();
        let h = (r.h - 14.0) / rings.len() as f32;
        let st = TextStyle { size: 10.5, weight: 600, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        for (i, (name, used, _)) in rings.iter().enumerate() {
            let slot = RectF { y: r.y + 7.0 + i as f32 * h, h, ..r };
            let size = (h - 22.0).min(r.w - 2.0 * PAD);
            draw_ring(p, RectF { x: r.x + (r.w - size) / 2.0, y: slot.y + 3.0, w: size, h: size }, *used);
            p.text(name, RectF { x: r.x + 6.0, w: r.w - 12.0, y: slot.y + size + 4.0, h: 15.0 }, &st);
        }
    }

    /// The rest is on Claude's own page: Duet's credit, too.
    fn draw_credit(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, Rgba(theme.text.0, theme.text.1, theme.text.2, TILE_ALPHA));
        p.icon(GLYPH_DUET, RectF { x: r.x + 16.0, w: ROW_LOGO, ..r }, 20.0, theme.text);
        row_words(p, RectF { w: r.w - 18.0, ..r }, "Duet", tr("See the credit"));
        p.icon(GLYPH_OPEN, RectF { x: r.x + r.w - 28.0, w: 16.0, ..r }, 10.0, theme.subtext);
        hits.push(HitRegion { rect: r, action: Action::ClaudeUsage, drag: false });
    }
}

impl Panel for AiPanel {
    fn id(&self) -> PanelId {
        PanelId::Ai
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.tiles = tiles(&ctx.cfg.ai);
        self.drag = None;
        self.reset_motion();
        if self.tiles.iter().any(|item| matches!(item.face, Face::App(_))) {
            crate::ui::app_icons::start(ctx.tx.clone());
        }
        self.usage.open(self.tiles.iter().any(|t| t.key == "claude"), ctx.tx);
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.cancel_drag();
        self.reset_motion();
        self.usage.close();
    }

    fn tick_ms(&self) -> Option<u32> {
        self.animating.then_some(FRAME_MS)
    }

    fn holds_open(&self) -> bool {
        self.drag.as_ref().is_some_and(|drag| drag.active)
    }

    fn on_press(&mut self, x: f32, y: f32, _ctx: &mut Ctx) -> bool {
        if self.tiles.len() <= 1 || crate::ui::touch::from_finger() {
            return false;
        }
        let Some(area) = self.area else { return false };
        let count = self.tiles.len();
        let Some(index) = (0..count).find(|&idx| tile(idx, count, area).contains(x, y)) else { return false };
        let key = self.tiles[index].key.clone();
        let slot = tile(index, count, area);
        let (rx, ry) = self.motion.get(&key).map_or((slot.x, slot.y), |state| (state.x.pos, state.y.pos));
        let before = self.tiles.iter().map(|item| item.key.clone()).collect();
        self.drag = Some(Drag { key, index, before, origin: (x, y), grab: (x - rx, y - ry), pointer: (x, y), active: false });
        true
    }

    fn on_press_move(&mut self, x: f32, y: f32) {
        let Some(area) = self.area else { return };
        let Some(drag) = self.drag.as_mut() else { return };
        drag.pointer = (x, y);
        if !drag.active && (x - drag.origin.0).hypot(y - drag.origin.1) >= DRAG_START_DIP {
            drag.active = true;
            let key = drag.key.clone();
            let count = self.tiles.len();
            for (idx, item) in self.tiles.iter().enumerate() {
                let slot = tile(idx, count, area);
                self.motion.entry(item.key.clone()).or_insert_with(|| Motion::at(slot.x, slot.y));
            }
            self.floating = Some(key);
            self.last_step = Some(Instant::now());
            self.animating = crate::ui::hover::animations_on();
        }
        self.update_drag_order(area);
    }

    fn on_press_end(&mut self, let_go: bool, ctx: &mut Ctx) -> bool {
        let Some(drag) = self.drag.take() else { return false };
        if !drag.active {
            if let_go
                && let Some(area) = self.area
                && tile(drag.index, self.tiles.len(), area).contains(drag.pointer.0, drag.pointer.1)
            {
                self.open_tile(drag.index, ctx);
            }
            return false;
        }
        let animate = crate::ui::hover::animations_on();
        self.floating = Some(drag.key);
        if animate {
            self.last_step.get_or_insert_with(Instant::now);
        } else {
            self.last_step = None;
        }
        self.animating = animate;
        if !let_go {
            self.restore_order(&drag.before);
            return true;
        }
        let shown: Vec<String> = self.tiles.iter().map(|item| item.key.clone()).collect();
        if shown != drag.before {
            let order = reordered(&ctx.cfg.ai.order, &shown);
            let toml = crate::settings::edit::toml_array(&order);
            match crate::settings::edit::save_key("ai", "order", &toml) {
                Ok(_) => {
                    crate::settings::window::reread();
                    ctx.tx.send(AppEvent::ConfigChanged);
                }
                Err(err) => crate::log::debug(&err.to_string()),
            }
        }
        true
    }

    fn draw(&mut self, p: &mut Painter, whole: RectF, hits: &mut Vec<HitRegion>) {
        let mut area = whole;
        if self.usage.shows() {
            let (limits, tiles, credit) = split(whole, self.tiles.len());
            area = tiles;
            match credit {
                Some(r) => {
                    self.draw_limits(p, limits);
                    self.draw_credit(p, r, hits);
                }
                None => self.draw_limits_narrow(p, limits, hits),
            }
        }
        if self.area.is_some_and(|prev| !same_area(prev, area)) {
            self.motion.clear();
            self.floating = self.drag.as_ref().filter(|drag| drag.active).map(|drag| drag.key.clone());
        }
        self.area = Some(area);

        let animate = crate::ui::hover::animations_on();
        let now = Instant::now();
        let dt = self.last_step.map_or(0.0, |prev| now.duration_since(prev).as_secs_f32());
        self.step_motion(area, dt, animate);
        self.last_step = self.animating.then_some(now);

        let theme = p.theme.clone();
        let count = self.tiles.len();
        let is_dragging = self.drag.as_ref().is_some_and(|drag| drag.active);
        let floating_key = self.floating.clone();

        if let Some(drag) = self.drag.as_ref().filter(|drag| drag.active) {
            let lift = self.motion.get(&drag.key).map_or(1.0, |state| state.lift.pos).clamp(0.0, 1.0);
            if lift > 0.01 && drag.index < count {
                let slot = tile(drag.index, count, area);
                p.round_rect(slot, RADIUS, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, (16.0 * lift).round() as u8));
                p.round_rect_stroke(slot, RADIUS, 1.25, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, (96.0 * lift).round() as u8));
            }
        }

        let mut floating_draw: Option<(usize, RectF, f32)> = None;
        for idx in 0..count {
            let slot = tile(idx, count, area);
            let key = &self.tiles[idx].key;
            let (rect, lift) = match self.motion.get(key) {
                Some(state) => (RectF { x: state.x.pos, y: state.y.pos, w: slot.w, h: slot.h }, state.lift.pos),
                None => (slot, 0.0),
            };
            if floating_key.as_deref() == Some(key.as_str()) {
                floating_draw = Some((idx, rect, lift));
            } else {
                let item = self.tiles[idx].clone();
                self.draw_tile(p, &theme, &item, rect, lift);
            }
            if !is_dragging {
                hits.push(HitRegion { rect: slot, action: Action::Ai(idx), drag: false });
            }
        }

        if let Some((idx, rect, lift)) = floating_draw {
            let item = self.tiles[idx].clone();
            self.draw_tile(p, &theme, &item, rect, lift);
        }
    }

    fn on_action(&mut self, action: &Action, ctx: &mut Ctx) -> bool {
        match action {
            Action::Ai(index) => self.open_tile(*index, ctx),
            Action::ClaudeUsage => {
                system::open(usage::PAGE);
                ctx.tx.send(AppEvent::CloseIsland);
            }
            _ => {}
        }
        false
    }

    fn on_event(&mut self, event: &AppEvent, _ctx: &mut Ctx) -> bool {
        let AppEvent::ClaudeUsage(news) = event else { return false };
        self.usage.on_news(news);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: RectF = RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 };

    #[test]
    fn every_assistant_has_a_tile_of_its_own_with_room_for_its_name() {
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("ai", 528, 202, |p| {
            AiPanel::default().draw(p, AREA, &mut hits);
            let st = TextStyle { size: 11.0, weight: 600, ..TextStyle::default() };
            for link in &super::super::LINKS {
                assert!(p.text_width(link.name, &st) <= tile(0, super::super::LINKS.len(), AREA).w, "{}", link.name);
                assert!(link.url.starts_with("https://"));
            }
        });
        assert_eq!(hits.len(), super::super::LINKS.len());
        let last = hits.last().unwrap().rect;
        assert!(last.x + last.w <= AREA.w + 0.01 && last.y + last.h <= AREA.h + 0.01);
    }

    #[test]
    fn dragging_across_slots_reorders_tiles_and_keeps_gap_hysteresis() {
        let count = super::super::LINKS.len();
        let first = tile(0, count, AREA);
        let second = tile(1, count, AREA);
        let gap_x = first.x + first.w + GAP / 2.0;
        let mid_y = first.y + first.h / 2.0;
        assert_eq!(target_slot(gap_x, mid_y, 0, count, AREA), 0);
        assert_eq!(target_slot(second.x + second.w / 2.0, mid_y, 0, count, AREA), 1);

        let second_row = tile(COLUMNS + 2, count, AREA);
        assert_eq!(
            target_slot(second_row.x + second_row.w / 2.0, second_row.y + second_row.h / 2.0, 0, count, AREA),
            COLUMNS + 2
        );
        assert_eq!(target_slot(AREA.w + 40.0, AREA.h + 40.0, 0, count, AREA), count - 1);
        let last_partial = tile(14, 15, AREA);
        assert_eq!(target_slot(last_partial.x + last_partial.w + 50.0, last_partial.y + last_partial.h / 2.0, 0, 15, AREA), 14);
    }

    #[test]
    fn displaced_tiles_glide_smoothly_and_settle_to_rest() {
        let mut panel = AiPanel::default();
        panel.area = Some(AREA);
        let count = panel.tiles.len();
        let first = tile(0, count, AREA);
        let third = tile(2, count, AREA);
        let start = (first.x + first.w / 2.0, first.y + first.h / 2.0);
        let before: Vec<String> = panel.tiles.iter().map(|item| item.key.clone()).collect();

        panel.drag = Some(Drag {
            key: before[0].clone(),
            index: 0,
            before: before.clone(),
            origin: start,
            grab: (first.w / 2.0, first.h / 2.0),
            pointer: start,
            active: false,
        });

        panel.on_press_move(start.0 + 2.0, start.1 + 1.0);
        assert!(!panel.drag.as_ref().unwrap().active);
        assert_eq!(panel.tiles[0].key, before[0]);

        panel.on_press_move(third.x + third.w / 2.0, third.y + third.h / 2.0);
        assert!(panel.drag.as_ref().unwrap().active);
        assert_eq!(panel.tiles[2].key, before[0]);
        assert_eq!(panel.tiles[0].key, before[1]);

        panel.step_motion(AREA, 0.016, true);
        let shifted = panel.motion.get(&before[1]).expect("spring tracked");
        assert!(shifted.x.pos > first.x && shifted.x.pos < tile(1, count, AREA).x);
        let lifted = panel.motion.get(&before[0]).expect("dragged spring tracked");
        assert!(lifted.lift.pos > 0.0 && lifted.lift.pos < 1.0);
        assert!(panel.tick_ms().is_some());

        panel.drag = None;
        for _ in 0..80 {
            panel.step_motion(AREA, 0.016, true);
        }
        assert!(panel.tick_ms().is_none());
        assert!(panel.floating.is_none());
        assert!(panel.motion.is_empty());
    }

    #[test]
    fn cancelling_a_drag_restores_the_previous_order() {
        let mut panel = AiPanel::default();
        panel.area = Some(AREA);
        let count = panel.tiles.len();
        let first = tile(0, count, AREA);
        let second = tile(1, count, AREA);
        let before: Vec<String> = panel.tiles.iter().map(|item| item.key.clone()).collect();
        panel.drag = Some(Drag {
            key: before[0].clone(),
            index: 0,
            before: before.clone(),
            origin: (first.x + first.w / 2.0, first.y + first.h / 2.0),
            grab: (first.w / 2.0, first.h / 2.0),
            pointer: (first.x + first.w / 2.0, first.y + first.h / 2.0),
            active: false,
        });
        panel.on_press_move(second.x + second.w / 2.0, second.y + second.h / 2.0);
        assert_eq!(panel.tiles[1].key, before[0]);
        panel.cancel_drag();
        assert_eq!(panel.tiles.iter().map(|item| item.key.clone()).collect::<Vec<_>>(), before);
    }

    /// With `limits` of the plan's limits, beside `tiles` tiles.
    fn with_limits(tiles: usize, limits: usize) -> AiPanel {
        let mut panel = AiPanel::default();
        let more = panel.tiles.clone();
        panel.tiles.extend(more);
        panel.tiles.truncate(tiles);
        // Claude's own, and an app beside it.
        if tiles == 2 {
            panel.tiles.remove(0);
            panel.tiles.push(Tile { name: "Claude".into(), face: Face::App("nothing".into()), ..panel.tiles[0].clone() });
        }
        let all = [(usage::Span::Session, 7), (usage::Span::Week, 87), (usage::Span::WeekOf("Fable".into()), 92)];
        panel.usage = Usage::showing(&all[..limits]);
        panel
    }

    #[test]
    fn limits_tiles_and_credit_have_places_of_their_own() {
        for width in [464.0, 504.0, 528.0, 760.0] {
            let area = RectF { w: width, ..AREA };
            for (count, limits) in [(1, 2), (2, 2), (3, 3), (4, 2), (14, 3), (15, 2), (21, 3)] {
                let mut hits = Vec::new();
                crate::ui::painter::shot::take("ai-limits", width as u32, 202, |p| with_limits(count, limits).draw(p, area, &mut hits));
                assert_eq!(hits.len(), count + 1, "{count} at {width}");
                assert!(hits.iter().any(|h| h.action == Action::ClaudeUsage));
                for (i, a) in hits.iter().enumerate() {
                    let r = a.rect;
                    assert!(r.x >= -0.01 && r.y >= -0.01 && r.x + r.w <= width + 0.01 && r.y + r.h <= area.h + 0.01, "{count} at {width}: {r:?}");
                    assert!(r.h >= 44.0 && r.w >= 50.0, "{count} at {width}: {r:?}");
                    for b in &hits[i + 1..] {
                        let b = b.rect;
                        assert!(r.x + r.w <= b.x + 0.01 || b.x + b.w <= r.x + 0.01 || r.y + r.h <= b.y + 0.01 || b.y + b.h <= r.y + 0.01, "{count} at {width}: {r:?} {b:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn rows_say_whether_it_is_the_web_or_an_app() {
        crate::ui::painter::shot::take("ai-rows", 528, 202, |p| {
            let st = TextStyle { size: 12.5, weight: 600, ..TextStyle::default() };
            for link in &super::super::LINKS {
                assert!(p.text_width(link.name, &st) <= SIDE_W - ROW_WORDS - 10.0, "{}", link.name);
            }
        });
    }

    #[test]
    #[ignore = "pictures to look at"]
    fn look_ai_limits() {
        for (count, limits) in [(2, 2), (3, 3), (8, 2), (14, 3), (21, 2)] {
            let name = format!("ai-limits-{count}");
            crate::ui::painter::shot::tab_as(&name, PanelId::Ai, |p, area, hits| with_limits(count, limits).draw(p, area, hits));
        }
        for (name, asking) in [("ai-limits-asking", true), ("ai-limits-nothing", false)] {
            let mut panel = with_limits(2, 0);
            panel.usage.asking = asking;
            crate::ui::painter::shot::tab_as(name, PanelId::Ai, |p, area, hits| panel.draw(p, area, hits));
        }
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_ai() {
        crate::ui::painter::shot::tab(PanelId::Ai, |p, area, hits| AiPanel::default().draw(p, area, hits));
    }
}
