//! Installation runs before Phoenix starts rendering, so rollback can restore
//! bytes or detach a hook without racing a live caller.

use phoenix_hook::image::Image;

use super::InstallError;
#[cfg(x86_desktop)]
use phoenix_hook::{Hook as _, Inline};

pub(super) struct CodeEdit {
   site: usize,
   original: Vec<u8>,
   replacement: Vec<u8>,
}

impl CodeEdit {
   pub(super) fn new(
      image: &Image<'static>,
      site: usize,
      replacement: Vec<u8>,
   ) -> Result<Self, String> {
      let original = image
         .read(site, replacement.len())
         .ok_or_else(|| format!("code patch at {site:#x} is unmapped"))?
         .to_vec();
      Ok(Self {
         site,
         original,
         replacement,
      })
   }

   fn apply(&self, image: &Image<'static>) -> Result<(), String> {
      if image.read(self.site, self.original.len()) != Some(self.original.as_slice()) {
         return Err(format!(
            "code at {:#x} changed during focused call installation",
            self.site
         ));
      }
      // SAFETY: the adapter is installed before any renderer can enter.
      unsafe { image.write_code(self.site, &self.replacement) }.map_err(|err| err.to_string())
   }
}

enum Installed {
   Code(CodeEdit),
   #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
   Islands(CodeEdit),
   #[cfg(x86_desktop)]
   Inline(Inline),
}

pub(super) struct Transaction<'a> {
   image: &'a Image<'static>,
   installed: Vec<Installed>,
}

impl<'a> Transaction<'a> {
   pub(super) fn run(
      image: &'a Image<'static>,
      apply: impl FnOnce(&mut Self) -> Result<(), String>,
   ) -> Result<(), InstallError> {
      let mut transaction = Self { image, installed: Vec::new() };
      match apply(&mut transaction) {
         Ok(()) => Ok(()),
         Err(error) => Err(transaction.rollback(error)),
      }
   }

   pub(super) fn write(&mut self, patch: CodeEdit) -> Result<(), String> {
      patch.apply(self.image)?;
      self.installed.push(Installed::Code(patch));
      Ok(())
   }

   #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
   pub(super) fn write_islands(&mut self, patch: CodeEdit) -> Result<(), String> {
      patch.apply(self.image)?;
      self.installed.push(Installed::Islands(patch));
      Ok(())
   }

   #[cfg(x86_desktop)]
   pub(super) fn hook(&mut self, site: usize, shim: extern "C" fn()) -> Result<usize, String> {
      use std::ptr::NonNull;
      let target = NonNull::new(site as *mut _)
         .filter(|_| self.image.is_code(site))
         .ok_or_else(|| format!("hook site {site:#x} is unmapped"))?;
      let detour = NonNull::new(shim as *const () as *mut _).expect("a function has an address");
      // SAFETY: all sites are verified and the renderer has yet to start.
      let hook = unsafe { Inline::attach(target, detour) }.map_err(|err| err.to_string())?;
      let original = hook.original().addr().get();
      self.installed.push(Installed::Inline(hook));
      Ok(original)
   }

   fn rollback(self, install_error: String) -> InstallError {
      #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
      let mut can_restore_islands = true;
      let mut failures = Vec::new();
      for hook in self.installed.into_iter().rev() {
         // SAFETY: all sites are verified and the renderer has yet to start.
         let restored = unsafe {
            match hook {
               Installed::Code(patch) => self.image.write_code(patch.site, &patch.original),
               #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
               Installed::Islands(patch) => {
                  if !can_restore_islands {
                     continue;
                  }
                  self.image.write_code(patch.site, &patch.original)
               },
               #[cfg(x86_desktop)]
               Installed::Inline(hook) => hook.detach(),
            }
         };
         if let Err(err) = restored {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
               can_restore_islands = false;
            }
            failures.push(err.to_string());
         }
      }
      if failures.is_empty() {
         InstallError::Unavailable(install_error)
      } else {
         InstallError::IncompleteRollback(format!(
            "{install_error}; focused call rollback incomplete: {}",
            failures.join("; ")
         ))
      }
   }
}

#[cfg(test)]
mod tests {
   use std::borrow::Cow;

   use phoenix_hook::image::{Format, Segment};

   use super::*;

   fn image_fixture() -> Image<'static> {
      let storage = vec![0_u8; 64];
      Image {
         path: String::new(),
         format: Format::MachO,
         build_id: None,
         segments: vec![Segment {
            addr: storage.as_ptr().addr(),
            bytes: Cow::Owned(storage),
            executable: false,
            writable: true,
         }],
         eh_frame_hdr: None,
         arm_exidx: None,
         pdata: None,
         pointer_width: 8,
         function_starts: None,
         mach_text_padding: None,
         data_hits: Default::default(),
      }
   }

   #[test]
   fn a_failure_at_each_step_restores_every_prior_edit() {
      for fail_at in 0..7 {
         let image = image_fixture();
         let addr = image.segments[0].addr;
         let outcome = Transaction::run(&image, |transaction| {
            for step in 0..7 {
               let site = addr + step * 8;
               let mut patch = CodeEdit::new(&image, site, vec![1; 4])?;
               if step == fail_at {
                  patch.original[0] = 2;
               }
               transaction.write(patch)?;
               assert_eq!(image.read(site, 4), Some(&[1; 4][..]));
            }
            Ok(())
         });
         assert!(matches!(outcome, Err(InstallError::Unavailable(_))));
         assert_eq!(image.read(addr, 64), Some(&[0; 64][..]));
      }
   }

   #[test]
   fn reports_incomplete_rollback_and_preserves_live_continuations() {
      let image = image_fixture();
      let addr = image.segments[0].addr;
      let outcome = Transaction::run(&image, |transaction| {
         #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
         transaction.write_islands(CodeEdit::new(&image, addr, vec![1; 4])?)?;
         transaction.write(CodeEdit::new(&image, addr + 8, vec![1; 4])?)?;
         transaction.write(CodeEdit::new(&image, addr + 16, vec![1; 4])?)?;
         let Some(Installed::Code(patch)) = transaction.installed.last_mut() else {
            panic!("the fixture did not install a code edit");
         };
         patch.site = addr + 64; // Inject an unmapped rollback site.
         Err("injected installation failure".to_owned())
      });
      assert!(matches!(outcome, Err(InstallError::IncompleteRollback(ref error))
         if error.contains("injected installation failure") && error.contains("rollback incomplete")));
      #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
      assert_eq!(image.read(addr, 4), Some(&[1; 4][..]));
      assert_eq!(image.read(addr + 8, 4), Some(&[0; 4][..]));
      assert_eq!(image.read(addr + 16, 4), Some(&[1; 4][..]));
   }
}
