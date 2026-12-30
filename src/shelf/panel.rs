//! The File shelf tab: what is on it, and where to drop while files are
//! dragged over the island.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_NONE};

use super::to_phone::{GLYPH_PHONE, ToPhone};
use super::{Item, News, Shelf, look, same, with, without_moved};
use crate::calendar::panel::on_accent;
use crate::clipboard::dragout::{self, DragPayload};
use crate::config::{Rgba, data_dir};
use crate::events::{AppEvent, EventSender};
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::render::image::upload_pbgra;
use crate::search::shell::show_in_folder;
use crate::tools::panel::fitted;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::{kept, log, tools};

const HEAD: f32 = 26.0;
const TILE_H: f32 = 81.0;
/// Tiles are at least this wide; they share what is left.
const TILE_MIN: f32 = 80.0;
const GAP: f32 = 6.0;
const PICTURE: f32 = 44.0;
const SWITCH_W: f32 = 112.0;
pub const RADIUS: f32 = 16.0;
/// Around a sign's glyph.
const DISC: f32 = 52.0;
/// Words keep this far from a card's edges.
const SIDE: f32 = 10.0;
const BUTTON_H: f32 = 28.0;
/// How often the tab looks whether what it says about a phone is over.
const PHONE_TICK_MS: u32 = 1000;
/// Explorer moves files after the drop.
const MOVED_AFTER: Duration = Duration::from_millis(1500);

const GLYPH_SHELF: char = '\u{E7B8}';
const GLYPH_CONVERT: char = '\u{E90F}';
const GLYPH_FILE: char = '\u{E7C3}';
const GLYPH_REMOVE: char = '\u{E711}';
const GLYPH_ALL: char = '\u{E7C2}';

#[derive(Clone, Debug, PartialEq)]
pub enum ShelfAction {
    /// Show it in its folder; held and moved, it is dragged out.
    Show(String),
    Drag(String),
    Remove(String),
    /// Held and moved, all of them are dragged out.
    All,
    DragAll,
    /// Move what is dragged out, or copy it.
    Moves(bool),
    Clear,
    /// All of them go to a phone: which one is asked then.
    ToPhone,
    /// Pick files for a phone in Windows' dialog.
    Choose,
    Pick(usize),
    StopSending,
}

/// Where files are dropped, and what for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Zone {
    Keep,
    Phone,
    Tools,
}

#[derive(Default)]
pub struct ShelfPanel {
    items: Vec<Item>,
    moves: bool,
    /// Where they are kept, once read.
    file: Option<PathBuf>,
    pictures: HashMap<String, ID2D1Bitmap1>,
    gone: HashSet<String>,
    /// Files are over the island (and can be converted).
    dragged: Option<bool>,
    /// Where the pointer is, and the tab as drawn last.
    at: (f32, f32),
    area: RectF,
    scroll: f32,
    trouble: Option<&'static str>,
    /// Files on their way to a phone.
    to_phone: Option<ToPhone>,
    /// Sending to a phone is switched off.
    no_phone: bool,
}

pub fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

/// `n` cards of the same width, side by side.
fn cards(area: RectF, n: usize) -> impl Iterator<Item = RectF> {
    let w = (area.w - GAP * (n - 1) as f32) / n as f32;
    (0..n).map(move |i| RectF { x: area.x + i as f32 * (w + GAP), w, ..area })
}

/// Where to drop to keep files, to send them to a phone and to convert them.
fn zones(area: RectF, phone: bool, convert: bool) -> Vec<(Zone, RectF)> {
    let all = [(Zone::Keep, true), (Zone::Phone, phone), (Zone::Tools, convert)];
    let wanted: Vec<Zone> = all.into_iter().filter(|(_, on)| *on).map(|(z, _)| z).collect();
    let places = cards(area, wanted.len());
    wanted.into_iter().zip(places).collect()
}

/// How wide the Copy / Move switch is: each half fits the longer word.
fn switch_w(p: &Painter) -> f32 {
    let st = TextStyle { size: 12.0, weight: 600, ..TextStyle::default() };
    let words = [tr("Copy"), tr("Move")].map(|w| p.text_width(w, &st).ceil() + 16.0);
    (2.0 * words[0].max(words[1])).max(SWITCH_W)
}

