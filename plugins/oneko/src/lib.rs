//! A cat that follows the pointer, a port of the Vencord plugin.
//!
//! How it moves, and its pictures, are oneko.js's
//! (<https://github.com/adryd325/oneko.js>), Copyright © 2022 adryd, under the
//! MIT license in `ONEKO-JS-LICENSE`.

use std::cell::{
   Cell,
   RefCell,
};

use sunbird::plugin::{
   host::{
      defer,
      now,
      sleep,
   },
   log::{
      Level,
      write,
   },
   ui::{
      PointerPlace,
      Sprite,
      SpriteSheet,
      add_sprite,
      pointer,
   },
};

const PICTURES: &str = "https://raw.githubusercontent.com/adryd325/oneko.js/14bab15a755d0e35cd4ae19c931d96d306f99f42/oneko.gif";
/// The side of a cell, and how the pictures' rows and columns fit the file.
const SIDE: f32 = 32.0;
const HALF: f32 = SIDE / 2.0;
const SHEET: (f32, f32) = (8.0 * SIDE, 4.0 * SIDE);
const LIVE: u32 = 1;
const STEP_MS: u32 = 100;
/// How far from the pointer it stops.
const NEAR: f32 = 48.0;
/// One in this many steps of sitting still starts something to do.
const RESTLESS: u32 = 200;

/// A picture's column and row.
type Picture = (u32, u32);

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "speed",
      title = "Speed",
      description = "How far it runs in a step, ten of which make a second, in pixels",
      default = 10.0,
      min = 4.0,
      max = 40.0,
      step = 1.0
   )]
   speed: f64,
}

/// What it does while the pointer rests.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pastime {
   Sleep,
   Scratch(&'static [Picture]),
}

const IDLE: Picture = (3, 3);
const ALERT: Picture = (7, 3);
const TIRED: Picture = (3, 2);
const SLEEPING: [Picture; 2] = [(2, 0), (2, 1)];
const SCRATCH_SELF: &[Picture] = &[(5, 0), (6, 0), (7, 0)];
const SCRATCH_TOP: &[Picture] = &[(0, 0), (0, 1)];
const SCRATCH_BOTTOM: &[Picture] = &[(7, 1), (6, 2)];
const SCRATCH_RIGHT: &[Picture] = &[(2, 2), (2, 3)];
const SCRATCH_LEFT: &[Picture] = &[(4, 0), (4, 1)];

/// The two pictures of running by what of `x` and `y` it covers: -1 is left
/// and up.
const fn running(x: i8, y: i8) -> [Picture; 2] {
   match (x, y) {
      (0, -1) => [(1, 2), (1, 3)],
      (1, -1) => [(0, 2), (0, 3)],
      (1, 0) => [(3, 0), (3, 1)],
      (1, 1) => [(5, 1), (5, 2)],
      (0, 1) => [(6, 3), (7, 2)],
      (-1, 1) => [(5, 3), (6, 1)],
      (-1, 0) => [(4, 2), (4, 3)],
      (-1, -1) => [(1, 0), (1, 1)],
      _ => [IDLE; 2],
   }
}

struct Cat {
   /// Its middle.
   x:       f32,
   y:       f32,
   steps:   usize,
   /// Steps it has sat still, which it takes as many of, up to seven, to run
   /// again.
   still:   u32,
   pastime: Option<(Pastime, usize)>,
   random:  u64,
}

impl Cat {
   fn new(seed: u64) -> Self {
      Self {
         x:       SIDE,
         y:       SIDE,
         steps:   0,
         still:   0,
         pastime: None,
         random:  seed | 1,
      }
   }

   /// A number under `end`, by xorshift.
   fn roll(&mut self, end: u32) -> u32 {
      self.random ^= self.random << 13;
      self.random ^= self.random >> 7;
      self.random ^= self.random << 17;
      ((self.random >> 32) % u64::from(end)) as u32
   }

