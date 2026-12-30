//! What the shelf shows while files go to a phone: the phones nearby and the
//! code to scan, then how far it is.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use super::panel::{ShelfAction, faint, sign};
use crate::config::Rgba;
use crate::events::EventSender;
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::phone::quick::{self, Qr};
use crate::phone::radar::Seen;
use crate::phone::{News, What};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

/// How long the island stays open for someone to pick a phone, and to read
/// how it went.
const CHOOSE: Duration = Duration::from_secs(120);
const READ: Duration = Duration::from_secs(5);

pub const GLYPH_PHONE: char = '\u{E8EA}';
const GLYPH_DONE: char = '\u{E73E}';
const GLYPH_TROUBLE: char = '\u{E7BA}';

const WHITE: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0xFF);
const BLACK: Rgba = Rgba(0, 0, 0, 0xFF);
/// The light around a QR code, in its modules, as the standard wants it.
const QUIET: usize = 4;
const GAP: f32 = 16.0;
const LINE: f32 = 20.0;
const PILL: f32 = 34.0;
const SHOWN: usize = 3;

enum State {
    Choosing { phones: Vec<Seen>, qr: Qr, code: Vec<Vec<bool>>, since: Instant },
    Connecting(String),
    /// The phone asks, showing this code.
    Waiting(String),
    Moving(u8),
    Over { good: bool, text: &'static str, since: Instant },
}

pub struct ToPhone {
    run: u64,
    files: Vec<PathBuf>,
    state: State,
    /// Dropped while choosing, it ends the looking; a word through it stops
    /// the sending.
    halt: Sender<()>,
}

/// The dark modules of the code for `url`, row by row.
fn modules(url: &str) -> Vec<Vec<bool>> {
    let Ok(code) = qrcodegen::QrCode::encode_text(url, qrcodegen::QrCodeEcc::Low) else { return Vec::new() };
    (0..code.size()).map(|y| (0..code.size()).map(|x| code.get_module(x, y)).collect()).collect()
}

/// The runs of dark modules in a row: (first, how many).
fn runs(row: &[bool]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (i, _) in row.iter().enumerate().filter(|(_, dark)| **dark) {
        match out.last_mut() {
            Some((from, n)) if *from + *n == i => *n += 1,
            _ => out.push((i, 1)),
        }
    }
    out
}

impl ToPhone {
    /// Starts looking for phones.
    pub fn new(files: Vec<PathBuf>, tx: &EventSender) -> Self {
        static RUNS: AtomicU64 = AtomicU64::new(1);
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        let halt = crate::phone::look(run, files.clone(), tx);
        let qr = Qr::new();
        let code = modules(&qr.url);
        Self { run, files, state: State::Choosing { phones: Vec::new(), qr, code, since: Instant::now() }, halt }
    }

    /// Not to be interrupted when the island closes.
    pub fn under_way(&self) -> bool {
        matches!(self.state, State::Connecting(_) | State::Waiting(_) | State::Moving(_))
    }

    /// The user is looking at the phone, not at the island.
    pub fn holds_open(&self) -> bool {
        !matches!(self.state, State::Moving(_)) && !self.ended()
    }

    /// Nothing more to show.
    pub fn ended(&self) -> bool {
        match &self.state {
            State::Choosing { since, .. } => since.elapsed() > CHOOSE,
            State::Over { since, .. } => since.elapsed() > READ,
            _ => false,
        }
    }

    fn start(&mut self, to: Seen, name: String, scanned: bool, tx: &EventSender) {
        let State::Choosing { qr, .. } = std::mem::replace(&mut self.state, State::Connecting(name)) else { return };
        let (halt, stop) = std::sync::mpsc::channel();
        // The old end is dropped: no more looking.
        self.halt = halt;
        crate::phone::send(self.run, to, self.files.clone(), scanned.then_some(qr), stop, tx);
    }

    /// The phone number `i` of those shown.
    pub fn pick(&mut self, i: usize, tx: &EventSender) {
        let State::Choosing { phones, .. } = &self.state else { return };
        if let Some(to) = phones.get(i).cloned() {
            let name = to.info.name.clone().unwrap_or_default();
            self.start(to, name, false, tx);
        }
    }

    /// Stops it; true when there is nothing left to wait for.
    pub fn cancel(&mut self) -> bool {
        let _ = self.halt.send(());
        !self.under_way()
    }

