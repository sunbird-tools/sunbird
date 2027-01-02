use std::{
   cell::Cell,
   sync::Mutex,
   time::{
      Duration,
      Instant,
   },
};

use phoenix_runtime::fetch::{
   FetchError,
   Request,
   Response,
};

use super::{
   localized,
   preparing_in_turkish,
   preparing_text,
};
use crate::{
   notices::clip_notice,
   user_panel::{
      self,
      Panel,
      Progress,
   },
};

const ID: u64 = u64::MAX - 193;
const MARKER: &[u8] =
   b"\x00\x00\x00\x18uuid\xA1\xC8\x52\x99\x33\x46\x4D\xB8\x88\xF0\x83\xF5\x7A\x75\xA5\xEF";
const CLIP_TAIL_LEN: usize = 16;
static PREPARED: Mutex<Option<Prepared>> = Mutex::new(None);

struct Prepared {
   len:     usize,
   tail:    [u8; CLIP_TAIL_LEN],
   turkish: bool,
}

impl Prepared {
   fn matches(&self, body: &[u8]) -> bool {
      body
         .strip_suffix(MARKER)
         .is_some_and(|body| body.len() == self.len && body.ends_with(&self.tail))
   }
}

#[derive(Clone, Copy)]
struct Upload {
   start:   Instant,
   last:    Instant,
   sent:    usize,
   turkish: bool,
}

thread_local! {
   static ACTIVE: Cell<Option<Upload>> = const { Cell::new(None) };
}

pub(super) fn remember_language(body: &[u8], turkish: bool) {
   let body = body.strip_suffix(MARKER).unwrap_or(body);
   if let Ok(mut prepared) = PREPARED.lock() {
      *prepared = body.last_chunk().map(|&tail| {
         Prepared {
            len: body.len(),
            tail,
            turkish,
         }
      });
   }
}

fn upload_language(body: &[u8]) -> Option<bool> {
   // Keep the language tied to the prepared clip across the confirmation
   // dialog.
   if let Ok(mut prepared) = PREPARED.lock()
      && prepared.as_ref().is_some_and(|clip| clip.matches(body))
   {
      return prepared.take().map(|clip| clip.turkish);
   }
   None
}

pub fn upload_active() -> bool {
   ACTIVE.get().is_some()
}

struct Clear;
impl Drop for Clear {
   fn drop(&mut self) {
      ACTIVE.set(None);
      if user_panel::hooked() {
         user_panel::remove(&[ID]);
      }
   }
}

pub fn track<T>(total: usize, turkish: bool, run: impl FnOnce() -> T) -> T {
   let now = Instant::now();
   ACTIVE.set(Some(Upload {
      start: now,
      last: now,
      sent: 0,
      turkish,
   }));
   let _clear = Clear;
   progress(0, total);
   run()
}

#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_precision_loss,
   clippy::cast_sign_loss,
   reason = "clip sizes are bounded and the panel displays rounded progress and time estimates"
)]
fn card(sent: usize, total: usize, elapsed: f64, turkish: bool) -> Panel {
   let mib = 1_048_576.0;
   let left = total.saturating_sub(sent);
   let ratio = sent as f64 / total.max(1) as f64;
   let speed = sent as f64 / elapsed.max(0.001);
   let percentage = (ratio * 100.0).floor() as u32;
   let title = if left == 0 {
      localized(
         turkish,
         "Waiting for the server",
         "Sunucu yanıtı bekleniyor",
      )
      .to_owned()
   } else if turkish {
      format!("Yükleniyor %{percentage}")
   } else {
      format!("Uploading {percentage}%")
   };
   let subtitle = if left == 0 {
      let transferred = localized(turkish, "transferred", "aktarıldı");
      format!("{:.1} MiB {transferred}", total as f64 / mib)
   } else if elapsed < 1.0 || sent == 0 {
      let size = total as f64 / mib;
      if turkish {
         format!("Toplam {size:.1} MiB")
      } else {
         format!("{size:.1} MiB total")
      }
   } else {
      let seconds = (left as f64 / speed).ceil() as u64;
      let second = localized(turkish, "s", "sn");
      let remaining = localized(turkish, "left", "kaldı");
      format!(
         "{:.2} MiB/{second} · ~{}:{:02} {remaining}",
         speed / mib,
         seconds / 60,
         seconds % 60
      )
   };
   Panel {
      id: ID,
      image: None,
      title,
      subtitle,
      buttons: Vec::new(),
      progress: Some(Progress {
         value: ratio as f32,
         start: format!("{:.1} MiB", sent as f64 / mib),
         end:   format!(
            "{:.1} MiB {}",
            left as f64 / mib,
            localized(turkish, "left", "kaldı")
         ),
      }),
   }
}