/// A glyph on a disc, a title and a line below it, in the middle of `r`. `lit`:
/// the one that counts.
pub fn sign(p: &mut Painter, r: RectF, glyph: char, lit: bool, title: &str, detail: &str) {
    let theme = p.theme.clone();
    let mid = r.y + r.h / 2.0;
    let (disc, ink) = if lit { (theme.accent, on_accent(theme.accent)) } else { (faint(theme.text, 0x1C), theme.text) };
    let place = RectF { x: r.x + (r.w - DISC) / 2.0, y: mid - 58.0, w: DISC, h: DISC };
    p.round_rect(place, DISC / 2.0, disc);
    p.icon(glyph, place, 22.0, ink);
    let words = RectF { x: r.x + SIDE, w: r.w - 2.0 * SIDE, ..r };
    let st = TextStyle { size: 13.5, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
    p.text(title, RectF { y: mid + 8.0, h: 20.0, ..words }, &st);
    p.text(detail, RectF { y: mid + 28.0, h: 17.0, ..words }, &TextStyle { size: 11.5, weight: 400, color: theme.subtext, ..st });
}

/// A pill with a word in the middle, `r.h` high and as wide as it needs, up to
/// `r.w`, with its right end or its middle where `r` has it.
pub fn pill(p: &mut Painter, r: RectF, right: bool, label: &str, a: ShelfAction, hits: &mut Vec<HitRegion>) {
    let st = TextStyle { size: 12.0, weight: 600, color: p.theme.text, align: Align::Center, ..TextStyle::default() };
    let w = (p.text_width(label, &st).ceil() + 32.0).min(r.w);
    let b = RectF { x: r.x + (r.w - w) / if right { 1.0 } else { 2.0 }, w, ..r };
    p.round_rect(b, b.h / 2.0, faint(p.theme.text, 0x24));
    p.text(label, b, &st);
    hits.push(HitRegion { rect: b, action: Action::Shelf(a), drag: false });
}

impl ShelfPanel {
    pub fn new() -> Self {
        Self::default()
    }

    fn load(&mut self, file: PathBuf) {
        if self.file.is_none() {
            Shelf { items: self.items, moves: self.moves } = kept::load(&file);
            self.file = Some(file);
        }
    }

    fn set(&mut self, items: Vec<Item>) {
        if items == self.items {
            return;
        }
        self.items = items;
        self.pictures.retain(|p, _| self.items.iter().any(|i| i.path == *p));
        self.save();
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        if let Err(e) = kept::save(file, &Shelf { items: self.items.clone(), moves: self.moves }) {
            log::debug(&format!("keeping the shelf failed: {e}"));
        }
    }

    fn look(&self, wait: Duration, tx: &EventSender) {
        if self.items.is_empty() {
            return;
        }
        let all: Vec<String> = self.items.iter().map(|i| i.path.clone()).collect();
        let bare = all.iter().filter(|p| !self.pictures.contains_key(*p)).cloned().collect();
        look(all, bare, wait, tx.clone());
    }

    /// What the pointer is over.
    fn zone(&self, convert: bool) -> Zone {
        zones(self.area, !self.no_phone, convert).into_iter().find(|(_, r)| r.contains(self.at.0, self.at.1)).map_or(Zone::Keep, |(z, _)| z)
    }

    /// Asks which phone; one sending at a time.
    fn send(&mut self, files: Vec<PathBuf>, tx: &EventSender) {
        if files.is_empty() || self.to_phone.as_ref().is_some_and(ToPhone::under_way) {
            return;
        }
        self.trouble = None;
        self.to_phone = Some(ToPhone::new(files, tx));
    }

    /// What it says about a phone goes once it has been read.
    fn forget_phone(&mut self) {
        if self.to_phone.as_ref().is_some_and(ToPhone::ended) {
            self.to_phone = None;
        }
    }

    fn take(&mut self, files: &[String]) {
        let (items, all) = with(&self.items, files);
        self.trouble = (!all).then_some(k!("The shelf is full"));
        self.gone.retain(|g| !files.contains(g));
        self.set(items);
    }

    /// Drags files out. Copied ones stay for the next place; moved ones leave
    /// the shelf.
    fn drag(&mut self, files: Vec<String>, tx: &EventSender) {
        let files: Vec<String> = files.into_iter().filter(|f| !self.gone.contains(f)).collect();
        if files.is_empty() {
            return;
        }
        self.trouble = None;
        let ours = |i: &Item| files.iter().any(|f| same(f, &i.path));
        match dragout::drag(DragPayload::Files(&files), if self.moves { dragout::MOVE } else { DROPEFFECT_COPY }) {
            // Also when Explorer moves them itself: then they are gone soon.
            Ok(Some(DROPEFFECT_NONE)) => {
                let items = self.items.iter().map(|i| Item { out: i.out || ours(i), ..i.clone() }).collect();
                self.set(items);
                self.look(MOVED_AFTER, tx);
            }
            Ok(None) => {}
            Ok(_) if !self.moves => {}
            Ok(Some(_)) => {
                let items = self.items.iter().filter(|i| !ours(i)).cloned().collect();
                self.set(items);
            }
            Err(e) => log::debug(&format!("drag out of the shelf failed: {e}")),
        }
    }

    fn draw_zones(&self, p: &mut Painter, area: RectF, convert: bool) {
        let theme = p.theme.clone();
        let over = self.zone(convert);
        for (zone, r) in zones(area, !self.no_phone, convert) {
            let (glyph, title, detail) = match zone {
                Zone::Keep => (GLYPH_SHELF, tr("Keep on the shelf"), tr("For later")),
                Zone::Phone => (GLYPH_PHONE, tr("Send to phone"), tr("With Quick Share")),
                Zone::Tools => (GLYPH_CONVERT, tr("Convert"), tr("Into another format")),
            };
            let on = zone == over;
            p.round_rect(r, RADIUS, if on { faint(theme.accent, 0x33) } else { faint(theme.text, 0x12) });
            if on {
                p.round_rect_stroke(r.inset(0.75), RADIUS - 0.75, 1.5, theme.accent);
            }
            sign(p, r, glyph, on, title, detail);
        }
    }

    /// Nothing on the shelf: where to drop, and files for a phone at a click.
    fn draw_empty(&self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let back = faint(p.theme.text, 0x12);
        let mut places = cards(area, if self.no_phone { 1 } else { 2 });
        // Side by side, both are a little higher: one has a button below.
        let foot = BUTTON_H + 14.0;
        let higher = |r: RectF| if self.no_phone { r } else { RectF { h: r.h - foot + 8.0, ..r } };
        if let Some(r) = places.next() {
            p.round_rect(r, RADIUS, back);
            sign(p, higher(r), GLYPH_SHELF, false, tr("Drop files here"), tr("And drag them out somewhere else"));
        }
        if let Some(r) = places.next() {
            p.round_rect(r, RADIUS, back);
            sign(p, higher(r), GLYPH_PHONE, true, tr("Send to phone"), tr("With Quick Share, nothing to install"));
            let place = RectF { x: r.x + SIDE, y: r.y + r.h - foot, w: r.w - 2.0 * SIDE, h: BUTTON_H };
            pill(p, place, false, tr("Choose files"), ShelfAction::Choose, hits);
        }
    }

    fn draw_head(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let st = TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() };
        let mut right = r.x + r.w;
        let mut pill = |p: &mut Painter, glyph: Option<char>, label: &str, a: ShelfAction| {
            let mid = TextStyle { size: 12.0, align: Align::Center, ..st };
            let icon = if glyph.is_some() { 20.0 } else { 0.0 };
            let tw = p.text_width(label, &mid).ceil() + 1.0;
            let b = RectF { x: right - tw - icon - 24.0, w: tw + icon + 24.0, ..r };
            p.round_rect(b, b.h / 2.0, faint(theme.text, 0x1C));
            if let Some(g) = glyph {
                p.icon(g, RectF { x: b.x + 12.0, w: 14.0, ..b }, 12.0, theme.accent);
            }
            p.text(label, RectF { x: b.x + 12.0 + icon, w: tw, ..b }, &mid);
            hits.push(HitRegion { rect: b, action: Action::Shelf(a), drag: false });
            right = b.x - GAP;
        };
        pill(p, None, tr("Clear"), ShelfAction::Clear);
        if self.items.len() > 1 {
            pill(p, Some(GLYPH_ALL), tr("Drag all"), ShelfAction::All);
        }
        if !self.no_phone {
            pill(p, Some(GLYPH_PHONE), tr("To phone"), ShelfAction::ToPhone);
        }
        self.draw_switch(p, RectF { w: right - r.x, ..r }, hits);
        right -= switch_w(p) + GAP;
        let words = trf("{} on the shelf", &[&self.items.len()]);
        p.text(self.trouble.map_or(words.as_str(), tr), RectF { x: r.x + 2.0, w: right - r.x - 4.0, ..r }, &st);
    }

    /// Copy or Move, at the right end of `r`.
    fn draw_switch(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let sw = switch_w(p);
        let whole = RectF { x: r.x + r.w - sw, w: sw, ..r };
        p.round_rect(whole, whole.h / 2.0, faint(theme.text, 0x12));
        let w = sw / 2.0;
        for (i, (label, moves)) in [(tr("Copy"), false), (tr("Move"), true)].into_iter().enumerate() {
            let half = RectF { x: whole.x + i as f32 * w, w, ..whole };
            let on = self.moves == moves;
            let (mark, radius) = (half.inset(2.0), half.h / 2.0 - 2.0);
            if on {
                p.round_rect(mark, radius, faint(theme.accent, 0x40));
            }
            // The other half lights up in the same shape.
            p.light_as(mark, radius);
            let color = if on { theme.text } else { theme.subtext };
            p.text(label, half, &TextStyle { size: 12.0, weight: 600, color, align: Align::Center, ..TextStyle::default() });
            hits.push(HitRegion { rect: half, action: Action::Shelf(ShelfAction::Moves(moves)), drag: false });
        }
    }

    fn draw_tile(&self, p: &mut Painter, r: RectF, i: &Item, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let gone = self.gone.contains(&i.path);
        p.round_rect(r, 10.0, faint(theme.text, if gone { 0x08 } else { 0x12 }));
        let place = RectF { x: r.x + (r.w - PICTURE) / 2.0, y: r.y + 9.0, w: PICTURE, h: PICTURE };
        match self.pictures.get(&i.path).filter(|_| !gone) {
            Some(b) => {
                let px = unsafe { b.GetPixelSize() };
                p.image(b, fitted((px.width, px.height), place), 4.0);
            }
            None => p.icon(GLYPH_FILE, place, 26.0, theme.subtext),
        }
        let st = TextStyle { size: 11.0, color: if gone { theme.subtext } else { theme.text }, align: Align::Center, ..TextStyle::default() };
        let words = if gone { tr("Not there now").into() } else { i.name() };
        p.text(&words, RectF { x: r.x + 6.0, y: r.y + r.h - 24.0, w: r.w - 12.0, h: 18.0 }, &st);
        hits.push(HitRegion { rect: r, action: Action::Shelf(ShelfAction::Show(i.path.clone())), drag: false });
        let x = RectF { x: r.x + r.w - 21.0, y: r.y + 1.0, w: 20.0, h: 20.0 };
        p.icon(GLYPH_REMOVE, x, 8.0, theme.subtext);
        hits.push(HitRegion { rect: x, action: Action::Shelf(ShelfAction::Remove(i.path.clone())), drag: false });
    }

    fn draw_tiles(&mut self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let across = (((r.w + GAP) / (TILE_MIN + GAP)) as usize).max(1);
        let w = (r.w + GAP) / across as f32 - GAP;
        let rows = self.items.len().div_ceil(across) as f32;
        self.scroll = self.scroll.min(rows * (TILE_H + GAP) - GAP - r.h).max(0.0);
        crate::ui::scroll::report(r, self.scroll, rows * (TILE_H + GAP) - GAP, false, TILE_H + GAP);
        p.push_clip(r);
        let mut mine = Vec::new();
        for (n, i) in self.items.iter().enumerate() {
            let (col, row) = ((n % across) as f32, (n / across) as f32);
            let t = RectF { x: r.x + col * (w + GAP), y: r.y + row * (TILE_H + GAP) - self.scroll, w, h: TILE_H };
            if t.y + t.h > r.y && t.y < r.y + r.h {
                self.draw_tile(p, t, i, &mut mine);
            }
        }
        p.pop_clip();
        // Only what can be seen can be clicked.
        hits.extend(mine.into_iter().filter_map(|h| {
            let top = h.rect.y.max(r.y);
            let low = (h.rect.y + h.rect.h).min(r.y + r.h);
            (low > top).then_some(HitRegion { rect: RectF { y: top, h: low - top, ..h.rect }, ..h })
        }));
    }
}

