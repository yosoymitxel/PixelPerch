//! Finds the phones nearby that take files: Windows' own DNS service looks for
//! them in the network, and a Bluetooth signal, where the PC has Bluetooth,
//! asks them to show themselves.
//!
//! From Notch (https://github.com/Leozz18/notch), MIT, (c) 2026 Leozz18.

use std::ffi::c_void;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Mutex;

use windows::Devices::Bluetooth::Advertisement::{BluetoothLEAdvertisementDataSection, BluetoothLEAdvertisementPublisher};
use windows::Storage::Streams::DataWriter;
use windows::Win32::NetworkManagement::Dns::{
    DNS_QUERY_REQUEST_VERSION1, DNS_RECORDW, DNS_SERVICE_BROWSE_REQUEST, DNS_SERVICE_BROWSE_REQUEST_0, DNS_SERVICE_CANCEL,
    DNS_SERVICE_INSTANCE, DNS_SERVICE_RESOLVE_REQUEST, DNS_TYPE_PTR, DnsFree, DnsFreeRecordList, DnsServiceBrowse,
    DnsServiceBrowseCancel, DnsServiceFreeInstance, DnsServiceResolve,
};
use windows::core::{PCWSTR, PWSTR, Result, w};

use super::crypto;
use super::proto::unbase64;
use super::quick::Info;

const TYPE: PCWSTR = w!("_FC9F5ED42C8A._tcp.local");
/// What the DNS service answers when it has begun.
const PENDING: i32 = 9506;
/// Someone who floods the network with names is not followed further.
const MOST: usize = 256;

/// A device that takes files.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub id: String,
    pub at: SocketAddr,
    pub info: Info,
}

struct Looking {
    run: u64,
    tell: Box<dyn Fn(Seen) + Send>,
    names: usize,
}

/// Who looks now. Windows answers on threads of its own, also after the end.
static LOOKING: Mutex<Option<Looking>> = Mutex::new(None);

unsafe extern "system" fn found(_: u32, _: *const c_void, records: *const DNS_RECORDW) {
    // SAFETY: Windows gives a list of records, ours to free.
    unsafe {
        let mut r = records;
        while !r.is_null() {
            if (*r).wType == DNS_TYPE_PTR.0 {
                resolve((*r).Data.PTR.pNameHost);
            }
            r = (*r).pNext;
        }
        if !records.is_null() {
            DnsFree(Some(records.cast()), DnsFreeRecordList);
        }
    }
}

/// Asks for the address behind a name.
unsafe fn resolve(name: PWSTR) {
    // SAFETY: `name` is a string of the record; what Windows reads until it
    // answers is never freed (a few bytes, at most `MOST` times a look).
    unsafe {
        let Ok(name) = name.to_string() else { return };
        {
            let Ok(mut looking) = LOOKING.lock() else { return };
            let Some(l) = looking.as_mut().filter(|l| l.names < MOST) else { return };
            l.names += 1;
        }
        let name: &'static mut [u16] = name.encode_utf16().chain([0]).collect::<Vec<_>>().leak();
        let ask = DNS_SERVICE_RESOLVE_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            QueryName: PWSTR(name.as_mut_ptr()),
            pResolveCompletionCallback: Some(resolved),
            ..Default::default()
        };
        DnsServiceResolve(&ask, Box::leak(Box::new(DNS_SERVICE_CANCEL::default())));
    }
}

unsafe extern "system" fn resolved(status: u32, _: *const c_void, i: *const DNS_SERVICE_INSTANCE) {
    if i.is_null() {
        return;
    }
    // SAFETY: a valid instance, ours to free.
    let seen = unsafe {
        let seen = (status == 0).then(|| read(&*i)).flatten();
        DnsServiceFreeInstance(i);
        seen
    };
    if let (Some(seen), Ok(looking)) = (seen, LOOKING.lock())
        && let Some(l) = looking.as_ref()
    {
        (l.tell)(seen);
    }
}

unsafe fn read(i: &DNS_SERVICE_INSTANCE) -> Option<Seen> {
    // SAFETY: the pointers of an instance Windows made, as many properties as it says.
    unsafe {
        let id = i.pszInstanceName.to_string().ok()?.split('.').next()?.to_string();
        let ip = Ipv4Addr::from(i.ip4Address.as_ref()?.to_ne_bytes());
        let n = (0..i.dwPropertyCount as usize)
            .find(|k| (*i.keys.add(*k)).to_string().is_ok_and(|k| k == "n"))
            .map(|k| *i.values.add(k))
            .filter(|v| !v.is_null())?;
        let info = Info::parse(&unbase64(&n.to_string().ok()?)?)?;
        Some(Seen { id, at: SocketAddrV4::new(ip, i.wPort).into(), info })
    }
}

/// Looks for phones as long as it lives.
pub struct Look {
    run: u64,
    cancel: Box<DNS_SERVICE_CANCEL>,
    beacon: Option<BluetoothLEAdvertisementPublisher>,
}

/// The Bluetooth signal that tells phones nearby to show themselves.
fn beacon() -> Result<BluetoothLEAdvertisementPublisher> {
    let data = DataWriter::new()?;
    data.WriteBytes(&[0x2C, 0xFE, 0xFC, 0x12, 0x8E, 0x01, 0x42, 0, 0, 0, 0, 0, 0, 0, 0, 0])?;
    data.WriteBytes(&crypto::random::<10>())?;
    let publisher = BluetoothLEAdvertisementPublisher::new()?;
    let section = BluetoothLEAdvertisementDataSection::Create(0x16, &data.DetachBuffer()?)?;
    publisher.Advertisement()?.DataSections()?.Append(&section)?;
    publisher.Start()?;
    Ok(publisher)
}

impl Look {
    /// `run` tells one look from the next: they may overlap for a moment.
    pub fn new(run: u64, tell: impl Fn(Seen) + Send + 'static) -> Option<Self> {
        *LOOKING.lock().ok()? = Some(Looking { run, tell: Box::new(tell), names: 0 });
        let mut cancel = Box::new(DNS_SERVICE_CANCEL::default());
        let ask = DNS_SERVICE_BROWSE_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            InterfaceIndex: 0,
            QueryName: TYPE,
            Anonymous: DNS_SERVICE_BROWSE_REQUEST_0 { pBrowseCallback: Some(found) },
            pQueryContext: std::ptr::null_mut(),
        };
        // SAFETY: `cancel` stays where it is until the browsing is cancelled.
        let began = unsafe { DnsServiceBrowse(&ask, &mut *cancel) } == PENDING;
        // Without Bluetooth there is still the code to scan.
        began.then(|| Self { run, cancel, beacon: beacon().ok() })
    }
}

impl Drop for Look {
    fn drop(&mut self) {
        if let Ok(mut looking) = LOOKING.lock()
            && looking.as_ref().is_some_and(|l| l.run == self.run)
        {
            *looking = None;
        }
        unsafe { DnsServiceBrowseCancel(&*self.cancel) };
        if let Some(b) = self.beacon.take() {
            let _ = b.Stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which phones there are, and whether this PC can signal by Bluetooth:
    /// `cargo test live_phones -- --ignored --nocapture`.
    #[test]
    #[ignore = "looks in the real network"]
    fn live_phones() {
        let look = Look::new(1, |s| println!("{}: {:?}", s.at, s.info.name)).expect("Windows' DNS service");
        std::thread::sleep(std::time::Duration::from_secs(8));
        println!("Bluetooth: {:?}", look.beacon.as_ref().map(|b| b.Status()));
    }
}
