//! Sending files to a phone nearby with Quick Share, which Android has built
//! in: nothing to install there, and nothing goes through the internet. The
//! protocol comes from Notch (https://github.com/Leozz18/notch), under the MIT
//! license.

mod crypto;
mod proto;
pub mod quick;
pub mod radar;

use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use crate::events::{AppEvent, EventSender};
use crate::net::spawn;
use crate::shelf;
use quick::{End, Me, Qr};
use radar::{Look, Seen};

const CONNECT: Duration = Duration::from_secs(6);

/// What happened to the sending with the number `run`.
#[derive(Clone, Debug, PartialEq)]
pub struct News {
    pub run: u64,
    pub what: What,
}

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// How many bytes there are to send.
    Size(u64),
    Phone(Seen),
    Talk(quick::News),
    Over(Result<(), End>),
}

fn teller(run: u64, tx: &EventSender) -> impl Fn(What) + Send + 'static {
    let tx = tx.clone();
    move |what| tx.send(AppEvent::Shelf(shelf::News::Phone(News { run, what })))
}

/// Looks for phones until what it gives back is dropped.
pub fn look(run: u64, files: Vec<PathBuf>, tx: &EventSender) -> Sender<()> {
    let (stop, stopped) = channel::<()>();
    let (tell, seen) = (teller(run, tx), teller(run, tx));
    spawn("phones", move || {
        match quick::sendable(&files) {
            Ok(size) => tell(What::Size(size)),
            Err(e) => return tell(What::Over(Err(e))),
        }
        let Some(look) = Look::new(run, move |s| seen(What::Phone(s))) else {
            return tell(What::Over(Err(End::Lost)));
        };
        // Ends with an error, when the other end is dropped.
        let _ = stopped.recv();
        drop(look);
    });
    stop
}

/// Sends the files; anything that comes through `stop` cancels it.
pub fn send(run: u64, to: Seen, files: Vec<PathBuf>, qr: Option<Qr>, stop: Receiver<()>, tx: &EventSender) {
    let tell = teller(run, tx);
    spawn("to-phone", move || {
        let me = Me::new(&std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into()));
        let over = TcpStream::connect_timeout(&to.at, CONNECT)
            .map_err(End::from)
            .and_then(|s| quick::send(s, &me, &files, qr.as_ref(), &stop, &|n| tell(What::Talk(n))));
        if let Err(e) = over {
            crate::log::debug(&format!("to the phone: {e:?}"));
        }
        tell(What::Over(over));
    });
}
