use std::cell::RefCell;

use sunbird::plugin::tweaks::{
   Held,
   take,
};

/// Store half steps so changing the UI label never changes the runtime setting.
#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum Multiplier {
   #[choice(value = "2", label = "1")]
   Step2,
   #[choice(value = "3", label = "1.5")]
   Step3,
   #[choice(value = "4", label = "2")]
   Step4,
   #[choice(value = "5", label = "2.5")]
   Step5,
   #[choice(value = "6", label = "3")]
   Step6,
   #[choice(value = "7", label = "3.5")]
   Step7,
   #[choice(value = "8", label = "4")]
   Step8,
   #[choice(value = "9", label = "4.5")]
   Step9,
   #[choice(value = "10", label = "5")]
   Step10,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "multiplier",
      title = "Multiplier",
      description = "Maximum voice and stream volume relative to 200%",
      default = Multiplier::Step4
   )]
   multiplier: Multiplier,
}

impl Options {
   fn apply(&self) -> Result<(), String> {
      let limit = self
         .multiplier
         .as_str()
         .parse::<sunbird_sdk::native_scale::VolumeLimit>()
         .map_err(|()| "invalid volume multiplier")?;
      let held = take(&limit.tweak_name())
         .map_err(|error| format!("native voice volume unavailable: {}", error.name()))?;
      HELD.set(Some(held));
      Ok(())
   }
}

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

struct VolumeBooster;

#[sunbird_sdk::plugin(
   platform: "windows-x86_64",
   min_sunbird: "2027.01.01.0033",
   enabled: false,
   sliders: ["multiplier"],
   settings: Options,
   grants: [],
   description: "Adjust voice and stream volume independently above 200% in the participant menu",
   version: "0.4.2",
   author: "01M",
)]
impl Plugin for VolumeBooster {
   async fn init() -> Result<(), String> {
      Options::load().apply()
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      if let Err(error) = options.apply() {
         sunbird::plugin::log::write(sunbird::plugin::log::Level::Warn, &error);
      }
   }
}