impl Panel for ShelfPanel {
    fn id(&self) -> PanelId {
        PanelId::Shelf
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.no_phone = !ctx.cfg.shelf.phone;
        self.load(data_dir().join("shelf.json"));
        self.look(Duration::ZERO, ctx.tx);
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.dragged = None;
        self.trouble = None;
        self.scroll = 0.0;
        // What is under way goes on, and shows when the tab is opened again.
        if !self.to_phone.as_ref().is_some_and(ToPhone::under_way) {
            self.to_phone = None;
        }
    }

    fn tick_ms(&self) -> Option<u32> {
        self.to_phone.is_some().then_some(PHONE_TICK_MS)
    }

    fn holds_open(&self) -> bool {
        self.to_phone.as_ref().is_some_and(ToPhone::holds_open)
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        self.area = area;
        if let Some(convert) = self.dragged {
            self.draw_zones(p, area, convert);
            return;
        }
        self.forget_phone();
        if let Some(t) = &self.to_phone {
            t.draw(p, area, hits);
            return;
        }
        if self.items.is_empty() {
            return self.draw_empty(p, area, hits);
        }
        self.draw_head(p, RectF { h: HEAD, ..area }, hits);
        self.draw_tiles(p, RectF { y: area.y + HEAD + 8.0, h: area.h - HEAD - 8.0, ..area }, hits);
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Shelf(a) = a else { return false };
        match a {
            ShelfAction::Show(path) => {
                if !self.gone.contains(path) {
                    show_in_folder(path);
                }
            }
            ShelfAction::Drag(path) => self.drag(vec![path.clone()], ctx.tx),
            ShelfAction::DragAll => self.drag(self.items.iter().map(|i| i.path.clone()).collect(), ctx.tx),
            ShelfAction::Remove(path) => {
                let items = self.items.iter().filter(|i| i.path != *path).cloned().collect();
                self.trouble = None;
                self.set(items);
            }
            ShelfAction::Moves(on) => {
                self.moves = *on;
                self.trouble = None;
                self.save();
            }
            ShelfAction::ToPhone => {
                let there = self.items.iter().filter(|i| !self.gone.contains(&i.path)).map(|i| PathBuf::from(&i.path)).collect();
                self.send(there, ctx.tx);
            }
            ShelfAction::Choose => tools::choose::choose(false, ctx.tx.clone()),
            ShelfAction::Pick(i) => {
                if let Some(t) = &mut self.to_phone {
                    t.pick(*i, ctx.tx);
                }
            }
            ShelfAction::StopSending => {
                if self.to_phone.as_mut().is_some_and(ToPhone::cancel) {
                    self.to_phone = None;
                }
            }
            ShelfAction::All => self.trouble = Some(k!("Hold it down and drag")),
            ShelfAction::Clear => {
                self.trouble = None;
                self.set(Vec::new());
            }
        }
        true
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        let AppEvent::Shelf(news) = e else { return false };
        match news {
            News::Over { convert, .. } => {
                self.no_phone = !ctx.cfg.shelf.phone;
                self.dragged = Some(*convert);
            }
            News::Left => return self.dragged.take().is_some(),
            News::Dropped { files, convert, .. } => {
                self.dragged = None;
                match self.zone(*convert) {
                    Zone::Keep => {}
                    Zone::Phone => {
                        self.send(files.iter().map(PathBuf::from).collect(), ctx.tx);
                        return true;
                    }
                    Zone::Tools => {
                        ctx.tx.send(AppEvent::Tool(tools::News::Files(files.clone())));
                        return true;
                    }
                }
                self.load(data_dir().join("shelf.json"));
                self.take(files);
                self.look(Duration::ZERO, ctx.tx);
            }
            News::Chosen(files) => self.send(files.iter().map(PathBuf::from).collect(), ctx.tx),
            News::Phone(news) => match &mut self.to_phone {
                Some(t) => t.on_news(news, ctx.tx),
                None => return false,
            },
            News::Looked(looked) => {
                self.gone = looked.iter().filter(|(_, there)| !there).map(|(p, _)| p.clone()).collect();
                let items = without_moved(&self.items, looked);
                self.set(items);
            }
            News::Picture { of, size, pixels } => match upload_pbgra(ctx.dev, size.0, size.1, pixels) {
                Ok(b) => {
                    self.pictures.insert(of.clone(), b);
                }
                Err(e) => log::debug(&format!("shelf picture failed: {e}")),
            },
        }
        true
    }

