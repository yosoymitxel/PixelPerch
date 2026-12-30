//! Sends files with Quick Share, which Android has built in: the encrypted talk
//! with the phone. What comes from it is not trusted until it is checked.
//!
//! From Notch (https://github.com/Leozz18/notch), MIT, (c) 2026 Leozz18, who
//! wrote it after NearDrop's public description of the protocol. Only the
//! sending side is here; the receiving one is in the tests.

use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use super::crypto::{self, Aes, Pair, Point};
use super::proto::{Fields, Msg, base64};

const CHUNK: usize = 512 * 1024;
const MAX_FRAME: usize = 8 * 1024 * 1024;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const STEP: Duration = Duration::from_secs(15);
/// How long the phone may take to say yes.
const ANSWER: Duration = Duration::from_secs(90);
const BEAT: Duration = Duration::from_secs(8);
const PROTOCOL: &str = "AES_256_CBC-HMAC_SHA256";
const P256: u64 = 100;

/// What is going on, for whoever watches.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// The phone has to accept; both screens show the same code.
    Waiting(String),
    Progress(u8),
    /// Everything is there; the phone may take a while to hang up.
    Sent,
}

/// Why it didn't get to the end.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    Lost,
    /// The other side doesn't keep to the protocol, or someone is in between.
    Protocol(&'static str),
    Refused,
    Cancelled,
    NoSpace,
    Unsupported,
    TimedOut,
    Disk,
    /// Only folders were given.
    Folders,
}

impl End {
    /// A key for `tr`.
    pub fn text(self) -> &'static str {
        match self {
            End::Lost => k!("The connection to the phone was lost"),
            End::Protocol(_) | End::Unsupported => k!("The phone can't take this"),
            End::Refused => k!("The phone said no"),
            End::Cancelled => k!("Not sent"),
            End::NoSpace => k!("The phone is full"),
            End::TimedOut => k!("The phone didn't answer"),
            End::Disk => k!("A file can't be read"),
            End::Folders => k!("Folders can't be sent"),
        }
    }
}

type Res<T> = Result<T, End>;

impl From<std::io::Error> for End {
    fn from(_: std::io::Error) -> Self {
        End::Lost
    }
}

fn bad<T>(why: &'static str) -> Res<T> {
    Err(End::Protocol(why))
}

// ---- Who we are ----

/// Our name in the network.
#[derive(Clone)]
pub struct Me {
    pub id: String,
    pub info: Vec<u8>,
}

/// What a device says about itself.
#[derive(Debug, PartialEq, Clone, Default)]
pub struct Info {
    pub name: Option<String>,
    pub qr: Option<Vec<u8>>,
}

impl Me {
    pub fn new(name: &str) -> Self {
        let id = crypto::random::<4>().map(|b| b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789"[b as usize % 32] as char);
        let mut n = name.len().min(60);
        while !name.is_char_boundary(n) {
            n -= 1;
        }
        // Version 0, visible, a laptop (3).
        let mut info = vec![3 << 1];
        info.extend(crypto::random::<16>());
        info.push(n as u8);
        info.extend(&name.as_bytes()[..n]);
        Self { id: id.iter().collect(), info }
    }

    /// The name of the service a receiver announces.
    #[cfg(test)]
    pub fn instance(&self) -> String {
        base64(&[&[0x23], self.id.as_bytes(), &[0xFC, 0x9F, 0x5E, 0, 0]].concat())
    }
}

impl Info {
    pub fn parse(b: &[u8]) -> Option<Self> {
        let hidden = *b.first()? & 0x10 != 0;
        let mut rest = b.get(17..)?;
        let mut out = Self::default();
        if !hidden {
            let (n, r) = rest.split_first()?;
            let (name, r) = r.split_at_checked(*n as usize)?;
            out.name = Some(clean(&String::from_utf8_lossy(name))).filter(|n| !n.is_empty());
            rest = r;
        }
        while let [kind, n, r @ ..] = rest {
            let Some((v, r)) = r.split_at_checked(*n as usize) else { break };
            if *kind == 1 {
                out.qr = Some(v.to_vec());
            }
            rest = r;
        }
        Some(out)
    }
}

/// Text of others that is shown: no characters that are invisible or turn the text around.
pub fn clean(s: &str) -> String {
    let hidden = |c: &char| c.is_control() || matches!(*c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}');
    s.chars().filter(|c| !hidden(c)).take(40).collect::<String>().trim().into()
}

/// The code to scan: a phone that read it is recognised, and shows itself to nobody else.
pub struct Qr {
    pair: Pair,
    token: [u8; 16],
    name_key: [u8; 16],
    pub url: String,
}

impl Qr {
    pub fn new() -> Self {
        let pair = Pair::signing();
        let mut key = vec![0, 0, 2 + (pair.public.1[31] & 1)];
        key.extend(pair.public.0);
        Self {
            token: crypto::hkdf(&key, &[], b"advertisingContext"),
            name_key: crypto::hkdf(&key, &[], b"encryptionKey"),
            url: format!("https://quickshare.google/qrcode#key={}", base64(&key)),
            pair,
        }
    }

