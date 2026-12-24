//! The share audio dialog: what goes into a share, chosen when it starts.
//!
//! The start op every share goes through is hooked, and the shim opens the
//! dialog without holding the share up. It opens on the UI thread, since the
//! op runs on one of Discord's media threads, and each toggle applies at once:
//! the reconcile thread mixes the chosen applications into the share.

use std::sync::{
   Arc,
   Mutex,
   PoisonError,
   atomic::{
      AtomicBool,
      AtomicU64,
      AtomicUsize,
      Ordering,
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::DialogSize;

use crate::{
   modal::{
      self,
      ModalButton,
      ModalSection,
      PageModalSpec,
   },
   stream_audio,
};

/// The original op, once the shim is in.
static OP: AtomicUsize = AtomicUsize::new(0);

/// Hooks the op every share starts through, from `prepare`.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let op = crate::located::get("stream_source::op", || {
      phoenix_sigs::locate::stream_source::op(ix)
   });
   match op {
      Ok(op) => {
         // SAFETY: runs before Discord's threads, and the shim keeps the op's
         // ABI, saving and restoring every argument register.
         let hooked =
            unsafe { crate::hook::<usize>(image, op, shim as *const () as usize, "share audio") };
         if let Some(trampoline) = hooked {
            OP.store(trampoline, Ordering::Release);
         }
      },
      Err(err) => log::warn!("share audio: {err}, the dialog stays off"),
   }
}

/// Calls [`ask`] and then the op, with its arguments as they came.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[unsafe(naked)]
extern "C" fn shim() {
   // Six pushes keep every argument register and leave the stack args where
   // the op reads them; 8 more keep the call aligned.
   core::arch::naked_asm!(
      "push rdi",
      "push rsi",
      "push rdx",
      "push rcx",
      "push r8",
      "push r9",
      "sub rsp, 8",
      "call {ask}",
      "add rsp, 8",
      "pop r9",
      "pop r8",
      "pop rcx",
      "pop rdx",
      "pop rsi",
      "pop rdi",
      "jmp qword ptr [rip + {op}]",
      ask = sym ask,
      op = sym OP,
   );
}

