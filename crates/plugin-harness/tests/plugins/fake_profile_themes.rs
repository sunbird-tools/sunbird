use std::time::Duration;

use plugin_harness::{
   App,
   Read,
   User,
   scenario,
};
use serde::{
   Deserialize,
   Serialize,
};

/// The invisible text a bio holds for `primary` and `accent`.
fn bio(primary: u32, accent: u32) -> String {
   let message = format!("[#{primary:06x},#{accent:06x}]");
   let hidden = message
      .chars()
      .filter_map(|ch| char::from_u32(ch as u32 + 0xE0000))
      .collect::<String>();
   format!(" {hidden}")
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Profile {
   #[serde(default, skip_serializing_if = "Option::is_none")]
   bio:          Option<String>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   theme_colors: Option<Vec<u32>>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Viewed {
   #[serde(default, skip_serializing_if = "Option::is_none")]
   user_profile:         Option<Profile>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   guild_member_profile: Option<Profile>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   user:                 Option<Profile>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   premium_type:         Option<u32>,
}

fn profile(bio: &str) -> Viewed {
   Viewed {
      user_profile: Some(Profile {
         bio:          Some(bio.to_owned()),
         theme_colors: None,
      }),
      premium_type: Some(0),
      ..Viewed::default()
   }
}

fn read(app: &App, user: User, answer: &Viewed) -> Viewed {
   app.reads(Read::Profile { user: user.id() }, answer)
}

scenario!(reads_colors_from_a_bio, |app| {
   let user = app.user();
   let got = read(app, user, &profile(&bio(0x11_22_33, 0x44_55_66)));

   assert_eq!(
      got.user_profile.unwrap().theme_colors,
      Some(vec![0x11_22_33, 0x44_55_66])
   );
   assert_eq!(got.premium_type, Some(2));
});

scenario!(keeps_nitro_colors_until_switched_off, |app| {
   let user = app.user();
   let mut answer = profile(&bio(0x11_22_33, 0x44_55_66));
   answer.user_profile.as_mut().unwrap().theme_colors = Some(vec![1, 2]);
   answer.premium_type = Some(2);

   let kept = read(app, user, &answer);
   assert_eq!(kept.user_profile.unwrap().theme_colors, Some(vec![1, 2]));

   app.setting("nitroFirst").switch(false);
   let replaced = read(app, user, &answer);
   assert_eq!(
      replaced.user_profile.unwrap().theme_colors,
      Some(vec![0x11_22_33, 0x44_55_66])
   );
});

scenario!(falls_back_to_the_user_bio, |app| {
   let user = app.user();
   let mut answer = profile(&bio(0x11_22_33, 0x44_55_66));
   answer.guild_member_profile = Some(Profile {
      bio:          Some("plain text".to_owned()),
      theme_colors: None,
   });

   let got = read(app, user, &answer);
   assert_eq!(
      got.user_profile.unwrap().theme_colors,
      Some(vec![0x11_22_33, 0x44_55_66])
   );
   assert_eq!(
      got.guild_member_profile.unwrap().theme_colors,
      Some(vec![0x11_22_33, 0x44_55_66])
   );
});

scenario!(leaves_plain_bios_alone, |app| {
   let user = app.user();
   let got = read(app, user, &profile("just a bio"));

   assert_eq!(got.user_profile.unwrap().theme_colors, None);
   assert_eq!(got.premium_type, Some(0));
});

scenario!(copies_the_colors_from_its_page, |app| {
   phoenix_runtime::press("fake-profile-themes", "set");
   app.elapse(Duration::ZERO);
   let page = app.page();
   assert_eq!(page.title(), "FakeProfileThemes colors");
   assert_eq!(page.buttons(), ["Copy 3y3"]);

   page.type_text(0, "112233");
   page.type_text(1, "445566");
   page.press(0);

   assert_eq!(app.copied(), [bio(0x11_22_33, 0x44_55_66)]);
   assert_eq!(app.toasts(), ["Copied 3y3 colors"]);
});