   /// Takes a step toward `pointer` at `speed`, and tells which picture shows.
   fn step(&mut self, pointer: &PointerPlace, speed: f32) -> Picture {
      self.steps += 1;
      let (dx, dy) = (pointer.x - self.x, pointer.y - self.y);
      let away = dx.hypot(dy);
      if away < NEAR.max(speed) {
         return self.rest(pointer.window);
      }
      self.pastime = None;
      if self.still > 1 {
         self.still = self.still.min(7) - 1;
         return ALERT;
      }

      let side = |part: f32| i8::from(part > 0.5) - i8::from(part < -0.5);
      let picture = running(side(dx / away), side(dy / away))[self.steps % 2];
      self.x += dx / away * speed;
      self.y += dy / away * speed;
      if let Some((width, height)) = pointer.window {
         self.x = self.x.min(width - HALF);
         self.y = self.y.min(height - HALF);
      }
      self.x = self.x.max(HALF);
      self.y = self.y.max(HALF);
      picture
   }

   fn rest(&mut self, window: Option<(f32, f32)>) -> Picture {
      self.still = self.still.saturating_add(1);
      if self.pastime.is_none() && self.still > 10 && self.roll(RESTLESS) == 0 {
         let mut pastimes = vec![Pastime::Sleep, Pastime::Scratch(SCRATCH_SELF)];
         let (width, height) = window.unwrap_or((f32::MAX, f32::MAX));
         for (beside, scratch) in [
            (self.x < SIDE, SCRATCH_LEFT),
            (self.y < SIDE, SCRATCH_TOP),
            (self.x > width - SIDE, SCRATCH_RIGHT),
            (self.y > height - SIDE, SCRATCH_BOTTOM),
         ] {
            if beside {
               pastimes.push(Pastime::Scratch(scratch));
            }
         }
         let picked = self.roll(pastimes.len() as u32) as usize;
         self.pastime = Some((pastimes[picked], 0));
      }

      let Some((pastime, at)) = self.pastime else {
         return IDLE;
      };
      let (picture, last) = match pastime {
         Pastime::Sleep if at < 8 => (TIRED, 192),
         Pastime::Sleep => (SLEEPING[at / 4 % 2], 192),
         Pastime::Scratch(pictures) => (pictures[at % pictures.len()], 9),
      };
      self.pastime = (at < last).then_some((pastime, at + 1));
      picture
   }
}

thread_local! {
   static SPEED: Cell<f32> = const { Cell::new(10.0) };
   static SPRITE: RefCell<Option<Sprite>> = const { RefCell::new(None) };
}

async fn live() {
   let mut cat = Cat::new(now());
   loop {
      sleep(STEP_MS).await;
      let Some(pointer) = pointer() else {
         continue;
      };
      let (column, row) = cat.step(&pointer, SPEED.get());
      SPRITE.with_borrow(|sprite| {
         if let Some(sprite) = sprite {
            sprite.place((cat.x - HALF).round(), (cat.y - HALF).round(), column, row);
         }
      });
   }
}

struct Oneko;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64", "linux-x86_64"],
   settings: Options,
   grants: [http],
   description: "A cat that chases your pointer around Discord",
   version: "1.0.0",
   min_sunbird: "2026.12.26.0600",
   author: "Lumince",
   enabled: false,
)]
impl Plugin for Oneko {
   async fn init() -> Result<(), String> {
      SPEED.set(Options::load().speed as f32);
      let sprite = add_sprite(&SpriteSheet {
         url:         PICTURES.to_owned(),
         width:       SHEET.0,
         height:      SHEET.1,
         cell_width:  SIDE,
         cell_height: SIDE,
      });
      match sprite {
         Ok(sprite) => SPRITE.set(Some(sprite)),
         Err(err) => {
            write(Level::Warn, &format!("no cat: {}", err.name()));
            return Err(err.name().to_owned());
         },
      }
      defer(LIVE, 0);
      Ok(())
   }

   async fn deferred(tag: u32, _id: u64) {
      if tag == LIVE {
         live().await;
      }
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      SPEED.set(options.speed as f32);
   }
}