/// What the open dialog lists and holds.
struct Pick {
   rows:          Vec<(String, String)>,
   selected:      Mutex<Vec<String>>,
   /// The share start this dialog belongs to.
   session:       u64,
   /// A saved selection could not be read, so nothing is selected yet.
   invalid_saved: AtomicBool,
   /// The page drawn now, to close.
   page:          AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
   mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Logs a failed share-audio step and tells the user, so a share that loses
/// isolation is never silent.
fn report(message: impl std::fmt::Display) {
   let message = message.to_string();
   log::warn!("share audio: {message}");
   phoenix_ui_desktop::toast(&format!("Screen share audio: {message}"));
}

/// Starts the share audio dialog when applications are playing audio. The
/// op's thread only starts it: the dialog and its waiting for the UI thread
/// run on a thread of their own, and a panic never unwinds into the shim.
extern "C" fn ask() {
   let _ = std::panic::catch_unwind(|| {
      let session = stream_audio::begin_share();
      if let Err(err) = std::thread::Builder::new()
         .name("sunbird-share-audio".to_owned())
         .spawn(move || show(session))
      {
         report(format!("could not start the dialog thread: {err}"));
      }
   });
}

/// Opens the dialog for what is playing now.
fn show(session: u64) {
   if stream_audio::current_share() != session {
      return;
   }
   if let Err(err) = stream_audio::start_share() {
      report(err);
   }
   let invalid_saved = stream_audio::selection_invalid();
   let found = match stream_audio::sources() {
      Ok(found) => found,
      Err(err) => {
         report(err);
         return;
      },
   };
   let mut rows: Vec<(String, String)> = Vec::new();
   for source in found {
      if !rows.iter().any(|(name, _)| name == &source.app_name) {
         rows.push((source.app_name, source.label));
      }
   }
   let selected = stream_audio::source();
   for app in &selected {
      if !rows.iter().any(|(name, _)| name == app) {
         rows.push((app.clone(), format!("{app} (not running)")));
      }
   }
   if stream_audio::current_share() != session {
      return;
   }
   if rows.is_empty() && !invalid_saved {
      return;
   }
   if invalid_saved {
      report("the saved selection could not be read, so share audio is muted until you choose");
   }
   open(&Arc::new(Pick {
      rows,
      selected: Mutex::new(selected),
      session,
      invalid_saved: AtomicBool::new(invalid_saved),
      page: AtomicU64::new(0),
   }));
}

/// Draws `pick`'s page on the UI thread, where the modal lives.
fn open(pick: &Arc<Pick>) {
   let pick = Arc::clone(pick);
   let opened = crate::gpui_actions::with_window(move |_window, _app| {
      if pick.session != stream_audio::current_share() {
         return Ok(());
      }
      let id = modal::open_page(spec(&pick));
      if pick.session != stream_audio::current_share() {
         modal::close_page(id);
         return Ok(());
      }
      pick.page.store(id, Ordering::Release);
      Ok(())
   });
   if let Err(err) = opened {
      report(format!("could not open the dialog: {err}"));
   }
}

fn dialog_current(pick: &Pick) -> bool {
   if pick.session != stream_audio::current_share() {
      return false;
   }
   let id = pick.page.load(Ordering::Acquire);
   id != 0 && modal::page_is_active(id)
}

/// Applies `pick`'s selection and redraws the page with it.
fn apply(pick: &Arc<Pick>) {
   if !dialog_current(pick) {
      return;
   }
   let selected = lock(&pick.selected).clone();
   match stream_audio::set_source(pick.session, selected) {
      Ok(stream_audio::SetSourceOutcome::Stale) => return,
      Ok(stream_audio::SetSourceOutcome::Applied) => {
         pick.invalid_saved.store(false, Ordering::Release);
      },
      Err(err) => {
         report(err);
         *lock(&pick.selected) = stream_audio::source();
         pick
            .invalid_saved
            .store(stream_audio::selection_invalid(), Ordering::Release);
      },
   }
   redraw(pick);
}

/// Updates `pick`'s open page in place, leaving it closed if the user
/// dismissed it while the change ran.
fn redraw(pick: &Arc<Pick>) {
   if pick.session != stream_audio::current_share() {
      return;
   }
   let id = pick.page.load(Ordering::Acquire);
   if id == 0 {
      return;
   }
   let pick = Arc::clone(pick);
   let updated = crate::gpui_actions::with_window(move |_window, _app| {
      let _ = modal::replace_page(id, spec(&pick));
      Ok(())
   });
   if let Err(err) = updated {
      report(format!("could not update the dialog: {err}"));
   }
}

/// The dialog for `pick`'s current selection: a switch per application.
fn spec(pick: &Arc<Pick>) -> PageModalSpec {
   let selected = lock(&pick.selected).clone();
   let text = if pick.invalid_saved.load(Ordering::Acquire) {
      "The saved selection could not be read, so no applications' audio goes into this share until \
       you choose. Check applications below or press All system audio."
   } else {
      "Only the checked applications' audio goes into the share, mixed together. With none \
       checked, the whole desktop does."
   };
   let mut sections = vec![
      ModalSection::Dialog {
         subtitle: Some("Choose which applications' audio goes into this share.".to_owned()),
         size:     DialogSize::Medium,
      },
      ModalSection::Text {
         title: None,
         text:  text.to_owned(),
      },
   ];
   for (app, label) in &pick.rows {
      let pick = Arc::clone(pick);
      let app = app.clone();
      sections.push(ModalSection::Switch {
         id:          format!("share-audio-{app}"),
         label:       label.clone(),
         description: None,
         checked:     selected.contains(&app),
         on_toggle:   Arc::new(move |on| {
            {
               let mut selected = lock(&pick.selected);
               selected.retain(|kept| kept != &app);
               if on {
                  selected.push(app.clone());
               }
            }
            apply(&pick);
         }),
      });
   }
   let clear = {
      let pick = Arc::clone(pick);
      ModalButton {
         label:    "All system audio".to_owned(),
         icon:     None,
         size:     None,
         danger:   false,
         primary:  false,
         on_press: Arc::new(move || {
            *lock(&pick.selected) = Vec::new();
            apply(&pick);
         }),
      }
   };
   let done = {
      let pick = Arc::clone(pick);
      ModalButton {
         label:    "Done".to_owned(),
         icon:     None,
         size:     None,
         danger:   false,
         primary:  true,
         on_press: Arc::new(move || {
            modal::close_page(pick.page.load(Ordering::Acquire));
         }),
      }
   };
   sections.push(ModalSection::Footer(vec![clear, done]));
   PageModalSpec {
      title: "Screen share audio".to_owned(),
      sections,
      frames: Vec::new(),
   }
}
