//! The words read on a picture of the screen: marked with the mouse as in a
//! document, with a handle at each end, and copied.

use crate::config::Rgba;
use crate::i18n::tr;
use crate::layout::RectF;
use crate::ui::painter::{Align, Painter, TextStyle};

const DIM: Rgba = Rgba(0, 0, 0, 0x59);
const MENU: Rgba = Rgba(0x1C, 0x1C, 0x1E, 0xF5);
const WHITE: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0xFF);
const MARK_ALPHA: u8 = 0x59;
/// Sizes in DIP.
const HANDLE: f32 = 8.0;
const GRAB: f32 = 16.0;
const MENU_H: f32 = 38.0;
const GAP: f32 = 10.0;

/// A word and where it is, in px from the picture's corner.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub at: RectF,
}

/// What the menu by the marked words does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Press {
    Copy,
    All,
}

pub struct Words {
    all: Vec<Word>,
    /// Where marking began and where it is now.
    mark: Option<(usize, usize)>,
    /// While it is dragged: how far the pointer is below the words it marks.
    drag: Option<f32>,
    menu: Vec<(RectF, Press)>,
}

fn both(a: RectF, b: RectF) -> RectF {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    RectF { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
}

/// A little room around a row, to whole pixels: its edges stay sharp.
fn whole_px(r: RectF) -> RectF {
    let (x, y) = ((r.x - 2.0).floor(), (r.y - 2.0).floor());
    RectF { x, y, w: (r.x + r.w + 2.0).ceil() - x, h: (r.y + r.h + 2.0).ceil() - y }
}

fn around(words: &[Word]) -> RectF {
    words.iter().map(|w| w.at).reduce(both).unwrap_or(RectF { x: 0.0, y: 0.0, w: 0.0, h: 0.0 })
}

/// Beside each other: words are as high as their letters, "as" less than "Tag".
fn same_row(a: &RectF, b: &RectF) -> bool {
    (a.y + a.h / 2.0 - b.y - b.h / 2.0).abs() < a.h.max(b.h) / 2.0
}

/// As people read them: a column to its end before the one beside it.
fn in_order(mut lines: Vec<Vec<Word>>) -> Vec<Word> {
    lines.retain(|l| !l.is_empty());
    lines.sort_by(|a, b| around(a).y.total_cmp(&around(b).y));
    // Each column with its last line.
    let mut columns: Vec<(RectF, Vec<Word>)> = Vec::new();
    for line in lines {
        let r = around(&line);
        let follows = |last: &RectF| !same_row(last, &r) && r.y - last.y - last.h < r.h * 1.5 && r.x < last.x + last.w && last.x < r.x + r.w;
        match columns.iter_mut().rev().find(|(last, _)| follows(last)) {
            Some((last, words)) => {
                *last = r;
                words.extend(line);
            }
            None => columns.push((r, line)),
        }
    }
    columns.into_iter().flat_map(|(_, words)| words).collect()
}

impl Words {
    pub fn new(lines: Vec<Vec<Word>>) -> Words {
        Words { all: in_order(lines), mark: None, drag: None, menu: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub fn is_marked(&self) -> bool {
        self.mark.is_some()
    }

    /// The marked words in order. Within one row only what is between both
    /// ends, also when that crosses columns, as in a table.
    fn marked(&self) -> Vec<usize> {
        let Some((from, to)) = self.mark else { return Vec::new() };
        let (a, b) = (&self.all[from].at, &self.all[to].at);
        if !same_row(a, b) {
            return (from.min(to)..=from.max(to)).collect();
        }
        let ends = both(*a, *b);
        let between = |w: &RectF| same_row(w, a) && w.x >= ends.x && w.x + w.w <= ends.x + ends.w;
        let mut row: Vec<usize> = (0..self.all.len()).filter(|i| between(&self.all[*i].at)).collect();
        row.sort_by(|i, j| self.all[*i].at.x.total_cmp(&self.all[*j].at.x));
        row
    }

    /// The marked words, or all of them when none are.
    pub fn text(&self) -> String {
        let of = if self.is_marked() { self.marked() } else { (0..self.all.len()).collect() };
        let mut out = String::new();
        let mut before: Option<&RectF> = None;
        for w in of.into_iter().map(|i| &self.all[i]) {
            if let Some(b) = before {
                out.push_str(if same_row(b, &w.at) { " " } else { "\r\n" });
            }
            out.push_str(&w.text);
            before = Some(&w.at);
        }
        out
    }

    pub fn mark_all(&mut self) {
        self.mark = (!self.all.is_empty()).then(|| (0, self.all.len() - 1));
    }

    /// The word nearest to a point, and how far away it is: rather one
    /// beside it than one above or below.
    fn near(&self, x: f32, y: f32) -> Option<(usize, f32)> {
        let off = |r: &RectF| (r.x - x).max(x - r.x - r.w).max(0.0) + 3.0 * (r.y - y).max(y - r.y - r.h).max(0.0);
        self.all.iter().map(|w| off(&w.at)).enumerate().min_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// Below the first and the last marked word.
    fn handles(&self) -> Option<[(f32, f32); 2]> {
        let m = self.marked();
        let (a, b) = (&self.all[*m.first()?].at, &self.all[*m.last()?].at);
        Some([(a.x, a.y + a.h), (b.x + b.w, b.y + b.h)])
    }

    pub fn press_at(&self, x: f32, y: f32) -> Option<Press> {
        self.menu.iter().find(|(r, _)| r.contains(x, y)).map(|(_, p)| *p)
    }

    /// The button went down: at a handle, on a word, or away from all.
    pub fn down(&mut self, x: f32, y: f32, scale: f32) {
        let r = HANDLE * scale;
        let held = self.handles().and_then(|h| h.iter().position(|(hx, hy)| (hx - x).hypot(hy + r - y) <= GRAB * scale));
        if let Some(end) = held {
            let m = self.marked();
            let (first, last) = (m[0], m[m.len() - 1]);
            let (stays, moves) = if end == 0 { (last, first) } else { (first, last) };
            let w = &self.all[moves].at;
            self.mark = Some((stays, moves));
            self.drag = Some(y - w.y - w.h / 2.0);
            return;
        }
        let on = self.near(x, y).filter(|(i, off)| *off <= self.all[*i].at.h.max(GRAB * scale));
        self.mark = on.map(|(i, _)| (i, i));
        self.drag = self.mark.map(|_| 0.0);
    }

    /// Whether other words are marked now.
    pub fn moved(&mut self, x: f32, y: f32) -> bool {
        let (Some(below), Some((from, was))) = (self.drag, self.mark) else { return false };
        let to = self.near(x, y - below).map_or(was, |(i, _)| i);
        self.mark = Some((from, to));
        to != was
    }

    pub fn up(&mut self) {
        self.drag = None;
    }

    /// The words of `of` as pieces of rows.
    fn rows(&self, of: impl IntoIterator<Item = usize>) -> Vec<RectF> {
        let mut out: Vec<RectF> = Vec::new();
        for r in of.into_iter().map(|i| self.all[i].at) {
            match out.last_mut() {
                Some(last) if same_row(last, &r) && r.x >= last.x && r.x - last.x - last.w < r.h.max(last.h) * 1.5 => *last = both(*last, r),
                _ => out.push(r),
            }
        }
        out
    }

    /// Over the picture, all of it `full`: only the text stays bright. `screens` each with its scale.
    pub fn draw(&mut self, p: &mut Painter, full: RectF, screens: &[(RectF, f32)]) {
        let accent = p.theme.accent;
        p.round_rect(full, 0.0, DIM);
        for r in self.rows(0..self.all.len()) {
            p.erase(whole_px(r));
        }
        self.menu.clear();
        let marked = self.marked();
        let Some(handles) = self.handles() else { return };
        let rows = self.rows(marked);
        for r in &rows {
            p.round_rect(whole_px(*r), 0.0, Rgba(accent.0, accent.1, accent.2, MARK_ALPHA));
        }
        let (screen, scale) = screens.iter().find(|(s, _)| s.contains(rows[0].x, rows[0].y)).copied().unwrap_or((full, 1.0));
        let r = HANDLE * scale;
        for (i, (x, y)) in handles.into_iter().enumerate() {
            // A drop with its corner at the word.
            let cx = if i == 0 { x - r } else { x + r };
            p.circle(cx, y + r, r, accent);
            p.round_rect(RectF { x: cx.min(x), y, w: r, h: r }, 0.0, accent);
        }
        if self.drag.is_some() {
            return;
        }
        let st = TextStyle { size: 13.0 * scale, weight: 600, color: WHITE, align: Align::Center, ..TextStyle::default() };
        let entries = [(tr("Copy"), Press::Copy), (tr("Select all"), Press::All)];
        let widths = entries.map(|(label, _)| (p.text_width(label, &st) + 32.0 * scale).ceil());
        let size = (widths.iter().sum::<f32>(), MENU_H * scale);
        let at = menu_place(rows.into_iter().reduce(both).unwrap_or(screen), size, (GAP * scale, 2.0 * r), screen);
        p.round_rect(at, at.h / 2.0, MENU);
        let mut x = at.x;
        for (i, ((label, press), w)) in entries.into_iter().zip(widths).enumerate() {
            let cell = RectF { x, w, ..at };
            if i > 0 {
                p.round_rect(RectF { x: x.round(), y: at.y + 10.0 * scale, w: scale.round().max(1.0), h: at.h - 20.0 * scale }, 0.0, Rgba(0xFF, 0xFF, 0xFF, 0x33));
            }
            p.text(label, cell, &st);
            self.menu.push((cell, press));
            x += w;
        }
    }
}

/// The menu's place: above the marked words, below them and their handles
/// when there is no room, or else over them; never off the screen.
fn menu_place(marked: RectF, size: (f32, f32), (gap, handles): (f32, f32), screen: RectF) -> RectF {
    let (above, below) = (marked.y - gap - size.1, marked.y + marked.h + handles + gap);
    let bottom = screen.y + screen.h - gap - size.1;
    let y = if above >= screen.y + gap { above } else { below.min(bottom) };
    let x = (marked.x + (marked.w - size.0) / 2.0).min(screen.x + screen.w - gap - size.0).max(screen.x + gap);
    RectF { x: x.round(), y: y.round(), w: size.0, h: size.1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Words of ten px a letter, a row each twenty.
    fn line(x: f32, y: f32, words: &str) -> Vec<Word> {
        let mut x = x;
        let word = |w: &str| {
            let at = RectF { x, y, w: w.len() as f32 * 10.0, h: 14.0 };
            x += at.w + 10.0;
            Word { text: w.into(), at }
        };
        words.split(' ').map(word).collect()
    }

    /// Two columns, a row of each beside one of the other.
    fn columns() -> Words {
        Words::new(vec![line(0.0, 0.0, "one two"), line(300.0, 0.0, "red green"), line(0.0, 20.0, "three four"), line(300.0, 20.0, "blue")])
    }

    #[test]
    fn a_column_is_read_to_its_end() {
        assert_eq!(columns().text(), "one two\r\nthree four\r\nred green\r\nblue");
    }

    #[test]
    fn dragging_marks_from_word_to_word_either_way() {
        for (from, to) in [((45.0, 5.0), (5.0, 25.0)), ((5.0, 25.0), (45.0, 5.0))] {
            let mut w = columns();
            w.down(from.0, from.1, 1.0);
            assert!(w.moved(to.0, to.1) && !w.moved(to.0, to.1));
            assert_eq!(w.text(), "two\r\nthree");
        }
    }

    #[test]
    fn along_a_row_only_that_row_is_marked() {
        let mut w = columns();
        w.down(45.0, 5.0, 1.0);
        w.moved(305.0, 5.0);
        assert_eq!(w.text(), "two red");
    }

    #[test]
    fn a_click_marks_a_word_and_one_away_from_all_none() {
        let mut w = columns();
        w.down(45.0, 5.0, 1.0);
        w.up();
        assert!(w.is_marked() && w.text() == "two" && !w.moved(305.0, 25.0));
        w.down(200.0, 200.0, 1.0);
        assert!(!w.is_marked());
    }

    #[test]
    fn a_handle_moves_its_end_and_the_other_stays() {
        let mut w = columns();
        w.down(5.0, 5.0, 1.0);
        w.moved(45.0, 5.0);
        w.up();
        assert_eq!(w.text(), "one two");
        // The last one is below "two": as far below the next row it still marks that.
        w.down(72.0, 22.0, 1.0);
        assert_eq!(w.text(), "one two");
        w.moved(100.0, 42.0);
        assert_eq!(w.text(), "one two\r\nthree four");
    }

    #[test]
    fn the_menu_stays_on_the_screen_and_off_the_words() {
        let screen = RectF { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };
        let place = |x, y, h| menu_place(RectF { x, y, w: 40.0, h }, (200.0, 38.0), (10.0, 16.0), screen);
        assert_eq!((place(400.0, 300.0, 14.0).x, place(400.0, 300.0, 14.0).y), (320.0, 252.0));
        assert_eq!(place(0.0, 5.0, 14.0).y, 45.0);
        assert_eq!((place(0.0, 5.0, 14.0).x, place(790.0, 300.0, 14.0).x), (10.0, 590.0));
        let all = place(0.0, 0.0, 600.0);
        assert!(all.y + all.h <= 600.0);
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn look_words() {
        use crate::ui::painter::shot;
        let (w, h) = (760, 420);
        let full = RectF { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
        let page = [(40.0, 60.0, 24.0, "Recordatorio de la clase"), (40.0, 130.0, 15.0, "La reunión empieza mañana a las 10:30."), (40.0, 156.0, 15.0, "Traigan el informe y la planilla."), (430.0, 130.0, 15.0, "Aula 204, segundo piso")];
        let st = |size| TextStyle { size, color: Rgba(0x20, 0x20, 0x20, 0xFF), ..TextStyle::default() };
        for (name, from, to) in [("words-none", None, None), ("words-marked", Some((200.0, 138.0)), Some((150.0, 164.0))), ("words-dragging", Some((60.0, 138.0)), Some((180.0, 138.0)))] {
            let below = |p: &mut Painter| {
                for (x, y, size, text) in page {
                    p.text(text, RectF { x, y, w: 380.0, h: size * 1.4 }, &st(size));
                }
            };
            shot::layered(name, w, h, below, |p| {
                let line = |(x, y, size, text): (f32, f32, f32, &str)| {
                    let space = p.text_width("a a", &st(size)) - 2.0 * p.text_width("a", &st(size));
                    let mut at = x;
                    let word = |t: &str| {
                        let r = RectF { x: at, y: y + size * 0.2, w: p.text_width(t, &st(size)), h: size };
                        at += r.w + space;
                        Word { text: t.into(), at: r }
                    };
                    text.split(' ').map(word).collect()
                };
                let mut words = Words::new(page.into_iter().map(line).collect());
                if let (Some((x, y)), Some((tx, ty))) = (from, to) {
                    words.down(x, y, 1.0);
                    words.moved(tx, ty);
                    if name == "words-marked" {
                        words.up();
                    }
                }
                words.draw(p, full, &[(full, 1.0)]);
            });
        }
    }
}
