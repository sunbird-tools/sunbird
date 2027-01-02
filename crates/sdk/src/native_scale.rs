//! Voice and stream volume share a linear extension above Phoenix's stock
//! curve.

pub const STOCK_PERCENT: f32 = 200.0;
pub const STOCK_RAW_CAP: f32 = 200.0;
pub const RAW_PER_GAIN: f32 = 100.0;
const STOCK_ENDPOINT_RAW: f32 = 199.526_23;

/// The saved multiplier counts half steps. Each step adds 100 percentage
/// points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeLimit(u8);

impl VolumeLimit {
   pub const STOCK: Self = Self(2);
   pub const DEFAULT: Self = Self(4);
   pub const MAX: Self = Self(10);

   #[must_use]
   pub fn from_steps(steps: u8) -> Option<Self> {
      (Self::STOCK.0..=Self::MAX.0)
         .contains(&steps)
         .then_some(Self(steps))
   }

   #[must_use]
   pub const fn steps(self) -> u8 {
      self.0
   }

   #[must_use]
   pub fn tweak_name(self) -> String {
      format!("native-voice-volume-{}", self.0)
   }

   #[must_use]
   pub fn max_percent(self) -> f32 {
      f32::from(self.0) * 100.0
   }

   #[must_use]
   pub fn max_raw(self) -> f32 {
      STOCK_ENDPOINT_RAW * (self.max_percent() / STOCK_PERCENT)
   }

   /// Only the ceiling changes with the multiplier. Saved levels retain their
   /// meaning.
   #[must_use]
   pub fn encode_extended(self, percent: f32) -> Option<f32> {
      ((201.0..=self.max_percent()).contains(&percent) && percent.fract() == 0.0)
         .then(|| STOCK_ENDPOINT_RAW * (percent / STOCK_PERCENT))
   }

   #[must_use]
   pub fn decode_extended(self, raw: f32) -> Option<f32> {
      (raw > STOCK_RAW_CAP && raw <= self.max_raw())
         .then_some((raw / STOCK_ENDPOINT_RAW) * STOCK_PERCENT)
   }
}

impl std::str::FromStr for VolumeLimit {
   type Err = ();

   fn from_str(value: &str) -> Result<Self, Self::Err> {
      Self::from_steps(value.parse().map_err(drop)?).ok_or(())
   }
}

#[cfg(test)]
mod tests {
   use super::{
      RAW_PER_GAIN,
      STOCK_ENDPOINT_RAW,
      STOCK_RAW_CAP,
      VolumeLimit,
   };

   #[test]
   fn limit_settings_keep_their_saved_half_steps() {
      for steps in 2..=10 {
         let limit = steps.to_string().parse::<VolumeLimit>().unwrap();
         assert_eq!(limit.steps(), steps);
         assert_eq!(limit.tweak_name(), format!("native-voice-volume-{steps}"));
      }
      for invalid in ["", "1", "2.5", "11", "256"] {
         assert!(invalid.parse::<VolumeLimit>().is_err());
      }
   }

   #[test]
   fn every_limit_preserves_the_same_raw_values() {
      for steps in 2..=10 {
         let scale = VolumeLimit::from_steps(steps).unwrap();
         let limit = u16::from(steps) * 100;
         assert_eq!(scale.encode_extended(f32::from(limit + 1)), None);
         let mut previous = STOCK_RAW_CAP;
         for whole in 201..=limit {
            let percent = f32::from(whole);
            let raw = scale.encode_extended(percent).unwrap();
            assert!(raw > previous && raw <= scale.max_raw());
            assert_eq!(VolumeLimit::MAX.encode_extended(percent), Some(raw));
            assert!((scale.decode_extended(raw).unwrap() - percent).abs() < 0.001);
            previous = raw;
         }
      }
      assert_eq!(
         VolumeLimit::DEFAULT.max_raw().to_bits(),
         (3.990_524_5 * RAW_PER_GAIN).to_bits()
      );
   }

   #[test]
   fn stock_and_invalid_inputs_stay_outside_the_extension() {
      let scale = VolumeLimit::DEFAULT;
      for percent in [
         -1.0,
         0.0,
         200.0,
         200.5,
         201.5,
         400.01,
         f32::NAN,
         f32::INFINITY,
      ] {
         assert_eq!(scale.encode_extended(percent), None);
      }
      for raw in [
         -1.0,
         0.0,
         STOCK_ENDPOINT_RAW,
         STOCK_RAW_CAP,
         scale.max_raw() + 1.0,
         f32::NAN,
         f32::INFINITY,
         f32::NEG_INFINITY,
      ] {
         assert_eq!(scale.decode_extended(raw), None);
      }
      assert_eq!(VolumeLimit::STOCK.decode_extended(201.0), None);
      assert_eq!(scale.decode_extended(399.052_46), Some(400.0));
   }
}
