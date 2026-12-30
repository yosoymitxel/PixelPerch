//! What the shelf shows while files go to a phone: the phones nearby and the
//! code to scan, then how far it is.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use super::panel::{RADIUS, ShelfAction, faint, pill, sign};
use crate::calendar::panel::on_accent;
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
const GAP: f32 = 6.0;
const PAD: f32 = 16.0;
const LINE: f32 = 20.0;
const PILL: f32 = 34.0;
const BUTTON_H: f32 = 28.0;
const SHOWN: usize = 2;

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
    /// In bytes, once counted.
    size: Option<u64>,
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

/// "640 KB", "2.4 MB", "1.3 GB".
fn size_text(bytes: u64) -> String {
    let mut n = bytes as f64 / 1024.0;
    let mut unit = "KB";
    for next in ["MB", "GB"] {
        if n >= 1000.0 {
            (n, unit) = (n / 1024.0, next);
        }
    }
    if unit == "KB" { format!("{:.0} KB", n.ceil()) } else { format!("{n:.1} {unit}") }
}

impl ToPhone {
    /// Starts looking for phones.
    pub fn new(files: Vec<PathBuf>, tx: &EventSender) -> Self {
        static RUNS: AtomicU64 = AtomicU64::new(1);
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        let halt = crate::phone::look(run, files.clone(), tx);
        let qr = Qr::new();
        let code = modules(&qr.url);
        Self { run, files, size: None, state: State::Choosing { phones: Vec::new(), qr, code, since: Instant::now() }, halt }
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
            What::Size(n) => self.size = Some(*n),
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
        let card = match &self.state {
            State::Choosing { code, .. } => {
                let plate = RectF { w: area.h.min(area.w / 2.0), ..area };
                draw_code(p, plate, code);
                RectF { x: plate.x + plate.w + GAP, w: area.w - plate.w - GAP, ..area }
            }
            _ => area,
        };
        p.round_rect(card, RADIUS, faint(theme.text, 0x12));
        match &self.state {
            State::Choosing { phones, .. } => self.draw_choice(p, card, phones, hits),
            State::Connecting(name) if name.is_empty() => sign(p, card, GLYPH_PHONE, true, tr("Connecting to the phone"), &self.title()),
            State::Connecting(name) => sign(p, card, GLYPH_PHONE, true, &trf("Connecting to {}", &[name]), &self.title()),
            State::Waiting(code) => sign(p, card, GLYPH_PHONE, true, tr("Accept it on the phone"), &trf("It shows the code {}", &[code])),
            State::Moving(percent) => {
                sign(p, card, GLYPH_PHONE, true, &trf("Sending: {}%", &[percent]), &self.title());
                let w = card.w / 2.0;
                let bar = RectF { x: card.x + (card.w - w) / 2.0, y: card.y + card.h / 2.0 + 54.0, w, h: 4.0 };
                p.progress(bar, f32::from(*percent) / 100.0, theme.accent);
            }
            State::Over { good, text, .. } => sign(p, card, if *good { GLYPH_DONE } else { GLYPH_TROUBLE }, *good, tr(text), &self.title()),
        }
        if !matches!(self.state, State::Over { .. }) {
            let place = RectF { x: card.x + card.w / 2.0, y: card.y + card.h - BUTTON_H - 12.0, w: card.w / 2.0 - PAD, h: BUTTON_H };
            pill(p, place, true, tr("Cancel"), ShelfAction::StopSending, hits);
        }
    }

    /// Beside the code: what goes, and the phones nearby or what to do.
    fn draw_choice(&self, p: &mut Painter, card: RectF, phones: &[Seen], hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let r = RectF { x: card.x + PAD, y: card.y + 12.0, w: card.w - 2.0 * PAD, h: LINE };
        let bold = TextStyle { size: 14.0, weight: 600, color: theme.text, ..TextStyle::default() };
        let small = TextStyle { size: 11.5, weight: 400, color: theme.subtext, ..bold };
        p.text(&self.title(), r, &bold);
        if let Some(n) = self.size {
            p.text(&size_text(n), RectF { y: r.y + LINE - 1.0, h: 16.0, ..r }, &small);
        }
        let mut y = r.y + 44.0;
        for (i, phone) in phones.iter().take(SHOWN).enumerate() {
            let b = RectF { y, h: PILL, ..r };
            p.round_rect(b, PILL / 2.0, faint(theme.text, 0x1C));
            p.icon(GLYPH_PHONE, RectF { x: b.x + 10.0, w: 16.0, ..b }, 15.0, theme.accent);
            let name = phone.info.name.as_deref().unwrap_or_default();
            p.text(name, RectF { x: b.x + 34.0, w: b.w - 46.0, ..b }, &TextStyle { size: 13.0, ..bold });
            hits.push(HitRegion { rect: b, action: Action::Shelf(ShelfAction::Pick(i)), drag: false });
            y += PILL + 6.0;
        }
        if !phones.is_empty() {
            return p.text(tr("Or scan the code with its camera"), RectF { y, h: 16.0, ..r }, &small);
        }
        for (i, words) in [tr("Scan the code with the camera"), tr("Accept the file on the phone")].into_iter().enumerate() {
            let line = RectF { y: y + 8.0 + 30.0 * i as f32, h: LINE, ..r };
            let dot = RectF { w: LINE, ..line };
            p.round_rect(dot, LINE / 2.0, theme.accent);
            p.text(&(i + 1).to_string(), dot, &TextStyle { size: 11.0, color: on_accent(theme.accent), align: Align::Center, ..bold });
            p.text(words, RectF { x: line.x + LINE + 8.0, w: line.w - LINE - 8.0, ..line }, &TextStyle { size: 12.5, weight: 400, ..bold });
        }
        let foot = RectF { y: card.y + card.h - 12.0 - BUTTON_H, w: r.w / 2.0 + 8.0, h: BUTTON_H, ..r };
        p.text(tr("Both on the same network"), foot, &small);
    }
}

/// Black on white and on whole pixels, or cameras take longer.
fn draw_code(p: &mut Painter, plate: RectF, code: &[Vec<bool>]) {
    let n = code.len() as f32;
    let m = (plate.w.min(plate.h) / (n + 2.0 * QUIET as f32)).floor().max(1.0);
    // Not mirrored with the rest in Hebrew: a camera may not read it then.
    p.upright(plate, |p, plate| {
        p.round_rect(plate, RADIUS, WHITE);
        let (left, top) = ((plate.x + (plate.w - n * m) / 2.0).round(), (plate.y + (plate.h - n * m) / 2.0).round());
        for (y, row) in code.iter().enumerate() {
            for (x, len) in runs(row) {
                p.round_rect(RectF { x: left + x as f32 * m, y: top + y as f32 * m, w: len as f32 * m, h: m }, 0.0, BLACK);
            }
        }
    });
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
        ToPhone { run: 7, files, size: Some(2_516_582), state: State::Choosing { phones: vec![], qr, code, since: Instant::now() }, halt: std::sync::mpsc::channel().0 }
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
    fn sizes_are_short() {
        for (bytes, words) in [(0, "0 KB"), (1, "1 KB"), (655_360, "640 KB"), (2_516_582, "2.4 MB"), (1_400_000_000, "1.3 GB")] {
            assert_eq!(size_text(bytes), words);
        }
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
