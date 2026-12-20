use std::time::Duration;

use phoenix_runtime::Look;
use plugin_harness::scenario;

const PURPLE_DEAFEN: &str = "#deafen-button svg { color: #a855f7; }\n\
                             #Deafen > div > div:last-child > div > div { background: #a855f7; }\n";

scenario!(keeps_sending_deafened_after_a_double_click_until_the_next, |app| {
   let voice = app.server().channel();
   assert_eq!(app.sends_voice_state(voice, false, false), Some((false, false)));

   assert_eq!(app.sends_voice_state(voice, true, true), Some((true, true)));
   assert_eq!(app.sends_voice_state(voice, false, false), Some((true, true)), "the undeafen");
   assert_eq!(app.sends_voice_state(voice, false, false), Some((true, true)), "a later update");

   assert_eq!(app.sends_voice_state(voice, true, true), Some((true, true)));
   assert_eq!(app.sends_voice_state(voice, false, false), Some((false, false)));
   assert_eq!(app.sends_voice_state(voice, false, false), Some((false, false)));
});

scenario!(fakes_mute_apart_from_deafen, |app| {
   let voice = app.server().channel();
   assert_eq!(app.sends_voice_state(voice, false, false), Some((false, false)));

   assert_eq!(app.sends_voice_state(voice, true, false), Some((true, false)));
   assert_eq!(app.sends_voice_state(voice, false, false), Some((true, false)));
   app.setting("windowMs").number(1.0);
   assert_eq!(app.sends_voice_state(voice, false, true), Some((true, true)), "a real deafen");
   app.elapse(Duration::from_millis(20));
   assert_eq!(app.sends_voice_state(voice, false, false), Some((true, false)));
});

scenario!(counts_the_first_double_click_after_starting, |app| {
   let voice = app.server().channel();
   assert_eq!(app.sends_voice_state(voice, true, false), Some((true, false)));
   assert_eq!(app.sends_voice_state(voice, false, false), Some((true, false)));
   assert_eq!(app.sends_voice_state(voice, true, true), Some((true, true)));
   assert_eq!(app.sends_voice_state(voice, false, false), Some((true, true)));
});

scenario!(takes_a_slow_second_click_as_a_real_one, |app| {
   let voice = app.server().channel();
   app.setting("windowMs").number(1.0);
   assert_eq!(app.sends_voice_state(voice, false, false), Some((false, false)));

   assert_eq!(app.sends_voice_state(voice, true, true), Some((true, true)));
   app.elapse(Duration::from_millis(20));
   assert_eq!(app.sends_voice_state(voice, false, false), Some((false, false)));
   assert!(app.looks().is_empty());
});

scenario!(paints_discords_button_while_it_is_faked, |app| {
   let voice = app.server().channel();
   app.sends_voice_state(voice, false, false);
   app.sends_voice_state(voice, true, true);
   app.sends_voice_state(voice, false, false);

   let looks = app.looks();
   assert!(matches!(&looks[..], [Look::ElementRules(css)] if css == PURPLE_DEAFEN), "{looks:?}");
   app.sends_voice_state(voice, true, true);
   app.sends_voice_state(voice, false, false);
   assert!(app.looks().is_empty());
});
