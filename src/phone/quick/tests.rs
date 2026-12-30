//! The other side of the talk, as a phone has it, and what comes of it.

use std::cell::RefCell;
use std::net::TcpListener;
use std::sync::mpsc::{Sender, channel};

use super::*;

/// What the phone's user does.
#[derive(Clone, Copy, PartialEq)]
enum Say {
    Yes,
    No,
    /// Yes, and then the sender stops half way.
    YesThenStop,
}

fn sockets() -> (TcpStream, TcpStream) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    (a, l.accept().unwrap().0)
}

struct Got {
    name: String,
    size: u64,
    data: Vec<u8>,
    done: bool,
}

/// Takes files as Android does: (what came, who sent it, the code).
fn receive(s: TcpStream, yes: bool) -> Res<(Vec<Got>, String, String)> {
    let (_keep, stop) = channel();
    let mut w = Wire::new(s)?;
    let m = w.plain()?;
    let req = Fields::parse(&m).and_then(|f| f.msg(2)?.msg(2)).ok_or(End::Protocol("the request"))?;
    let who = req.bytes(6).and_then(Info::parse).and_then(|i| i.name).unwrap_or_default();

    let m1 = w.plain()?;
    let init = unwrap_ukey(&m1, 2).filter(valid_init).filter(|i| i.bytes(4) == Some(PROTOCOL.as_bytes()));
    let promise = init.and_then(|i| i.all(3).filter_map(Fields::parse).find(|c| c.num(1) == Some(P256))?.bytes(2).map(<[u8]>::to_vec));
    let pair = Pair::exchange();
    let m2 = ukey(3, Msg::default().num(1, 1).bytes(2, &crypto::random::<32>()).num(3, P256).bytes(4, &point_out(&pair.public).0));
    w.write(&m2)?;
    let m3 = w.plain()?;
    // The key has to be the one promised at the beginning.
    if promise != Some(crypto::sha512(&m3).to_vec()) {
        return bad("another key than promised");
    }
    let peer = unwrap_ukey(&m3, 4).and_then(|f| point_in(f.bytes(1)?));
    let secret = peer.and_then(|p| pair.agree(&p)).ok_or(End::Protocol("a key"))?;
    let auth = w.agree(|w| w.derive(secret, &m1, &m2, true))?;
    w.introduce(&stop, None)?;

    let intro = w.expect(1, 2, STEP, &stop)?;
    let mut files = HashMap::new();
    let mut order = Vec::new();
    for f in Fields::parse(&intro).unwrap().all(1).filter_map(Fields::parse) {
        let name = String::from_utf8(f.bytes(1).unwrap().to_vec()).unwrap();
        order.push(f.num(3).unwrap());
        files.insert(f.num(3).unwrap(), Got { name, size: f.num(4).unwrap(), data: vec![], done: false });
    }
    w.talk(2, 3, Msg::default().num(1, if yes { 1 } else { 2 }))?;
    while yes && files.values().any(|f| !f.done) {
        match w.next(true)? {
            Some(In::File(id, at, body, last)) => {
                let f = files.get_mut(&id).unwrap();
                assert_eq!(at, f.data.len() as u64);
                f.data.extend(body);
                f.done = last;
            }
            Some(m) if cancels(&m) => return Err(End::Cancelled),
            _ => {}
        }
    }
    w.goodbye(Duration::from_secs(1));
    Ok((order.iter().map(|id| files.remove(id).unwrap()).collect(), who, pin(&auth)))
}

type Both = (Res<()>, Vec<News>, Res<(Vec<Got>, String, String)>);

fn exchange(files: Vec<PathBuf>, say: Say) -> Both {
    let (a, b) = sockets();
    let phone = std::thread::spawn(move || receive(b, say != Say::No));
    let (halt, stop): (Sender<()>, _) = channel();
    let told = RefCell::new(Vec::new());
    let sent = send(a, &Me::new("Test PC"), &files, Some(&Qr::new()), &stop, &|n| {
        if say == Say::YesThenStop && matches!(n, News::Progress(p) if p >= 20) {
            let _ = halt.send(());
        }
        told.borrow_mut().push(n);
    });
    (sent, told.into_inner(), phone.join().unwrap())
}