    pub fn on_news(&mut self, news: &News, tx: &EventSender) {
        if news.run != self.run {
            return;
        }
        match &news.what {
            What::Phone(seen) => self.seen(seen, tx),
            What::Talk(quick::News::Waiting(code)) => self.state = State::Waiting(code.clone()),
            What::Talk(quick::News::Progress(p)) => self.state = State::Moving(*p),
            What::Talk(quick::News::Sent) | What::Over(Ok(())) => self.over(true, k!("Sent to the phone")),
            What::Over(Err(e)) => self.over(false, e.text()),
        }
    }

    fn over(&mut self, good: bool, text: &'static str) {
        if !matches!(self.state, State::Over { .. }) {
            self.state = State::Over { good, text, since: Instant::now() };
        }
    }

    fn seen(&mut self, seen: &Seen, tx: &EventSender) {
        let State::Choosing { phones, qr, .. } = &mut self.state else { return };
        // Who scanned the code has chosen already.
        if let Some(name) = qr.matches(&seen.info) {
            return self.start(seen.clone(), name, true, tx);
        }
        if seen.info.name.is_some() {
            phones.retain(|p| p.id != seen.id && p.info.name != seen.info.name);
            phones.push(seen.clone());
        }
    }

    fn title(&self) -> String {
        match &*self.files {
            [one] => one.file_name().unwrap_or(one.as_os_str()).to_string_lossy().into_owned(),
            more => trf("{} files", &[&more.len()]),
        }
    }