    /// The device's name (may be empty), if it has scanned this code.
    pub fn matches(&self, i: &Info) -> Option<String> {
        let v = i.qr.as_ref()?;
        if crypto::same(v, &self.token) {
            return Some(i.name.clone().unwrap_or_default());
        }
        let (iv, data) = v.split_at_checked(12)?;
        let name = crypto::open_gcm(&self.name_key, iv, &self.token, data)?;
        Some(clean(&String::from_utf8_lossy(&name)))
    }
}

// ---- The connection ----

struct Keys {
    seal: Aes,
    sign: [u8; 32],
    open: Aes,
    check: [u8; 32],
    sent: u64,
    got: u64,
}

struct Wire {
    s: TcpStream,
    scratch: Vec<u8>,
    buf: Vec<u8>,
    from: usize,
    keys: Option<Keys>,
    beat: Instant,
    heard: Instant,
    parts: HashMap<u64, Vec<u8>>,
}

/// A piece of the talk, checked and decrypted.
enum In {
    Bytes(u64, Vec<u8>),
    /// Its number, the place in it, the data, whether it is the last piece.
    #[cfg(test)]
    File(u64, u64, Vec<u8>, bool),
    Cancelled,
}

impl Wire {
    fn new(s: TcpStream) -> Res<Self> {
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(Duration::from_millis(100)))?;
        s.set_write_timeout(Some(STEP))?;
        let now = Instant::now();
        let (scratch, buf) = (vec![0; 128 * 1024], Vec::new());
        Ok(Self { s, scratch, buf, from: 0, keys: None, beat: now, heard: now, parts: HashMap::new() })
    }

