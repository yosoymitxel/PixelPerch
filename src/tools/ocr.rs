//! Reading the words in a picture of the screen, with the reader that comes
//! with Windows (`Windows.Media.Ocr`): nothing leaves this PC. After the
//! reader in pull request #324 by th3Sisyphus.

use std::sync::Arc;

use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::core::Result;

use super::News;
use super::capture::Shot;
use super::words::Word;
use crate::events::{AppEvent, EventSender};
use crate::layout::{RectF, RectI};
use crate::net;

/// A picture twice as large, soft between the pixels: letters as small as
/// those in menus read better.
fn doubled(w: usize, h: usize, px: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(px.len() * 4);
    for y in 0..h * 2 {
        let (above, below) = (&px[y / 2 * w * 4..], &px[y.div_ceil(2).min(h - 1) * w * 4..]);
        for x in 0..w * 2 {
            let (l, r) = (x / 2 * 4, x.div_ceil(2).min(w - 1) * 4);
            out.extend((0..4).map(|c| [above[l + c], above[r + c], below[l + c], below[r + c]].iter().map(|v| u16::from(*v)).sum::<u16>().div_ceil(4) as u8));
        }
    }
    out
}

/// The lines of words in `shot`, in px from the corner of `whole`.
fn lines(engine: &OcrEngine, shot: &Shot, whole: RectI, k: usize) -> Result<Vec<Vec<Word>>> {
    let (w, h) = (shot.at.width() as usize, shot.at.height() as usize);
    let larger = (k == 2).then(|| doubled(w, h, &shot.px));
    let writer = DataWriter::new()?;
    writer.WriteBytes(larger.as_deref().unwrap_or(&shot.px))?;
    let picture = SoftwareBitmap::CreateCopyFromBuffer(&writer.DetachBuffer()?, BitmapPixelFormat::Bgra8, (w * k) as i32, (h * k) as i32)?;
    let (x, y, k) = ((shot.at.left - whole.left) as f32, (shot.at.top - whole.top) as f32, k as f32);
    let mut out = Vec::new();
    for line in engine.RecognizeAsync(&picture)?.join()?.Lines()? {
        let mut words = Vec::new();
        for word in line.Words()? {
            let r = word.BoundingRect()?;
            words.push(Word { text: word.Text()?.to_string_lossy(), at: RectF { x: x + r.X / k, y: y + r.Y / k, w: r.Width / k, h: r.Height / k } });
        }
        out.push(words);
    }
    Ok(out)
}

/// `at` in parts no longer than `most` either way.
fn parts(at: RectI, most: i32) -> Vec<RectI> {
    let cut = |from: i32, to: i32| (from..to).step_by(most.max(1) as usize).map(move |a| (a, (a + most).min(to)));
    cut(at.top, at.bottom).flat_map(|(top, bottom)| cut(at.left, at.right).map(move |(left, right)| RectI { left, top, right, bottom })).collect()
}

fn read_all(shot: &Shot, screens: &[RectI]) -> Result<Vec<Vec<Word>>> {
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()?;
    let most = OcrEngine::MaxImageDimension()? as i32;
    let mut all = Vec::new();
    for at in screens {
        let k = if at.width().max(at.height()) * 2 <= most { 2 } else { 1 };
        for part in parts(*at, most).into_iter().filter_map(|r| shot.cut(r)) {
            all.extend(lines(&engine, &part, shot.at, k)?);
        }
    }
    Ok(all)
}

/// Reads `screens` of `shot` in the background; answers with `News::Read`.
pub fn read(shot: Arc<Shot>, screens: Vec<RectI>, tx: EventSender) {
    net::spawn("ocr", move || tx.send(AppEvent::Tool(News::Read(read_all(&shot, &screens).map_err(|e| e.to_string())))));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_twice_as_large_keeps_its_pixels_and_blends_between_them() {
        let px: Vec<u8> = [0u8, 100, 200, 40].into_iter().flat_map(|v| [v, v, v, 255]).collect();
        let out = doubled(2, 2, &px);
        let firsts: Vec<u8> = out.chunks_exact(4).map(|p| p[0]).collect();
        assert_eq!(firsts, [0, 50, 100, 100, 100, 85, 70, 70, 200, 120, 40, 40, 200, 120, 40, 40]);
        assert!(out.chunks_exact(4).all(|p| p[3] == 255));
    }

    #[test]
    fn a_screen_too_large_for_the_reader_is_read_in_parts() {
        let r = |left, top, right, bottom| RectI { left, top, right, bottom };
        assert_eq!(parts(r(-10, 0, 90, 50), 100), [r(-10, 0, 90, 50)]);
        assert_eq!(parts(r(0, 0, 150, 50), 100), [r(0, 0, 100, 50), r(100, 0, 150, 50)]);
    }

    /// The first screen read as it is now. Run:
    /// cargo test live_the_screen_is_read -- --ignored --nocapture
    #[test]
    #[ignore = "reads what is on the screen"]
    fn live_the_screen_is_read() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        for l in OcrEngine::AvailableRecognizerLanguages().unwrap() {
            println!("can read: {}", l.LanguageTag().unwrap().to_string_lossy());
        }
        let shot = super::super::capture::grab(crate::monitors::enumerate()[0].rect).unwrap();
        let start = std::time::Instant::now();
        let all = read_all(&shot, &[shot.at]).unwrap();
        // How many, not which: what is on the screen stays private.
        println!("{} lines, {} words in {} ms", all.len(), all.iter().map(Vec::len).sum::<usize>(), start.elapsed().as_millis());
    }

    /// Words of ours, drawn small, light on dark and dark on light.
    #[test]
    #[ignore = "needs a language Windows can read"]
    fn drawn_words_are_read_where_they_stand() {
        use crate::config::Rgba;
        use crate::ui::painter::{TextStyle, shot};
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        for (back, ink) in [(Rgba(0x20, 0x20, 0x20, 0xFF), Rgba(0xF0, 0xF0, 0xF0, 0xFF)), (Rgba(0xFF, 0xFF, 0xFF, 0xFF), Rgba(0x10, 0x10, 0x10, 0xFF))] {
            let st = TextStyle { size: 13.0, color: ink, ..TextStyle::default() };
            let px = shot::drawn(&shot::device(), (400, 120), 1.0, (0, 0), back, |p| {
                p.text("La reunión empieza mañana a las 10:30", RectF { x: 20.0, y: 40.0, w: 360.0, h: 20.0 }, &st);
            });
            let at = RectI { left: 0, top: 0, right: 400, bottom: 120 };
            let all = read_all(&Shot { at, px }, &[at]).unwrap();
            let text: Vec<&str> = all.iter().flatten().map(|w| w.text.as_str()).collect();
            println!("{text:?}");
            let first = &all[0][0].at;
            assert!((first.x - 20.0).abs() < 4.0 && first.y > 38.0 && first.y + first.h < 62.0, "{first:?}");
            assert!(text.contains(&"empieza") && text.iter().any(|t| t.contains("30")), "{text:?}");
        }
    }
}