pub fn progress(sent: usize, total: usize) {
   let Some(active) = ACTIVE.get() else {
      return;
   };
   let now = Instant::now();
   let hooked = user_panel::hooked();
   let interval = if hooked {
      Duration::from_millis(400)
   } else {
      Duration::from_secs(4)
   };
   if sent > total
      || sent < active.sent
      || (sent != 0 && sent != total && now.duration_since(active.last) < interval)
   {
      return;
   }
   ACTIVE.set(Some(Upload {
      last: now,
      sent,
      ..active
   }));
   if cfg!(test) {
      return;
   }
   let panel = card(
      sent,
      total,
      now.duration_since(active.start).as_secs_f64(),
      active.turkish,
   );
   if hooked {
      user_panel::set(panel);
   } else if let Some(bar) = panel.progress {
      clip_notice(&format!(
         "{} · {} / {} · {}",
         panel.title, bar.start, bar.end, panel.subtitle
      ));
   }
}

pub fn is_clip(req: &Request) -> bool {
   req.method == "PUT"
      && !req.follow_redirects
      && req.url.starts_with("https://")
      && req
         .headers
         .iter()
         .any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v == "video/mp4")
      && req.body.as_ref().is_some_and(|body| {
         PREPARED
            .lock()
            .is_ok_and(|clip| clip.as_ref().is_some_and(|clip| clip.matches(body)))
      })
}

pub fn send(req: &Request) -> Result<Response, FetchError> {
   let body = req.body.as_deref().unwrap_or_default();
   let Some(turkish) = upload_language(body) else {
      return crate::fetch::send(req);
   };
   let attempt = || track(body.len(), turkish, || crate::fetch::send(req));
   let result = attempt();
   // Only retry an interrupted transport to the same reserved object. The
   // reservation and the message itself are never retried.
   if let Err(FetchError::Platform { message, .. }) = &result
      && ["12002", "12029", "12030", "12032"]
         .iter()
         .any(|code| message.contains(&format!("os error {code}")))
   {
      clip_notice(localized(
         turkish,
         "Connection interrupted. Retrying the upload once.",
         "Bağlantı kesildi. Yükleme bir kez daha deneniyor.",
      ));
      std::thread::sleep(Duration::from_millis(750));
      return attempt();
   }
   result
}

pub(super) struct Preparing;
impl Drop for Preparing {
   fn drop(&mut self) {
      if user_panel::hooked() {
         user_panel::remove(&[ID - 1]);
      }
   }
}

#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_sign_loss,
   reason = "the panel displays rounded progress and nonnegative time estimates"
)]
pub(super) fn preparing(done: f64, total: f64, elapsed: f64) {
   if !user_panel::hooked() || !total.is_finite() || total <= 0.0 {
      return;
   }
   let fraction = (done / total).clamp(0.0, 1.0);
   let subtitle = if fraction > 0.001 && elapsed >= 1.0 {
      let eta = (elapsed * (1.0 - fraction) / fraction).ceil() as u64;
      let estimate = preparing_text("About", "Tahmini");
      let remaining = preparing_text("left", "kaldı");
      format!("{estimate} {}:{:02} {remaining}", eta / 60, eta % 60)
   } else {
      preparing_text("Processing video", "Video işleniyor").to_owned()
   };
   let percentage = (fraction * 100.0).floor() as u32;
   let title = if preparing_in_turkish() {
      format!("Klip hazırlanıyor %{percentage}")
   } else {
      format!("Preparing clip {percentage}%")
   };
   let second = preparing_text("s", "sn");
   user_panel::set(Panel {
      id: ID - 1,
      image: None,
      buttons: Vec::new(),
      title,
      subtitle,
      progress: Some(Progress {
         value: fraction as f32,
         start: format!("{:.0} {second}", done.min(total)),
         end:   format!("{total:.0} {second}"),
      }),
   });
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn uses_the_prepared_language_only_for_the_matching_upload() {
      let clip = [1; 32];
      remember_language(&clip, true);
      let unrelated = [[2; 32].as_slice(), MARKER].concat();
      let mut request = Request {
         url:              "https://example.invalid/clip".to_owned(),
         method:           "PUT".to_owned(),
         headers:          vec![("content-type".to_owned(), "video/mp4".to_owned())],
         body:             Some(unrelated),
         follow_redirects: false,
      };
      assert!(!is_clip(&request));
      assert_eq!(upload_language(request.body.as_deref().unwrap()), None);

      let body = [clip.as_slice(), MARKER].concat();
      request.body = Some(body);
      assert!(is_clip(&request));
      assert_eq!(
         upload_language(request.body.as_deref().unwrap()),
         Some(true)
      );
      assert!(!is_clip(&request));
   }

   #[test]
   fn reports_bytes_eta_and_waits_for_confirmation() {
      let p = card(25 << 20, 100 << 20, 10.0, false);
      assert_eq!(p.title, "Uploading 25%");
      assert!(p.subtitle.contains("0:30"));
      let bar = p.progress.unwrap();
      assert_eq!(bar.value, 0.25);
      assert_eq!(bar.end, "75.0 MiB left");
      assert_eq!(card(100, 100, 12.0, false).title, "Waiting for the server");
      let turkish = card(25 << 20, 100 << 20, 10.0, true);
      assert_eq!(turkish.title, "Yükleniyor %25");
      assert_eq!(turkish.progress.unwrap().end, "75.0 MiB kaldı");
      assert!(!upload_active());
      track(100, false, || {
         assert!(upload_active());
         progress(100, 100);
      });
      assert!(!upload_active());
   }
}
