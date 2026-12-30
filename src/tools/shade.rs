//! What the screenshot picker shows: the picture of the screens stands
//! still, and the shade and the line around the bright part lie over it as
//! plain coloured pieces. A step of a drag only moves those: drawing every
//! screen again at each step is slow on large ones (#263).

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{CompositionDrawingSurface, CompositionStretch, SpriteVisual, VisualCollection};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::core::{Interface, Result};

use super::capture::Shot;
use super::words::Words;
use crate::config::{Rgba, Theme};
use crate::i18n::tr;
use crate::layout::RectF;
use crate::render::device::RenderDevice;
use crate::render::image::upload_pbgra;
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};

const SHADE: Rgba = Rgba(0, 0, 0, 0x73);
const PILL: Rgba = Rgba(0x1C, 0x1C, 0x1E, 0xE6);
const WHITE: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0xFF);
/// Sizes in DIP.
const LINE: f32 = 1.5;
const PILL_H: f32 = 32.0;
/// The switch above the hint: a half of it, and how far apart they are.
const SWITCH: (f32, f32) = (112.0, 36.0);
const SWITCH_GAP: f32 = 10.0;
const GLYPH_PICTURE: char = '\u{EF20}';
const GLYPH_WORDS: char = '\u{E8D2}';
const LABEL_H: f32 = 24.0;
/// The widest the size gets.
const LABEL_ROOM: f32 = 180.0;

/// What the hint says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hint {
    Area,
    Words,
    Reading,
    NoWords,
    NoReader,
}

impl Hint {
    fn text(self) -> &'static str {
        match self {
            Hint::Area => tr("Drag over an area, or click a window  ·  Enter takes everything  ·  Esc"),
            Hint::Words => tr("Drag over the text to copy  ·  Enter copies it all  ·  Esc"),
            Hint::Reading => tr("Reading the text…"),
            Hint::NoWords => tr("There is no text here"),
            Hint::NoReader => tr("Windows can't read text here: it needs a language with text recognition"),
        }
    }
}

/// Where a picture (first) and its words are chosen between.
pub fn switch(screen: RectF, scale: f32) -> [RectF; 2] {
    let (w, h) = ((SWITCH.0 * scale).round(), (SWITCH.1 * scale).round());
    let (x, y) = ((screen.x + screen.w / 2.0 - w).round(), (screen.y + screen.h * 0.82 - h - SWITCH_GAP * scale).round());
    [RectF { x, y, w, h }, RectF { x: x + w, y, w, h }]
}

/// What is bright, in px from the window's corner.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Look {
    pub part: RectF,
    /// The screen the pointer is on, and its scale.
    pub screen: RectF,
    pub scale: f32,
    /// Words are marked, not an area.
    pub words: bool,
    /// Nothing is dragged yet: says what can be done.
    pub hint: Option<Hint>,
}

/// A small picture with text on it.
struct Tag {
    visual: SpriteVisual,
    surface: CompositionDrawingSurface,
}

impl Tag {
    fn new(dev: &RenderDevice, w: f32, h: f32) -> Result<Tag> {
        let visual = dev.compositor.CreateSpriteVisual()?;
        let surface = dev.create_surface(w, h)?;
        let brush = dev.compositor.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        visual.SetBrush(&brush)?;
        visual.SetSize(Vector2 { x: w, y: h })?;
        Ok(Tag { visual, surface })
    }
}

pub struct Shade {
    _target: DesktopWindowTarget,
    over: VisualCollection,
    pieces: Vec<SpriteVisual>,
    full: RectF,
    size: Tag,
    /// The size as written, at which scale, and how wide that is.
    written: Option<((i32, i32), f32, f32)>,
    /// What was said last, on which screen.
    hint: Option<(Tag, RectF, Hint)>,
    /// The words over the picture, once they are read.
    words: Option<Tag>,
}

fn place(v: &SpriteVisual, r: RectF) -> Result<()> {
    v.SetOffset(Vector3 { x: r.x, y: r.y, z: 0.0 })?;
    v.SetSize(Vector2 { x: r.w, y: r.h })
}

