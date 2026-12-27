//! gets copied files and screenshots off the windows clipboard

use std::{
   cell::Cell,
   ffi::c_void,
   path::PathBuf,
   ptr,
   time::{
      Duration,
      Instant,
   },
};

use phoenix_runtime::FilePick;
use windows_sys::Win32::{
   System::{
      DataExchange::{
         CloseClipboard,
         GetClipboardData,
         IsClipboardFormatAvailable,
         OpenClipboard,
         RegisterClipboardFormatW,
      },
      Memory::{
         GlobalLock,
         GlobalSize,
         GlobalUnlock,
      },
   },
   UI::Shell::DragQueryFileW,
};

use crate::{
   context_menu,
   ctrl_enter,
};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;

/// the caret blinks so an open box redraws way more than this
const OPEN: Duration = Duration::from_millis(1500);

thread_local! {
   /// the message ur editing and when its box last drew
   static EDITING: Cell<Option<(u64, Instant)>> = const { Cell::new(None) };
}

pub(super) fn drawn(message: u64) {
   EDITING.set(Some((message, Instant::now())));
}

/// ctrl+v in the edit box. true means there were files and we took em
///
/// # Safety
///
/// `window` is GPUI's live window, on its thread.
pub unsafe fn take(window: *const c_void, held: bool) -> bool {
   let Some((message, at)) = EDITING.get() else {
      return false;
   };
   // SAFETY: the caller's window.
   if at.elapsed() > OPEN || !unsafe { ctrl_enter::other_box_focused(window) } {
      return false;
   }
   let Some((action, token)) = context_menu::edit_buttons(message)
      .into_iter()
      .filter_map(|button| Some((button.wasm?, button.token)))
      .find(|&(action, _)| phoenix_runtime::wasm_action_takes_pastes(action))
   else {
      return false;
   };
   let files = clipboard();
   if files.is_empty() {
      return false;
   }
   // holding ctrl+v would spam the same damn file
   if !held {
      phoenix_runtime::wasm_action_paste(action, files);
      context_menu::press(token);
   }
   true
}

fn clipboard() -> Vec<FilePick> {
   // SAFETY: plain clipboard calls. It is closed again below, and what it
   // hands out is copied before that.
   unsafe {
      if OpenClipboard(ptr::null_mut()) == 0 {
         return Vec::new();
      }
      let png = RegisterClipboardFormatW(windows_sys::w!("PNG"));
      let found = if IsClipboardFormatAvailable(CF_HDROP) != 0 {
         files(GetClipboardData(CF_HDROP))
      } else if IsClipboardFormatAvailable(CF_UNICODETEXT) != 0 {
         // excel and them copy a picture of the text too, nobody wants that
         // shit
         Vec::new()
      } else {
         copied(png)
            .or_else(|| to_png(&copied(CF_DIB)?))
            .map(|bytes| {
               FilePick::Bytes {
                  name: "image.png".to_owned(),
                  bytes,
               }
            })
            .into_iter()
            .collect()
      };
      CloseClipboard();
      found
   }
}

/// # Safety
///
/// The clipboard is open, and `drop` is its `CF_HDROP` or null.
unsafe fn files(drop: *mut c_void) -> Vec<FilePick> {
   if drop.is_null() {
      return Vec::new();
   }
   // SAFETY: the caller's `HDROP`, with buffers as long as they say.
   unsafe {
      (0..DragQueryFileW(drop, u32::MAX, ptr::null_mut(), 0))
         .map(|at| {
            let len = DragQueryFileW(drop, at, ptr::null_mut(), 0) + 1;
            let mut path = vec![0; len as usize];
            DragQueryFileW(drop, at, path.as_mut_ptr(), len);
            path.pop();
            PathBuf::from(String::from_utf16_lossy(&path))
         })
         .filter(|path| path.is_file())
         .map(FilePick::Path)
         .collect()
   }
}

/// # Safety
///
/// The clipboard is open, and `format` is one held in global memory.
unsafe fn copied(format: u32) -> Option<Vec<u8>> {
   // SAFETY: the block stays locked while its `GlobalSize` bytes are copied.
   unsafe {
      let block = GetClipboardData(format);
      let data = GlobalLock(block).cast::<u8>();
      if data.is_null() {
         return None;
      }
      let bytes = std::slice::from_raw_parts(data, GlobalSize(block)).to_vec();
      GlobalUnlock(block);
      Some(bytes)
   }
}

/// screenshots come as a raw ass bitmap, upside down and bgr
fn to_png(dib: &[u8]) -> Option<Vec<u8>> {
   let word = |at: usize| Some(u32::from_le_bytes(dib.get(at..at + 4)?.try_into().ok()?));
   let (header, width, height) = (word(0)? as usize, word(4)?, word(8)?.cast_signed());
   let (depth, packing) = (word(12)? >> 16, word(16)?);
   if width == 0 || height == 0 || !matches!((depth, packing), (24 | 32, 0) | (32, 3)) {
      return None;
   }
   // 3 color masks sit after the short header
   let masks = if packing == 3 && header == 40 { 12 } else { 0 };
   let pixel = depth as usize / 8;
   let stride = (width as usize)
      .checked_mul(pixel)?
      .checked_next_multiple_of(4)?;
   let size = stride.checked_mul(height.unsigned_abs() as usize)?;
   let start = header.checked_add(masks)?;
   let rows = dib
      .get(start..start.checked_add(size)?)?
      .chunks_exact(stride);
   let rgb = |row: &[u8]| {
      row[..width as usize * pixel]
         .chunks_exact(pixel)
         .flat_map(|bgr| [bgr[2], bgr[1], bgr[0]])
         .collect::<Vec<u8>>()
   };
   let pixels = if height > 0 {
      rows.rev().flat_map(rgb).collect::<Vec<u8>>()
   } else {
      rows.flat_map(rgb).collect()
   };
   let mut out = Vec::new();
   let mut png = png::Encoder::new(&mut out, width, height.unsigned_abs());
   png.set_color(png::ColorType::Rgb);
   png.set_depth(png::BitDepth::Eight);
   png.set_compression(png::Compression::Fast);
   png.write_header().ok()?.write_image_data(&pixels).ok()?;
   Some(out)
}

#[cfg(test)]
mod tests {
   use super::to_png;

   #[test]
   fn a_bitmap_comes_out_the_right_way_up() {
      let mut dib = Vec::new();
      for word in [40_u32, 1, 2, 1 | 24 << 16, 0, 0, 0, 0, 0, 0] {
         dib.extend(word.to_le_bytes());
      }
      // The bottom row, blue, comes first, each padded to four bytes.
      dib.extend([255, 0, 0, 0, 0, 0, 255, 0]);
      let png = to_png(&dib).unwrap();
      let mut reader = png::Decoder::new(std::io::Cursor::new(png))
         .read_info()
         .unwrap();
      let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
      reader.next_frame(&mut pixels).unwrap();
      assert_eq!(pixels, [255, 0, 0, 0, 0, 255]);
      assert!(to_png(&dib[..45]).is_none());
   }
}