    pub fn draw(&self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        match &self.state {
            State::Choosing { phones, code, .. } => self.draw_choice(p, area, phones, code, hits),
            State::Connecting(name) if name.is_empty() => sign(p, area, GLYPH_PHONE, theme.accent, tr("Connecting to the phone"), &self.title()),
            State::Connecting(name) => sign(p, area, GLYPH_PHONE, theme.accent, &trf("Connecting to {}", &[name]), &self.title()),
            State::Waiting(code) => sign(p, area, GLYPH_PHONE, theme.accent, tr("Accept it on the phone"), &trf("It shows the code {}", &[code])),
            State::Moving(percent) => {
                sign(p, area, GLYPH_PHONE, theme.accent, &trf("Sending: {}%", &[percent]), &self.title());
                let w = area.w / 2.0;
                let bar = RectF { x: area.x + (area.w - w) / 2.0, y: area.y + area.h / 2.0 + 42.0, w, h: 5.0 };
                p.progress(bar, f32::from(*percent) / 100.0, theme.accent);
            }
            State::Over { good, text, .. } => {
                let (glyph, color) = if *good { (GLYPH_DONE, theme.accent) } else { (GLYPH_TROUBLE, theme.subtext) };
                sign(p, area, glyph, color, tr(text), &self.title());
            }
        }
        if !matches!(self.state, State::Over { .. }) {
            let st = TextStyle { size: 12.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
            let w = p.text_width(tr("Cancel"), &st).ceil() + 24.0;
            let b = RectF { x: area.x + area.w - w, y: area.y + area.h - 26.0, w, h: 26.0 };
            p.round_rect(b, b.h / 2.0, faint(theme.text, 0x1C));
            p.text(tr("Cancel"), b, &st);
            hits.push(HitRegion { rect: b, action: Action::Shelf(ShelfAction::StopSending), drag: false });
        }
    }

    fn draw_choice(&self, p: &mut Painter, area: RectF, phones: &[Seen], code: &[Vec<bool>], hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        // Black on white and on whole pixels, or cameras take longer.
        let n = (code.len() + 2 * QUIET) as f32;
        let m = (area.h / n).floor();
        let plate = RectF { w: n * m, h: n * m, ..area };
        // Not mirrored with the rest in Hebrew: a camera may not read it then.
        p.upright(plate, |p, plate| {
            p.round_rect(plate, 10.0, WHITE);
            let from = QUIET as f32 * m;
            for (y, row) in code.iter().enumerate() {
                for (x, len) in runs(row) {
                    p.round_rect(RectF { x: plate.x + from + x as f32 * m, y: plate.y + from + y as f32 * m, w: len as f32 * m, h: m }, 0.0, BLACK);
                }
            }
        });

        let x = plate.x + plate.w + GAP;
        let side = RectF { x, w: area.x + area.w - x, h: LINE, ..area };
        let bold = TextStyle { size: 14.0, weight: 600, color: theme.text, ..TextStyle::default() };
        let small = TextStyle { size: 12.0, weight: 400, color: theme.subtext, ..bold };
        p.text(&self.title(), side, &bold);
        let mut y = side.y + LINE + 6.0;
        for (i, phone) in phones.iter().take(SHOWN).enumerate() {
            let r = RectF { y, h: PILL, ..side };
            p.round_rect(r, PILL / 2.0, faint(theme.text, 0x1C));
            p.icon(GLYPH_PHONE, RectF { x: r.x + 10.0, w: 16.0, ..r }, 15.0, theme.accent);
            let name = phone.info.name.as_deref().unwrap_or_default();
            p.text(name, RectF { x: r.x + 34.0, w: r.w - 46.0, ..r }, &TextStyle { size: 13.0, ..bold });
            hits.push(HitRegion { rect: r, action: Action::Shelf(ShelfAction::Pick(i)), drag: false });
            y += PILL + 6.0;
        }
        if phones.is_empty() {
            p.text(tr("Looking for phones nearby"), RectF { y, ..side }, &small);
            y += LINE;
        }
        p.text(tr("Or scan the code with its camera"), RectF { y, ..side }, &small);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::phone::quick::{End, Info};

    fn phone(id: &str, name: &str) -> Seen {
        Seen { id: id.into(), at: ([192, 168, 0, 9], 4000).into(), info: Info { name: Some(name.into()), qr: None } }
    }

    /// One that looks for nothing.
    fn quiet(files: &[&str]) -> ToPhone {
        let qr = Qr::new();
        let code = modules(&qr.url);
        let files = files.iter().map(PathBuf::from).collect();
        ToPhone { run: 7, files, state: State::Choosing { phones: vec![], qr, code, since: Instant::now() }, halt: std::sync::mpsc::channel().0 }
    }

    fn tell(t: &mut ToPhone, run: u64, what: What) {
        t.on_news(&News { run, what }, &crate::events::EventSender::new(Default::default()).0);
    }

    #[test]
    fn a_row_of_the_code_is_drawn_in_runs() {
        assert_eq!(runs(&[true, true, false, true, false, false, true, true, true]), [(0, 2), (3, 1), (6, 3)]);
        assert!(runs(&[false, false]).is_empty());
        // The version of the code for a link of this length, with its corner marks.
        let code = modules(&Qr::new().url);
        assert_eq!((code.len(), code[0].len()), (37, 37));
        assert!(code[0][..7].iter().all(|m| *m) && !code[0][7]);
    }

    #[test]
    fn a_phone_is_listed_once_and_news_of_another_sending_is_left_out() {
        let mut t = quiet(&["D:/a.txt"]);
        tell(&mut t, 7, What::Phone(phone("A", "Poco")));
        tell(&mut t, 7, What::Phone(phone("A", "Poco")));
        tell(&mut t, 7, What::Phone(phone("B", "Tablet")));
        tell(&mut t, 6, What::Phone(phone("C", "Old")));
        let State::Choosing { phones, .. } = &t.state else { panic!("chosen by nobody") };
        assert_eq!(phones.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["A", "B"]);
    }

    #[test]
    fn the_first_end_counts_and_the_island_may_close_while_it_moves() {
        let mut t = quiet(&["D:/a.txt", "D:/b.txt"]);
        assert!(t.holds_open() && !t.under_way());
        tell(&mut t, 7, What::Talk(quick::News::Waiting("0420".into())));
        assert!(t.holds_open() && t.under_way());
        tell(&mut t, 7, What::Talk(quick::News::Progress(40)));
        assert!(!t.holds_open() && t.under_way());
        tell(&mut t, 7, What::Talk(quick::News::Sent));
        tell(&mut t, 7, What::Over(Err(End::Lost)));
        assert!(matches!(t.state, State::Over { good: true, .. }) && !t.under_way());
    }

    /// The looks of it: choosing (nobody yet, two phones), waiting, moving, done.
    pub fn looks() -> Vec<ToPhone> {
        let mut out: Vec<ToPhone> = (0..5).map(|_| quiet(&["D:/Trip plan.pdf"])).collect();
        tell(&mut out[1], 7, What::Phone(phone("A", "POCO X7 Pro")));
        tell(&mut out[1], 7, What::Phone(phone("B", "Living room tablet")));
        tell(&mut out[2], 7, What::Talk(quick::News::Waiting("0420".into())));
        tell(&mut out[3], 7, What::Talk(quick::News::Progress(40)));
        tell(&mut out[4], 7, What::Over(Ok(())));
        out
    }
}
