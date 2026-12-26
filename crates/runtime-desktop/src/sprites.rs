//! Small pictures over Discord's window, for a plugin's `add-sprite`.
//!
//! Each is a box of one cell's size with the whole sheet laid out in it, moved
//! so that the cell shows and the box clips the rest. No box gets a listener,
//! so clicks go to what is under it.

use std::sync::{
   Mutex,
   MutexGuard,
   PoisonError,
};

use phoenix_runtime::SpriteSheet;

use crate::gpui::{
   self,
   RawDiv,
   gpui_px,
};

const POSITION_ABSOLUTE: u8 = 1;
const OVERFLOW_HIDDEN: u8 = 2;

type Placed = ((f32, f32), (u32, u32));

struct Sprite {
   id:    u64,
   sheet: SpriteSheet,
   shown: Option<Placed>,
}

static SPRITES: Mutex<Vec<Sprite>> = Mutex::new(Vec::new());

fn sprites() -> MutexGuard<'static, Vec<Sprite>> {
   SPRITES.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn add(id: u64, sheet: SpriteSheet) {
   sprites().push(Sprite {
      id,
      sheet,
      shown: None,
   });
}

pub fn place(id: u64, at: (f32, f32), cell: (u32, u32)) {
   if !at.0.is_finite() || !at.1.is_finite() {
      return;
   }
   let mut sprites = sprites();
   let Some(sprite) = sprites.iter_mut().find(|sprite| sprite.id == id) else {
      return;
   };
   let shown = Some((at, cell));
   if sprite.shown == shown {
      return;
   }
   sprite.shown = shown;
   drop(sprites);
   crate::modal::refresh_overlays();
}

pub fn remove(id: u64) {
   sprites().retain(|sprite| sprite.id != id);
   crate::modal::refresh_overlays();
}

/// Every sprite placed, in a render [`gpui::with_app`] scoped.
pub fn build() -> Vec<RawDiv> {
   sprites()
      .iter()
      .filter_map(|sprite| draw(&sprite.sheet, sprite.shown?))
      .collect()
}

#[expect(clippy::cast_precision_loss, reason = "a sheet has few cells")]
fn draw(sheet: &SpriteSheet, ((x, y), (column, row)): Placed) -> Option<RawDiv> {
   let (width, height) = sheet.cell;
   let mut picture = gpui::raw_div()?;
   gpui::style_div(&mut picture, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px(-(row as f32) * height));
      s.length(s.at.inset[3], gpui_px(-(column as f32) * width));
   });
   let mut image = gpui::image_any(&sheet.url, sheet.size.0, sheet.size.1, 0.0)?;
   gpui::push_any(&mut picture, &mut image);
   let mut cell = gpui::raw_div()?;
   gpui::style_div(&mut cell, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px(y));
      s.length(s.at.inset[3], gpui_px(x));
      s.length(s.at.size[0], gpui_px(width));
      s.length(s.at.size[1], gpui_px(height));
      s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
      s.set(s.at.overflow_y, OVERFLOW_HIDDEN);
   });
   Some(gpui::push_div(cell, picture))
}
