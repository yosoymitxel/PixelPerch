//! Files to convert, or to send to a phone, picked in Windows' own dialog.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
use windows::core::{HSTRING, PCWSTR, Result, w};

use super::News;
use super::convert::endings;
use crate::events::{AppEvent, EventSender};
use crate::i18n::tr;
use crate::{log, shelf};

/// Every ending that can be converted: "*.png;*.jpg;…"
fn pattern() -> String {
    endings().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(";")
}

fn pick(convert: bool) -> Result<Vec<String>> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM)?;
        if convert {
            dialog.SetTitle(w!("Files to convert"))?;
            let pattern = HSTRING::from(pattern());
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("Files that can be converted"), pszSpec: PCWSTR(pattern.as_ptr()) }])?;
        } else {
            dialog.SetTitle(&HSTRING::from(tr("Send to phone")))?;
        }
        // Fails too when it is closed without a choice.
        dialog.Show(None)?;
        let items = dialog.GetResults()?;
        let path = |i| -> Result<String> {
            let p = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            Ok(s)
        };
        (0..items.GetCount()?).map(path).collect()
    }
}

/// Shows Windows' dialog (on a thread of its own: the island goes on) for
/// files to convert, or for any to send to a phone.
pub fn choose(convert: bool, tx: EventSender) {
    static UP: AtomicBool = AtomicBool::new(false);
    if UP.swap(true, Ordering::Relaxed) {
        return;
    }
    let spawned = std::thread::Builder::new().name("choose-file".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        if let Ok(files) = pick(convert) {
            tx.send(if convert { AppEvent::Tool(News::Files(files)) } else { AppEvent::Shelf(shelf::News::Chosen(files)) });
        }
        UP.store(false, Ordering::Relaxed);
    });
    if let Err(e) = spawned {
        UP.store(false, Ordering::Relaxed);
        log::debug(&format!("file dialog thread failed: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::convert::kind_of;

    #[test]
    fn the_dialog_lists_what_can_be_converted() {
        let p = pattern();
        assert!(p.starts_with("*.png;") && p.contains(";*.mp3;") && p.ends_with("*.pdf"));
        assert!(p.split(';').all(|e| kind_of(&e.replace('*', "a")).is_some()));
    }
}
