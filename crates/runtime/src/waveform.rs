//! How a voice message sounds, as its player draws it: how loud each pitch is
//! and the line of the wave.

use std::f32::consts::TAU;

/// The samples kept of a second, and how many are drawn at once.
pub const RATE: f32 = 24_000.0;
pub const SPAN: usize = 2048;

/// The pitches of the first and the last bar in hertz, and how many periods of
/// its pitch each listens to at once.
pub const LOWEST: f32 = 80.0;
pub const HIGHEST: f32 = 8000.0;
const PERIODS: f32 = 6.0;
/// How far below a full-scale tone an empty and a full bar are, in decibels.
const QUIET: f32 = -54.0;
const LOUD: f32 = -12.0;

/// How loud the pitch at `place`, from 0 to 1, is where it is loudest in
/// `heard`, also from 0 to 1. This is Goertzel's algorithm.
#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_precision_loss,
   clippy::cast_sign_loss,
   clippy::suboptimal_flops,
   reason = "a few thousand samples, and mul_add is a call into libm on x86-64"
)]
#[must_use]
pub fn loudness(heard: &[f32], place: f32) -> f32 {
   let turn = TAU * LOWEST * (HIGHEST / LOWEST).powf(place) / RATE;
   let (twice, span) = (2.0 * turn.cos(), PERIODS * TAU / turn);
   let power = |part: &[f32]| {
      let (mut last, mut before) = (0.0, 0.0);
      for (index, sample) in part.iter().enumerate() {
         // Fades in and out, or a tone would leak into every bar.
         let at = index as f32 / span;
         (last, before) = (sample * at * (1.0 - at) + twice * last - before, last);
      }
      last * last + before * before - twice * last * before
   };
   let loudest = heard
      .chunks_exact(span as usize)
      .map(power)
      .fold(0.0, f32::max);
   // The fade leaves a twelfth of the span of a full-scale tone.
   let decibels = 20.0 * (loudest.sqrt() * 12.0 / span).log10();
   ((decibels - QUIET) / (LOUD - QUIET)).clamp(0.0, 1.0)
}

/// The lowest and the highest point of the wave in each of `count` columns,
/// from -1 to 1. It starts where the wave rises through zero, so that a steady
/// tone stands still.
pub fn trace(heard: &[f32; SPAN], count: usize) -> impl Iterator<Item = [f32; 2]> {
   let step = (SPAN / 4 / count).max(1);
   let spare = &heard[..SPAN - count * step];
   let start = spare
      .windows(2)
      .position(|two| two[0] < 0.0 && two[1] >= 0.0)
      .unwrap_or(0);
   // A quiet wave is not blown up to the full height.
   let loudest = heard
      .iter()
      .fold(0.25, |loudest: f32, sample| loudest.max(sample.abs()));
   (0..count).map(move |column| {
      // One sample more than its own, so that it meets the next.
      let part = heard[start + column * step..].iter().take(step + 1);
      let part = part.map(|sample| sample / loudest);
      part.fold([1.0_f32, -1.0], |[low, high], sample| {
         [low.min(sample), high.max(sample)]
      })
   })
}