    fn on_hover(&mut self, x: f32, y: f32) {
        self.at = (x, y);
    }

    fn smooth_wheel(&self) -> bool {
        true
    }

    fn set_scroll(&mut self, v: f32) {
        self.scroll = v;
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        self.scroll -= delta as f32 / 120.0 * (TILE_H + GAP);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::painter::shot;

    #[test]
    fn what_is_dropped_is_there_again_next_time() {
        let file = kept::test_file("shelf");
        let mut s = ShelfPanel::new();
        s.load(file.clone());
        assert!(!s.moves, "files are only moved once that was chosen");
        s.moves = true;
        s.take(&["D:/a.txt".into(), "D:/b".into()]);
        let mut again = ShelfPanel::new();
        again.load(file.clone());
        assert_eq!(again.items, s.items);
        assert_eq!((again.items.len(), again.moves), (2, true));
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn where_it_is_dropped_says_what_for() {
        let mut s = ShelfPanel { area: RectF { x: 0.0, y: 40.0, w: 500.0, h: 200.0 }, ..ShelfPanel::default() };
        s.on_hover(450.0, 100.0);
        assert_eq!((s.zone(true), s.zone(false)), (Zone::Tools, Zone::Phone));
        s.on_hover(240.0, 100.0);
        assert_eq!((s.zone(true), s.zone(false)), (Zone::Phone, Zone::Keep));
        s.on_hover(100.0, 100.0);
        assert_eq!(s.zone(true), Zone::Keep);
        // Between two places, files are only kept.
        s.on_hover(250.0, 100.0);
        assert_eq!(s.zone(false), Zone::Keep);
        // Switched off, nothing is said about a phone.
        s.no_phone = true;
        s.on_hover(450.0, 100.0);
        assert_eq!((s.zone(true), s.zone(false)), (Zone::Tools, Zone::Keep));
    }

    #[test]
    fn places_to_drop_are_as_wide_as_each_other() {
        let area = RectF { x: 16.0, y: 40.0, w: 504.0, h: 198.0 };
        for (phone, convert, n) in [(true, true, 3), (true, false, 2), (false, true, 2), (false, false, 1)] {
            let z = zones(area, phone, convert);
            assert_eq!(z.len(), n);
            assert!(z.iter().all(|(_, r)| (r.w - z[0].1.w).abs() < 0.01));
            let last = z[n - 1].1;
            assert!((last.x + last.w - area.x - area.w).abs() < 0.01);
        }
    }

    #[test]
    fn an_empty_shelf_offers_files_for_a_phone_unless_switched_off() {
        let area = RectF { x: 0.0, y: 0.0, w: 504.0, h: 198.0 };
        for (no_phone, actions) in [(false, vec![Action::Shelf(ShelfAction::Choose)]), (true, vec![])] {
            let mut hits = Vec::new();
            shot::take("shelf-empty", 504, 198, |p| ShelfPanel { no_phone, ..ShelfPanel::default() }.draw(p, area, &mut hits));
            assert_eq!(hits.iter().map(|h| h.action.clone()).collect::<Vec<_>>(), actions);
        }
    }

    #[test]
    fn copy_and_move_light_up_in_the_shape_of_the_chosen_one() {
        let area = RectF { x: 0.0, y: 0.0, w: 500.0, h: 200.0 };
        shot::take("shelf-light", 500, 200, |p| {
            for moves in [false, true] {
                let s = ShelfPanel { moves, ..ShelfPanel::default() };
                let mut hits = Vec::new();
                p.keep_shapes();
                s.draw_switch(p, RectF { h: HEAD, ..area }, &mut hits);
                let shapes = p.take_shapes();
                for h in &hits {
                    let (x, y) = (h.rect.x + h.rect.w / 2.0, h.rect.y + h.rect.h / 2.0);
                    let light = crate::ui::hover::target(&hits, &shapes, area, x, y);
                    assert_eq!(light, Some((h.rect.inset(2.0), HEAD / 2.0 - 2.0)), "{:?}", h.action);
                }
            }
        });
    }

    fn filled(p: &mut Painter) -> ShelfPanel {
        let mut s = ShelfPanel::new();
        let names = ["Holiday photo.jpg", "Report 2026.docx", "Budget.xlsx", "Song.mp3", "Sunset.png", "Trip plan.pdf", "Project", "A very long name of a file.txt"];
        s.items = names.iter().map(|n| Item { path: format!("D:/{n}"), out: false }).collect();
        let looks = [
            (1, '\u{E8A5}', Rgba(0x2B, 0x7C, 0xD3, 0xFF)),
            (2, '\u{E80A}', Rgba(0x21, 0x8C, 0x5A, 0xFF)),
            (3, '\u{E8D6}', Rgba(0xE0, 0x5A, 0x8A, 0xFF)),
            (5, '\u{EA90}', Rgba(0xD2, 0x3B, 0x3B, 0xFF)),
            (6, '\u{E8B7}', Rgba(0xE8, 0xA8, 0x38, 0xFF)),
            (7, '\u{E8A5}', Rgba(0x6C, 0x74, 0x80, 0xFF)),
        ];
        for (i, glyph, c) in looks {
            let icon = shot::app_icon(p, 88, glyph, c);
            s.pictures.insert(s.items[i].path.clone(), icon);
        }
        for (i, kind) in [(0, 1), (4, 3)] {
            let photo = shot::landscape(p, 112, 76, kind);
            s.pictures.insert(s.items[i].path.clone(), photo);
        }
        s
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_shelf() {
        shot::tab(PanelId::Shelf, |p, area, hits| filled(p).draw(p, area, hits));
    }

    /// A file over the island, and then on the shelf.
    #[test]
    #[ignore = "for scripts/film.py"]
    fn film_shelf() {
        let mut over = ShelfPanel { dragged: Some(true), at: (150.0, 130.0), ..ShelfPanel::default() };
        shot::tab_as("film-shelf-000", PanelId::Shelf, |p, area, hits| over.draw(p, area, hits));
        shot::tab_as("film-shelf-001", PanelId::Shelf, |p, area, hits| {
            let mut s = filled(p);
            s.items.truncate(1);
            s.draw(p, area, hits);
        });
    }

    /// Sending to a phone, from the choice to the end.
    #[test]
    #[ignore = "pictures to look at"]
    fn look_to_phone() {
        for (i, t) in super::super::to_phone::tests::looks().into_iter().enumerate() {
            let mut s = ShelfPanel { to_phone: Some(t), ..ShelfPanel::default() };
            shot::tab_as(&format!("to-phone-{i}"), PanelId::Shelf, |p, area, hits| s.draw(p, area, hits));
        }
    }

    /// Its other looks: empty, and files over it, with and without a phone.
    #[test]
    #[ignore = "pictures to look at"]
    fn look_shelf() {
        for (name, dragged, at, no_phone) in [
            ("shelf-empty", None, 0.0, false),
            ("shelf-empty-no-phone", None, 0.0, true),
            ("shelf-drag", Some(true), 270.0, false),
            ("shelf-drag-keep", Some(false), 100.0, false),
            ("shelf-drag-no-phone", Some(true), 450.0, true),
        ] {
            let mut s = ShelfPanel { dragged, at: (at, 100.0), no_phone, ..ShelfPanel::default() };
            shot::tab_as(name, PanelId::Shelf, |p, area, hits| s.draw(p, area, hits));
        }
    }
}