fn style(scale: f32) -> TextStyle {
    TextStyle { size: 13.0 * scale, weight: 600, color: WHITE, align: Align::Center, ..TextStyle::default() }
}

impl Shade {
    /// `scale`: the largest of the screens'.
    pub fn new(dev: &RenderDevice, hwnd: HWND, shot: &Shot, scale: f32, text: &TextCache, theme: &Theme) -> Result<Shade> {
        let c = &dev.compositor;
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, true)? };
        let root = c.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let over = root.Children()?;

        let full = RectF { x: 0.0, y: 0.0, w: shot.at.width() as f32, h: shot.at.height() as f32 };
        let screens = Tag::new(dev, full.w, full.h)?;
        let picture = upload_pbgra(dev, full.w as u32, full.h as u32, &shot.px)?;
        // Drawn in px: the screens may differ in scale.
        draw_on(&screens.surface, &dev.dwrite, text, theme, 1.0, |p| p.scaled_image(&picture, full))?;
        over.InsertAtTop(&screens.visual)?;

        let brush = |Rgba(r, g, b, a): Rgba| c.CreateColorBrushWithColor(Color { A: a, R: r, G: g, B: b });
        let (dark, line) = (brush(SHADE)?, brush(theme.accent)?);
        let mut pieces = Vec::with_capacity(8);
        for i in 0..8 {
            let v = c.CreateSpriteVisual()?;
            v.SetBrush(if i < 4 { &dark } else { &line })?;
            over.InsertAtTop(&v)?;
            pieces.push(v);
        }
        let size = Tag::new(dev, (LABEL_ROOM * scale).ceil(), (LABEL_H * scale).ceil())?;
        over.InsertAtTop(&size.visual)?;
        Ok(Shade { _target: target, over, pieces, full, size, written: None, hint: None, words: None })
    }

    pub fn show(&mut self, look: &Look, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<()> {
        let line = (LINE * look.scale).round().max(1.0);
        for (v, r) in self.pieces.iter().zip(pieces(self.full, look.part, line)) {
            place(v, r)?;
        }
        let w = self.write_size(look, dev, text, theme)?;
        let at = label_place(look.part, (w, LABEL_H * look.scale), 8.0 * look.scale, look.screen);
        // On whole pixels: the text stays sharp.
        self.size.visual.SetOffset(Vector3 { x: at.x.round(), y: at.y.round(), z: 0.0 })?;
        self.size.visual.SetIsVisible(!look.words)?;
        if let Some(tag) = &self.words {
            tag.visual.SetIsVisible(look.words)?;
        }
        if let Some(hint) = look.hint.filter(|h| self.hint.as_ref().is_none_or(|(_, screen, said)| (*screen, *said) != (look.screen, *h))) {
            let tag = self.write_hint(hint, look, dev, text, theme)?;
            if let Some((old, ..)) = self.hint.replace((tag, look.screen, hint)) {
                self.over.Remove(&old.visual)?;
            }
        }
        match &self.hint {
            Some((tag, ..)) => tag.visual.SetIsVisible(look.hint.is_some()),
            None => Ok(()),
        }
    }

    /// Draws the words and what is marked of them; `screens` with their scales.
    pub fn show_words(&mut self, words: &mut Words, screens: &[(RectF, f32)], dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<()> {
        if self.words.is_none() {
            let tag = Tag::new(dev, self.full.w, self.full.h)?;
            // Under the hint.
            self.over.InsertAbove(&tag.visual, &self.size.visual)?;
            self.words = Some(tag);
        }
        let Some(tag) = &self.words else { return Ok(()) };
        draw_on(&tag.surface, &dev.dwrite, text, theme, 1.0, |p| words.draw(p, self.full, screens))
    }

    /// Writes the part's size, unless it stands there, and says how wide that is.
    fn write_size(&mut self, look: &Look, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<f32> {
        let (size, s) = ((look.part.w as i32, look.part.h as i32), look.scale);
        if let Some((_, _, w)) = self.written.filter(|w| (w.0, w.1) == (size, s)) {
            return Ok(w);
        }
        let mut w = 0.0;
        self.written = None;
        draw_on(&self.size.surface, &dev.dwrite, text, theme, 1.0, |p| {
            let (words, st) = (format!("{} × {}", size.0, size.1), style(s));
            w = (p.text_width(&words, &st) + 20.0 * s).min(LABEL_ROOM * s);
            pill(p, &words, RectF { x: 0.0, y: 0.0, w, h: LABEL_H * s }, &st);
        })?;
        self.written = Some((size, s, w));
        Ok(w)
    }

    fn write_hint(&self, hint: Hint, look: &Look, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<Tag> {
        let (screen, s) = (look.screen, look.scale);
        let halves = switch(screen, s);
        let top = halves[0].y;
        let tag = Tag::new(dev, screen.w, ((SWITCH.1 + SWITCH_GAP + PILL_H) * s).ceil() + 1.0)?;
        draw_on(&tag.surface, &dev.dwrite, text, theme, 1.0, |p| {
            draw_switch(p, halves.map(|r| RectF { x: r.x - screen.x, y: 0.0, ..r }), look.words, s);
            let (words, st) = (hint.text(), style(s));
            let w = p.text_width(words, &st) + 36.0 * s;
            pill(p, words, RectF { x: (screen.w - w) / 2.0, y: (SWITCH.1 + SWITCH_GAP) * s, w, h: PILL_H * s }, &st);
        })?;
        tag.visual.SetOffset(Vector3 { x: screen.x, y: top, z: 0.0 })?;
        self.over.InsertAtTop(&tag.visual)?;
        Ok(tag)
    }
}

fn draw_switch(p: &mut Painter, halves: [RectF; 2], words: bool, s: f32) {
    let all = RectF { w: halves[0].w * 2.0, ..halves[0] };
    p.round_rect(all, all.h / 2.0, PILL);
    let st = TextStyle { align: Align::Left, ..style(s) };
    for (r, (glyph, label, on)) in halves.into_iter().zip([(GLYPH_PICTURE, tr("Picture"), !words), (GLYPH_WORDS, tr("Text"), words)]) {
        if on {
            let r = r.inset(3.0 * s);
            p.round_rect(r, r.h / 2.0, Rgba(0xFF, 0xFF, 0xFF, 0x33));
        }
        let (icon, gap) = (16.0 * s, 7.0 * s);
        let w = p.text_width(label, &st).ceil().min(r.w - icon - gap - 12.0 * s);
        let x = r.x + (r.w - icon - gap - w) / 2.0;
        p.icon(glyph, RectF { x, w: icon, ..r }, 14.0 * s, WHITE);
        p.text(label, RectF { x: x + icon + gap, w: w + 1.0, ..r }, &st);
    }
}

fn pill(p: &mut Painter, words: &str, r: RectF, st: &TextStyle) {
    p.round_rect(r, r.h / 2.0, PILL);
    p.text(words, r, st);
}

/// The shade around `part` (the first four) and the line around it.
fn pieces(full: RectF, part: RectF, line: f32) -> [RectF; 8] {
    let [top, bottom, left, right] = around(full, part);
    let edge = RectF { x: part.x - line, y: part.y - line, w: part.w + 2.0 * line, h: part.h + 2.0 * line };
    let [a, b, c, d] = around(edge, part);
    [top, bottom, left, right, a, b, c, d]
}

/// What of `out` lies above, below, left and right of `part`.
fn around(out: RectF, part: RectF) -> [RectF; 4] {
    let (right, bottom) = (out.x + out.w, out.y + out.h);
    let (x0, x1) = (part.x.clamp(out.x, right), (part.x + part.w).clamp(out.x, right));
    let (y0, y1) = (part.y.clamp(out.y, bottom), (part.y + part.h).clamp(out.y, bottom));
    [
        RectF { h: y0 - out.y, ..out },
        RectF { y: y1, h: bottom - y1, ..out },
        RectF { x: out.x, y: y0, w: x0 - out.x, h: y1 - y0 },
        RectF { x: x1, y: y0, w: right - x1, h: y1 - y0 },
    ]
}

/// Where the size goes: under the part's right end, or inside it when there
/// is no room below.
fn label_place(part: RectF, size: (f32, f32), gap: f32, screen: RectF) -> RectF {
    let below = part.y + part.h + gap;
    let y = if below + size.1 <= screen.y + screen.h { below } else { part.y + part.h - gap - size.1 };
    let x = (part.x + part.w - size.0).min(screen.x + screen.w - gap - size.0).max(screen.x + gap);
    RectF { x, y: y.max(screen.y), w: size.0, h: size.1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn r(x: f32, y: f32, w: f32, h: f32) -> RectF {
        RectF { x, y, w, h }
    }

    fn over(list: &[RectF], x: f32, y: f32) -> usize {
        list.iter().filter(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h).count()
    }

    #[test]
    fn all_but_the_part_is_dark_once() {
        let full = r(0.0, 0.0, 64.0, 40.0);
        // In the middle, in a corner, everything, and a window past the edges.
        for part in [r(10.0, 8.0, 20.0, 12.0), r(0.0, 0.0, 5.0, 5.0), full, r(-8.0, -8.0, 40.0, 60.0), r(50.0, 30.0, 40.0, 40.0)] {
            let p = pieces(full, part, 2.0);
            assert!(p.iter().all(|r| r.w >= 0.0 && r.h >= 0.0), "{p:?}");
            let edge = r(part.x - 2.0, part.y - 2.0, part.w + 4.0, part.h + 4.0);
            for (x, y) in (0..40).flat_map(|y| (0..64).map(move |x| (x as f32 + 0.5, y as f32 + 0.5))) {
                let bright = over(&[part], x, y);
                assert_eq!(over(&p[..4], x, y), 1 - bright, "shade at {x}, {y} around {part:?}");
                assert_eq!(over(&p[4..], x, y), over(&[edge], x, y) - bright, "line at {x}, {y} around {part:?}");
            }
        }
    }

    #[test]
    fn the_switch_is_in_the_middle_of_its_screen() {
        let [a, b] = switch(r(1920.0, 0.0, 2560.0, 1440.0), 1.5);
        assert_eq!((a.x + a.w, b.x, a.w, a.h), (3200.0, 3200.0, 168.0, 54.0));
        assert!(b.y + b.h < 1440.0 * 0.82);
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn look_switch() {
        use crate::ui::painter::shot;
        for words in [false, true] {
            shot::take(if words { "switch-text" } else { "switch-picture" }, 640, 100, |p| {
                let halves = switch(r(0.0, 0.0, 640.0, 0.0), 1.0).map(|h| RectF { y: 8.0, ..h });
                draw_switch(p, halves, words, 1.0);
                let (hint, st) = (if words { Hint::Words } else { Hint::Area }.text(), style(1.0));
                let w = p.text_width(hint, &st) + 36.0;
                pill(p, hint, RectF { x: (640.0 - w) / 2.0, y: 54.0, w, h: PILL_H }, &st);
            });
        }
    }

    #[test]
    fn the_size_stays_on_the_screen() {
        let screen = RectF { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
        let l = label_place(RectF { x: 10.0, y: 10.0, w: 300.0, h: 200.0 }, (80.0, 24.0), 8.0, screen);
        assert_eq!((l.x, l.y), (230.0, 218.0));
        let l = label_place(screen, (80.0, 24.0), 8.0, screen);
        assert!(l.y + l.h <= 1080.0 && l.x + l.w <= 1920.0);
        let tiny = label_place(RectF { x: 0.0, y: 0.0, w: 5.0, h: 5.0 }, (80.0, 24.0), 8.0, screen);
        assert!(tiny.x >= 0.0);
    }
}
