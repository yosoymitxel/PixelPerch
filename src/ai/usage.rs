//! How much of the Claude plan is used up, as Claude Code itself says it: its
//! `/usage`, asked without a window. That is a command it answers on its own,
//! so it costs none of the plan. PixelPerch never sees the sign-in.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, NaiveDate};
use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};

use crate::events::{AppEvent, EventSender};
use crate::i18n::{tr, trf};
use crate::log;
use crate::taskbar::clock;

/// Where claude.ai shows the rest: Duet's credit isn't in what Claude Code says.
pub const PAGE: &str = "https://claude.ai/settings/usage";

/// Turning past the tab asks nothing.
const OPEN_FIRST: Duration = Duration::from_millis(400);
const PATIENCE: Duration = Duration::from_secs(30);
const LOOK_AGAIN: Duration = Duration::from_millis(50);
/// An answer still fresh when the tab is opened again.
const FRESH: Duration = Duration::from_secs(180);
/// Its answer is about 2 KB.
const MOST: u64 = 256 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum Span {
    Session,
    Week,
    /// The week of one model or group that has a limit of its own.
    WeekOf(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    pub span: Span,
    /// Percent used.
    pub used: u8,
    pub resets: Option<Moment>,
}

/// When it starts again, in this PC's time zone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moment {
    /// None: today.
    pub day: Option<NaiveDate>,
    /// From midnight.
    pub minute: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub enum News {
    Limits(Vec<Limit>),
    /// It didn't say: not signed in, no plan, too old, or no answer.
    Nothing,
    /// The tab was closed before it was asked.
    NotAsked,
}

impl Limit {
    pub fn name(&self) -> &str {
        match &self.span {
            Span::Session => tr("Session"),
            Span::Week => tr("Week"),
            Span::WeekOf(name) => name,
        }
    }

    /// "17:10", or "Fri 17:10" on another day.
    pub fn when(&self, today: NaiveDate) -> String {
        let Some(m) = self.resets else { return String::new() };
        let time = clock::time_of(m.minute);
        match m.day.filter(|d| *d != today) {
            Some(d) => format!("{} {time}", clock::weekday_of(d.year() as u16, d.month() as u16, d.day() as u16)),
            None => time,
        }
    }

    /// The same as a sentence.
    pub fn resets_text(&self, today: NaiveDate) -> String {
        match self.resets {
            Some(Moment { day: Some(d), .. }) if d != today => trf("Resets {}", &[&self.when(today)]),
            Some(_) => trf("Resets at {}", &[&self.when(today)]),
            None => String::new(),
        }
    }
}

/// The limits in what `/usage` prints. Its lines look like
/// `Current week (all models): 20% used · day 4 of 7 · resets Dec 12 at 9am (America/New_York)`.
pub fn limits(report: &str, today: NaiveDate) -> Vec<Limit> {
    report.lines().filter_map(|l| limit(l, today)).collect()
}

fn limit(line: &str, today: NaiveDate) -> Option<Limit> {
    let (name, rest) = line.trim().split_once(": ")?;
    let used: f32 = rest.split_once("% used")?.0.trim().parse().ok()?;
    let span = match name {
        "Current session" => Span::Session,
        "Current week (all models)" | "Current week" => Span::Week,
        _ => {
            let of = name.strip_prefix("Current week (")?.strip_suffix(')')?;
            Span::WeekOf(of.strip_suffix(" only").unwrap_or(of).to_string())
        }
    };
    // What comes between the two changes from one version to the next.
    let resets = rest.split('\u{B7}').find_map(|part| part.trim().strip_prefix("resets "));
    Some(Limit { span, used: used.clamp(0.0, 100.0).round() as u8, resets: resets.and_then(|r| moment(r, today)) })
}

/// `Dec 13, 1:40am (UTC)`, `Dec 9 at 5:10pm`, `Jan 3, 2027, 5am` or `12pm`.
fn moment(text: &str, today: NaiveDate) -> Option<Moment> {
    let text = text.split(" (").next()?.replace(" at ", ", ");
    let mut parts: Vec<&str> = text.split(',').map(str::trim).collect();
    let minute = minute(parts.pop()?)?;
    let Some(first) = parts.first() else { return Some(Moment { day: None, minute }) };
    let (month, day) = first.split_once(' ')?;
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = MONTHS.iter().position(|m| month.starts_with(m))? as u32 + 1;
    let year = parts.get(1).map_or(Some(today.year()), |y| y.parse().ok())?;
    Some(Moment { day: Some(NaiveDate::from_ymd_opt(year, month, day.parse().ok()?)?), minute })
}

/// `5:10pm`, `8am` or `17:10`, as minutes from midnight.
fn minute(text: &str) -> Option<u16> {
    let t = text.trim().to_ascii_lowercase();
    let (clock, noon) = match (t.strip_suffix("am"), t.strip_suffix("pm")) {
        (Some(c), _) => (c, Some(0)),
        (_, Some(c)) => (c, Some(12)),
        _ => (t.as_str(), None),
    };
    let (h, m) = clock.trim().split_once(':').unwrap_or((clock.trim(), "0"));
    let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
    let h = noon.map_or(h, |n| h % 12 + n);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// Claude Code on this PC: where its own installer puts it, or on the PATH.
pub fn program() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").map(|h| Path::new(&h).join(r".local\bin"));
    let npm = std::env::var_os("APPDATA").map(|a| Path::new(&a).join("npm"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let folders = home.into_iter().chain(std::env::split_paths(&path)).chain(npm).filter(|f| f.is_absolute());
    folders.flat_map(|f| [f.join("claude.exe"), f.join("claude.cmd")]).find(|p| p.is_file())
}

/// Runs `/usage` and gives back what it prints. No session is kept, and none
/// of the user's settings, hooks or servers is started for it.
fn ask(program: &Path) -> Option<String> {
    let mut child = Command::new(program)
        .args(["-p", "/usage", "--output-format", "json", "--no-session-persistence", "--strict-mcp-config", "--setting-sources="])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0 | BELOW_NORMAL_PRIORITY_CLASS.0)
        .spawn()
        .inspect_err(|e| log::debug(&format!("Claude Code didn't start: {e}")))
        .ok()?;
    let until = Instant::now() + PATIENCE;
    while child.try_wait().ok()?.is_none() {
        if Instant::now() > until {
            log::debug("Claude Code took too long to say the usage");
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(LOOK_AGAIN);
    }
    let mut out = Vec::new();
    child.stdout.take()?.take(MOST).read_to_end(&mut out).ok()?;
    result(&out)
}

/// The text in Claude Code's JSON answer.
fn result(out: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(out).ok()?;
    v.get("result")?.as_str().map(str::to_string)
}

/// What the AI tab knows, and whether it is being asked for.
#[derive(Default)]
pub struct Usage {
    program: Option<PathBuf>,
    pub limits: Vec<Limit>,
    /// When it was answered last.
    at: Option<Instant>,
    pub asking: bool,
    open: Arc<AtomicBool>,
}

impl Usage {
    /// Whether there is anything to show, now or soon.
    pub fn shows(&self) -> bool {
        self.program.is_some()
    }

    /// The tab was opened; `wanted`: with Claude among its tiles.
    pub fn open(&mut self, wanted: bool, tx: &EventSender) {
        self.open.store(true, Ordering::Relaxed);
        self.program = wanted.then(program).flatten();
        let Some(program) = self.program.clone() else { return };
        if self.asking || self.at.is_some_and(|at| at.elapsed() < FRESH) {
            return;
        }
        self.asking = true;
        let (tx, open) = (tx.clone(), self.open.clone());
        crate::net::spawn("claude-usage", move || {
            std::thread::sleep(OPEN_FIRST);
            let news = if !open.load(Ordering::Relaxed) {
                News::NotAsked
            } else {
                let found = ask(&program).map(|text| limits(&text, Local::now().date_naive())).unwrap_or_default();
                if found.is_empty() { News::Nothing } else { News::Limits(found) }
            };
            tx.send(AppEvent::ClaudeUsage(news));
        });
    }

    /// As if Claude Code had said this much is used.
    #[cfg(test)]
    pub fn showing(limits: &[(Span, u8)]) -> Usage {
        // The session starts again today, the rest on another day.
        let resets = |span: &Span| Some(Moment { day: (*span != Span::Session).then(|| NaiveDate::from_ymd_opt(2027, 1, 4)).flatten(), minute: 17 * 60 + 10 });
        let limits = limits.iter().map(|(span, used)| Limit { span: span.clone(), used: *used, resets: resets(span) }).collect();
        Usage { program: Some(PathBuf::new()), limits, ..Usage::default() }
    }

    pub fn close(&self) {
        self.open.store(false, Ordering::Relaxed);
    }

    pub fn on_news(&mut self, news: &News) {
        self.asking = false;
        match news {
            News::Limits(l) => self.limits = l.clone(),
            News::Nothing => self.limits.clear(),
            News::NotAsked => return,
        }
        self.at = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn every_limit_is_read_however_the_line_is_written() {
        let today = day(2026, 12, 30);
        let report = "You are using your subscription\n\n\
            Current session: 65% used \u{B7} 4h 50m of 5h \u{B7} resets Dec 30, 5:10pm (America/Asuncion)\n\
            Current week (all models): 20% used \u{B7} resets Jan 3, 2027, 9am (America/Asuncion)\n\
            Current week (Sonnet only): 90.6% used \u{B7} resets Dec 31 at 12am (America/Asuncion)\n\
            Current week (Fable): 0% used\n\
            What's contributing: 100% of nothing";
        let got = limits(report, today);
        let at = |y, m, d, minute| Some(Moment { day: Some(day(y, m, d)), minute });
        assert_eq!(got, [
            Limit { span: Span::Session, used: 65, resets: at(2026, 12, 30, 17 * 60 + 10) },
            Limit { span: Span::Week, used: 20, resets: at(2027, 1, 3, 9 * 60) },
            Limit { span: Span::WeekOf("Sonnet".into()), used: 91, resets: at(2026, 12, 31, 0) },
            Limit { span: Span::WeekOf("Fable".into()), used: 0, resets: None },
        ]);
    }

    #[test]
    fn what_a_pc_without_a_plan_says_has_no_limits() {
        let costs = "Estimated cost:        $0.0000\nTotal duration (API):  0s\nUsage:                 0 input, 0 output";
        assert!(limits(costs, day(2026, 12, 30)).is_empty());
        assert_eq!(result(br#"{"type":"result","result":"Current session: 1% used"}"#).as_deref(), Some("Current session: 1% used"));
        assert_eq!(result(b"not json"), None);
    }

    #[test]
    fn times_are_read_with_and_without_noon() {
        for (text, want) in [("12am", 0), ("12:05pm", 725), ("1:40am", 100), ("17:10", 1030), ("8 pm", 1200)] {
            assert_eq!(minute(text), Some(want), "{text}");
        }
        for bad in ["", "25:00", "noon", "1:75pm"] {
            assert_eq!(minute(bad), None, "{bad}");
        }
        assert_eq!(moment("12pm (America/Bogota)", day(2026, 12, 30)), Some(Moment { day: None, minute: 720 }));
        assert_eq!(moment("Feb 30, 1pm", day(2026, 12, 30)), None);
    }

    #[test]
    fn an_answer_is_kept_for_a_while_and_one_not_asked_for_changes_nothing() {
        let mut u = Usage { asking: true, ..Usage::default() };
        let l = Limit { span: Span::Week, used: 5, resets: None };
        u.on_news(&News::Limits(vec![l.clone()]));
        assert!(!u.asking && u.at.is_some());
        u.on_news(&News::NotAsked);
        assert_eq!(u.limits, [l]);
        u.on_news(&News::Nothing);
        assert!(u.limits.is_empty());
    }

    /// `cargo test live_usage -- --ignored --nocapture`
    #[test]
    #[ignore = "asks the Claude Code of this PC"]
    fn live_usage() {
        let program = program().expect("Claude Code");
        let text = ask(&program).expect("its answer");
        println!("{text}\n{:#?}", limits(&text, Local::now().date_naive()));
    }
}