    /// A whole message, if there is one. With `wait`, it gets a moment to come.
    fn frame(&mut self, wait: bool) -> Res<Option<Vec<u8>>> {
        loop {
            let b = &self.buf[self.from..];
            if let Some((n, rest)) = b.split_first_chunk::<4>() {
                let n = u32::from_be_bytes(*n) as usize;
                if n > if self.keys.is_some() { MAX_FRAME } else { 64 * 1024 } {
                    return bad("a message too large");
                }
                if let Some(m) = rest.get(..n) {
                    let m = m.to_vec();
                    self.from += 4 + n;
                    self.heard = Instant::now();
                    return Ok(Some(m));
                }
            }
            self.buf.drain(..std::mem::take(&mut self.from));
            if !wait {
                self.s.set_nonblocking(true)?;
            }
            let r = self.s.read(&mut self.scratch);
            if !wait {
                self.s.set_nonblocking(false)?;
            }
            match r {
                Ok(0) => return Err(End::Lost),
                Ok(n) => self.buf.extend_from_slice(&self.scratch[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Ok(None),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return Err(End::Lost),
            }
        }
    }

    /// A message of the beginning, not encrypted yet.
    fn plain(&mut self) -> Res<Vec<u8>> {
        let end = Instant::now() + STEP;
        while Instant::now() < end {
            if let Some(m) = self.frame(true)? {
                return Ok(m);
            }
        }
        Err(End::TimedOut)
    }

    fn write(&mut self, m: &[u8]) -> Res<()> {
        let mut out = Vec::with_capacity(m.len() + 4);
        out.extend((m.len() as u32).to_be_bytes());
        out.extend(m);
        Ok(self.s.write_all(&out)?)
    }

    /// Sends a message of the connection, encrypted as soon as there are keys.
    fn offline(&mut self, kind: u64, field: u32, body: Msg) -> Res<()> {
        let m = Msg::default().num(1, 1).msg(2, Msg::default().num(1, kind).msg(field, body));
        let Some(k) = &mut self.keys else { return self.write(&m.0) };
        k.sent += 1;
        let iv = crypto::random();
        let sealed = k.seal.encrypt(&iv, &Msg::default().bytes(1, &m.0).num(2, k.sent).0);
        let Some(sealed) = sealed else { return bad("encrypting") };
        let meta = Msg::default().num(1, 13).num(2, 1);
        let header = Msg::default().num(1, 1).num(2, 2).bytes(5, &iv).msg(6, meta);
        let hb = Msg::default().msg(1, header).bytes(2, &sealed);
        let sign = crypto::hmac(&k.sign, &hb.0);
        self.write(&Msg::default().msg(1, hb).bytes(2, &sign).0)
    }

    fn payload(&mut self, id: u64, kind: u64, total: u64, offset: u64, body: &[u8], last: bool) -> Res<()> {
        let header = Msg::default().num(1, id).num(2, kind).num(3, total).num(4, 0);
        let chunk = Msg::default().num(1, last as u64).num(2, offset).bytes(3, body);
        self.offline(3, 4, Msg::default().num(1, 1).msg(2, header).msg(3, chunk))
    }

    /// A message of the negotiation, in two parts as Android sends it: the data, then the end.
    fn talk(&mut self, kind: u64, field: u32, body: Msg) -> Res<()> {
        let m = Msg::default().num(1, 1).msg(2, Msg::default().num(1, kind).msg(field, body)).0;
        let (id, n) = (number(), m.len() as u64);
        self.payload(id, 1, n, 0, &m, false)?;
        self.payload(id, 1, n, n, &[], true)
    }

    fn unseal(&mut self, m: &[u8]) -> Option<Vec<u8>> {
        let k = self.keys.as_mut()?;
        let f = Fields::parse(m)?;
        let hb = f.bytes(1)?;
        if !crypto::same(&crypto::hmac(&k.check, hb), f.bytes(2)?) {
            return None;
        }
        let f = Fields::parse(hb)?;
        let clear = k.open.decrypt(f.msg(1)?.bytes(5)?, f.bytes(2)?)?;
        let f = Fields::parse(&clear)?;
        k.got += 1;
        // One that comes twice or is left out: someone meddles.
        (f.num(2)? == k.got).then(|| f.bytes(1).map(<[u8]>::to_vec))?
    }

    /// The next piece of the talk, if there is one; keeps the connection alive meanwhile.
    fn next(&mut self, wait: bool) -> Res<Option<In>> {
        if self.beat.elapsed() > BEAT {
            self.beat = Instant::now();
            self.offline(5, 6, Msg::default().num(1, 0))?;
        }
        while let Some(m) = self.frame(wait)? {
            let Some(clear) = self.unseal(&m) else { return bad("a message that isn't the phone's") };
            let Some(v1) = Fields::parse(&clear).and_then(|f| f.msg(2)) else { return bad("a message that can't be read") };
            match v1.num(1) {
                Some(5) => {
                    if v1.msg(6).and_then(|k| k.num(1)) != Some(1) {
                        self.offline(5, 6, Msg::default().num(1, 1))?;
                    }
                }
                Some(6) => {
                    let ask = v1.msg(7).is_some_and(|d| d.num(1) == Some(1));
                    if ask {
                        let _ = self.offline(6, 7, Msg::default().num(1, 1).num(2, 1));
                    }
                    return Err(End::Lost);
                }
                Some(3) => {
                    let Some(p) = v1.msg(4) else { return bad("an empty piece") };
                    let id = p.msg(2).and_then(|h| h.num(1));
                    if p.num(1) == Some(2) {
                        // 1: an error, 2: cancelled.
                        if matches!(p.msg(4).and_then(|c| c.num(1)), Some(1 | 2)) {
                            return Ok(Some(In::Cancelled));
                        }
                        continue;
                    }
                    let (Some(h), Some(c), Some(id)) = (p.msg(2), p.msg(3), id) else { continue };
                    let (offset, last) = (c.num(2).unwrap_or(0), c.num(1).unwrap_or(0) & 1 == 1);
                    let body = c.bytes(3).unwrap_or_default();
                    match h.num(2) {
                        #[cfg(test)]
                        Some(2) => return Ok(Some(In::File(id, offset, body.to_vec(), last))),
                        Some(1) => {
                            if self.parts.len() > 32 {
                                return bad("too many messages at once");
                            }
                            let part = self.parts.entry(id).or_default();
                            if offset != part.len() as u64 || part.len() + body.len() > MAX_BYTES {
                                return bad("a message out of place");
                            }
                            part.extend_from_slice(body);
                            if last {
                                return Ok(self.parts.remove(&id).map(|b| In::Bytes(id, b)));
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }

    /// Waits for one message of the negotiation.
    fn expect(&mut self, kind: u64, field: u32, limit: Duration, stop: &Receiver<()>) -> Res<Vec<u8>> {
        let end = Instant::now() + limit;
        loop {
            if stop.try_recv().is_ok() {
                self.cancel();
                return Err(End::Cancelled);
            }
            match self.next(true)? {
                Some(In::Cancelled) => return Err(End::Cancelled),
                Some(In::Bytes(_, b)) => match negotiation(&b) {
                    Some((6, _)) => return Err(End::Cancelled),
                    Some((k, v1)) if k == kind => return Ok(v1.bytes(field).unwrap_or_default().to_vec()),
                    _ => {}
                },
                _ if Instant::now() > end => return Err(End::TimedOut),
                _ => {}
            }
        }
    }

    fn cancel(&mut self) {
        let m = Msg::default().num(1, 1).msg(2, Msg::default().num(1, 6)).0;
        let id = number();
        let _ = self.payload(id, 1, m.len() as u64, 0, &m, false);
        let _ = self.payload(id, 1, m.len() as u64, m.len() as u64, &[], true);
        self.goodbye(Duration::from_secs(1));
    }

    /// Says goodbye, and closes once the other side has read everything.
    fn goodbye(&mut self, linger: Duration) {
        let _ = self.offline(6, 7, Msg::default());
        let _ = self.s.shutdown(Shutdown::Write);
        let end = Instant::now() + linger;
        while Instant::now() < end {
            match self.s.read(&mut self.scratch) {
                Ok(0) => break,
                Err(e) if !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => break,
                _ => {}
            }
        }
    }

    /// Derives the keys of both directions; gives back the secret the code is made of.
    fn derive(&mut self, secret: [u8; 32], m1: &[u8], m2: &[u8], server: bool) -> [u8; 32] {
        let dhs = crypto::sha256(&secret);
        let info = [m1, m2].concat();
        let auth: [u8; 32] = crypto::hkdf(&dhs, b"UKEY2 v1 auth", &info);
        let next: [u8; 32] = crypto::hkdf(&dhs, b"UKEY2 v1 next", &info);
        let (d2d, sm) = (crypto::sha256(b"D2D"), crypto::sha256(b"SecureMessage"));
        let side = |who: &[u8]| -> ([u8; 32], [u8; 32]) {
            let k: [u8; 32] = crypto::hkdf(&next, &d2d, who);
            (crypto::hkdf(&k, &sm, b"ENC:2"), crypto::hkdf(&k, &sm, b"SIG:1"))
        };
        let (client, srv) = (side(b"client"), side(b"server"));
        let (ours, theirs) = if server { (srv, client) } else { (client, srv) };
        self.keys = Some(Keys {
            seal: Aes::new(&ours.0),
            sign: ours.1,
            open: Aes::new(&theirs.0),
            check: theirs.1,
            sent: 0,
            got: 0,
        });
        auth
    }

    /// Both say yes to the connection; from then on everything is encrypted.
    fn agree(&mut self, derive: impl FnOnce(&mut Self) -> [u8; 32]) -> Res<[u8; 32]> {
        let system = Msg::default().num(1, 3);
        self.offline(2, 3, Msg::default().num(1, 0).num(3, 1).msg(4, system))?;
        let m = self.plain()?;
        let v1 = Fields::parse(&m).and_then(|f| f.msg(2)).filter(|v| v.num(1) == Some(2));
        let answer = v1.and_then(|v| v.msg(3));
        match answer.map(|r| (r.num(3), r.num(1))) {
            Some((Some(1), _) | (None, Some(0) | None)) => Ok(derive(self)),
            Some(_) => Err(End::Refused),
            None => bad("an answer to the connection"),
        }
    }

    /// Google's introductions: without an account in common, the answer is "can't be checked".
    fn introduce(&mut self, stop: &Receiver<()>, qr: Option<[u8; 64]>) -> Res<()> {
        let mut m = Msg::default().bytes(1, &crypto::random::<72>()).bytes(2, &crypto::random::<6>());
        if let Some(q) = qr {
            m = m.bytes(4, &q);
        }
        self.talk(3, 4, m)?;
        self.expect(3, 4, STEP, stop)?;
        self.talk(4, 5, Msg::default().num(1, 3))?;
        self.expect(4, 5, STEP, stop).map(drop)
    }
}

/// What kind of message of the negotiation it is, and what it says.
fn negotiation(b: &[u8]) -> Option<(u64, Fields<'_>)> {
    let v1 = Fields::parse(b)?.msg(2)?;
    Some((v1.num(1)?, v1))
}

fn number() -> u64 {
    u64::from_le_bytes(crypto::random()) >> 1
}

/// The four digits both screens show.
fn pin(auth: &[u8]) -> String {
    let (mut h, mut m) = (0i32, 1i32);
    for b in auth {
        h = (h + *b as i8 as i32 * m) % 9973;
        m = m * 31 % 9973;
    }
    format!("{:04}", h.abs())
}

// ---- Agreeing on keys (UKEY2) ----

fn ukey(kind: u64, m: Msg) -> Vec<u8> {
    Msg::default().num(1, kind).msg(2, m).0
}

fn unwrap_ukey(m: &[u8], kind: u64) -> Option<Fields<'_>> {
    let f = Fields::parse(m)?;
    (f.num(1)? == kind).then(|| f.msg(2))?
}

fn point_out(p: &Point) -> Msg {
    // Signed numbers: with the first bit set, a zero goes in front.
    let int = |b: &[u8; 32]| if b[0] & 0x80 != 0 { [&[0], &b[..]].concat() } else { b.to_vec() };
    Msg::default().num(1, 1).msg(2, Msg::default().bytes(1, &int(&p.0)).bytes(2, &int(&p.1)))
}

fn point_in(b: &[u8]) -> Option<Point> {
    let p = Fields::parse(b)?.msg(2)?;
    let int = |f: u32| {
        let b = p.bytes(f)?;
        let b = &b[b.iter().position(|x| *x != 0).unwrap_or(b.len())..];
        let mut out = [0; 32];
        out.get_mut(32usize.checked_sub(b.len())?..)?.copy_from_slice(b);
        Some(out)
    };
    Some((int(1)?, int(2)?))
}

fn valid_init(f: &Fields) -> bool {
    f.num(1) == Some(1) && f.bytes(2).is_some_and(|r| r.len() == 32)
}

fn start_handshake(w: &mut Wire, me: &Me) -> Res<[u8; 32]> {
    let name = Info::parse(&me.info).and_then(|i| i.name).unwrap_or_default();
    let req = Msg::default().bytes(1, me.id.as_bytes()).bytes(2, name.as_bytes()).num(5, 5).bytes(6, &me.info);
    w.offline(1, 2, req)?;
    let pair = Pair::exchange();
    let m3 = ukey(4, Msg::default().msg(1, point_out(&pair.public)));
    let promise = Msg::default().num(1, P256).bytes(2, &crypto::sha512(&m3));
    let init = Msg::default().num(1, 1).bytes(2, &crypto::random::<32>()).msg(3, promise);
    let m1 = ukey(2, init.bytes(4, PROTOCOL.as_bytes()));
    w.write(&m1)?;
    let m2 = w.plain()?;
    let init = unwrap_ukey(&m2, 3).filter(valid_init).filter(|i| i.num(3) == Some(P256));
    let peer = init.and_then(|i| point_in(i.bytes(4)?));
    let Some(secret) = peer.and_then(|p| pair.agree(&p)) else { return bad("a key") };
    w.write(&m3)?;
    w.agree(|w| w.derive(secret, &m1, &m2, false))
}

/// Tells the percentage only when it changes.
struct Meter<'a> {
    total: u64,
    done: u64,
    shown: u8,
    tell: &'a dyn Fn(News),
}

impl Meter<'_> {
    fn add(&mut self, n: u64) {
        self.done += n;
        let p = (self.done as u128 * 100 / self.total.max(1) as u128).min(100) as u8;
        if p != self.shown {
            self.shown = p;
            (self.tell)(News::Progress(p));
        }
    }
}

/// What kind of file it is for Quick Share, and its MIME type.
fn mime(file: &Path) -> (u64, &'static str) {
    let ext = file.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let mime = match &*ext {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "ogg" | "opus" => "audio/ogg",
        "pdf" => "application/pdf",
        "txt" | "md" => "text/plain",
        "csv" => "text/csv",
        "zip" => "application/zip",
        "apk" => "application/vnd.android.package-archive",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    };
    let kind = match mime.split('/').next() {
        Some("image") => 1,
        Some("video") => 2,
        _ if ext == "apk" => 3,
        Some("audio") => 4,
        _ if matches!(&*ext, "pdf" | "txt" | "md" | "csv" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx") => 5,
        _ => 0,
    };
    (kind, mime)
}


// ---- Sending ----

struct Out {
    id: u64,
    file: File,
    size: u64,
    path: PathBuf,
}

/// Opens the files, all before the phone is asked: one that is gone shows at
/// once, not half way.
pub fn sendable(files: &[PathBuf]) -> Res<u64> {
    Ok(open(files)?.iter().map(|o| o.size).sum())
}

fn open(files: &[PathBuf]) -> Res<Vec<Out>> {
    let mut out = Vec::new();
    for path in files {
        if path.is_dir() {
            continue;
        }
        let file = File::open(path).map_err(|_| End::Disk)?;
        let size = file.metadata().map_err(|_| End::Disk)?.len();
        out.push(Out { id: number(), file, size, path: path.clone() });
    }
    if out.is_empty() { Err(End::Folders) } else { Ok(out) }
}

/// Sends `files` to the phone at the other end of `s`. Anything that comes
/// through `stop` cancels it.
pub fn send(s: TcpStream, me: &Me, files: &[PathBuf], qr: Option<&Qr>, stop: &Receiver<()>, tell: &dyn Fn(News)) -> Res<()> {
    let mut open = open(files)?;
    let mut w = Wire::new(s)?;
    let auth = start_handshake(&mut w, me)?;
    tell(News::Waiting(pin(&auth)));
    w.introduce(stop, qr.and_then(|q| q.pair.sign(&auth)))?;
    let mut intro = Msg::default();
    for f in &open {
        let (kind, mime) = mime(&f.path);
        let name = f.path.file_name().unwrap_or_default().to_string_lossy();
        let m = Msg::default().bytes(1, name.as_bytes()).num(2, kind).num(3, f.id).num(4, f.size);
        intro = intro.msg(1, m.bytes(5, mime.as_bytes()).num(6, number()));
    }
    w.talk(1, 2, intro)?;
    let r = w.expect(2, 3, ANSWER, stop)?;
    match Fields::parse(&r).and_then(|r| r.num(1)) {
        Some(1) => {}
        Some(3) => return Err(End::NoSpace),
        Some(4) => return Err(End::Unsupported),
        Some(5) => return Err(End::TimedOut),
        _ => return Err(End::Refused),
    }

    let mut meter = Meter { total: open.iter().map(|f| f.size).sum(), done: 0, shown: 101, tell };
    meter.add(0);
    let mut chunk = vec![0; CHUNK];
    for f in &mut open {
        let mut at = 0;
        while at < f.size {
            let n = ((f.size - at) as usize).min(CHUNK);
            // Shorter than it was a moment ago: better stop than send it broken.
            f.file.read_exact(&mut chunk[..n]).map_err(|_| End::Disk)?;
            w.payload(f.id, 2, f.size, at, &chunk[..n], false)?;
            at += n as u64;
            meter.add(n as u64);
            if stop.try_recv().is_ok() {
                w.cancel();
                return Err(End::Cancelled);
            }
            while let Some(m) = w.next(false)? {
                if cancels(&m) {
                    return Err(End::Cancelled);
                }
            }
        }
        w.payload(f.id, 2, f.size, f.size, &[], true)?;
    }
    // The phone closes once it has saved everything; closing first would cut it off.
    let (soon, end) = (Instant::now() + Duration::from_secs(4), Instant::now() + Duration::from_secs(30));
    let mut told = false;
    while Instant::now() < end {
        if !told && Instant::now() > soon {
            told = true;
            tell(News::Sent);
        }
        match w.next(true) {
            Ok(Some(m)) if cancels(&m) => return Err(End::Cancelled),
            Ok(_) => {}
            Err(End::Lost) => break,
            Err(e) => return Err(e),
        }
    }
    w.goodbye(Duration::from_secs(1));
    Ok(())
}

/// Whether the other side calls it off.
fn cancels(m: &In) -> bool {
    match m {
        In::Cancelled => true,
        In::Bytes(_, b) => negotiation(b).is_some_and(|n| n.0 == 6),
        #[cfg(test)]
        In::File(..) => false,
    }
}

#[cfg(test)]
mod tests;