/// A folder of this test's own, deleted with it.
struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("pixelperch-phone-{:x}", number()));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        std::fs::write(self.0.join(name), data).unwrap();
        self.0.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn files_arrive_as_they_were_and_both_sides_show_one_code() {
    let t = Temp::new();
    let big: Vec<u8> = (0..3_000_001u32).map(|i| (i * 7 >> 3) as u8).collect();
    let files = vec![t.file("big.bin", &big), t.file("empty.txt", b""), t.0.clone(), t.file("Año nuevo.txt", b"hi")];
    let (sent, told, got) = exchange(files, Say::Yes);
    assert_eq!(sent, Ok(()));
    let (got, who, code) = got.unwrap();
    assert_eq!(who, "Test PC");
    // The folder among them is left out.
    assert_eq!(got.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["big.bin", "empty.txt", "Año nuevo.txt"]);
    assert!(got[0].data == big && got[1].data.is_empty() && got[2].data == b"hi");
    assert!(got.iter().all(|f| f.size == f.data.len() as u64));
    assert!(code.len() == 4 && told[0] == News::Waiting(code));
    assert!(told.contains(&News::Progress(0)) && told.contains(&News::Progress(100)));
}

#[test]
fn a_phone_that_says_no_gets_nothing() {
    let t = Temp::new();
    let (sent, told, got) = exchange(vec![t.file("a.jpg", b"x")], Say::No);
    assert_eq!(sent, Err(End::Refused));
    assert!(!told.iter().any(|n| matches!(n, News::Progress(_))));
    assert!(got.unwrap().0[0].data.is_empty());
}

#[test]
fn stopped_half_way_both_sides_know() {
    let t = Temp::new();
    let (sent, _, got) = exchange(vec![t.file("a.mp4", &vec![1; 20_000_000])], Say::YesThenStop);
    assert_eq!(sent, Err(End::Cancelled));
    assert!(matches!(got.err(), Some(End::Cancelled | End::Lost)));
}

#[test]
fn what_cannot_be_sent_shows_before_the_phone_is_asked() {
    let t = Temp::new();
    assert_eq!(sendable(&[t.0.clone()]), Err(End::Folders));
    assert_eq!(sendable(&[t.0.join("gone.txt")]), Err(End::Disk));
    assert_eq!(sendable(&[t.0.clone(), t.file("a.txt", b"a")]), Ok(()));
}

/// Two ends that have their keys.
fn paired() -> (Wire, Wire) {
    let (a, b) = sockets();
    let (mut a, mut b) = (Wire::new(a).unwrap(), Wire::new(b).unwrap());
    assert_eq!(a.derive([5; 32], b"one", b"two", false), b.derive([5; 32], b"one", b"two", true));
    (a, b)
}

#[test]
fn messages_that_come_twice_or_were_changed_are_refused() {
    let (mut a, mut b) = paired();
    a.talk(1, 2, Msg::default().num(1, 1)).unwrap();
    let first = b.frame(true).unwrap().unwrap();
    assert!(b.unseal(&first).is_some());
    assert!(b.unseal(&first).is_none(), "twice");
    let (mut a, mut b) = paired();
    a.talk(1, 2, Msg::default().num(1, 1)).unwrap();
    let mut first = b.frame(true).unwrap().unwrap();
    *first.last_mut().unwrap() ^= 1;
    assert!(b.unseal(&first).is_none(), "changed");
}

#[test]
fn a_phone_is_known_by_its_name_or_by_the_code_it_scanned() {
    let me = Me::new("Test phone");
    assert_eq!(Info::parse(&me.info).unwrap().name.as_deref(), Some("Test phone"));
    assert_eq!(crate::phone::proto::unbase64(&me.instance()).unwrap().len(), 10);
    assert!(Info::parse(&[0; 5]).is_none());
    let mut tagged = me.info.clone();
    let q = Qr::new();
    tagged.extend([2, 1, 1, 1, 16]);
    tagged.extend(q.token);
    assert_eq!(q.matches(&Info::parse(&tagged).unwrap()).as_deref(), Some("Test phone"));
    assert!(Qr::new().matches(&Info::parse(&tagged).unwrap()).is_none(), "another code");
    assert_eq!(q.url.len(), 84);
    assert_eq!(clean("Mi\u{202E}\n phone"), "Mi phone");
}

#[test]
fn the_kind_of_file_is_told_by_its_ending() {
    let kind = |f: &str| mime(Path::new(f));
    assert_eq!(kind("a.JPG"), (1, "image/jpeg"));
    assert_eq!(kind("a.mkv"), (2, "video/x-matroska"));
    assert_eq!(kind("a.apk").0, 3);
    assert_eq!(kind("a.mp3").0, 4);
    assert_eq!(kind("a.docx").0, 5);
    assert_eq!(kind("a"), (0, "application/octet-stream"));
}
