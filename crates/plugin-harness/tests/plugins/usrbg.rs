use std::{
   collections::BTreeMap,
   fmt::Write as _,
   time::Duration,
};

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

const USERS_URL: &str = "https://usrbg.is-hardly.online/users";
const BASE: &str = "https://usrbg.is-hardly.online/usrbg/v2";
const REQUEST_URL: &str = "https://github.com/AutumnVN/usrbg#how-to-request-your-own-usrbg-banner";

#[derive(Serialize)]
struct Directory {
   endpoint: &'static str,
   bucket:   &'static str,
   prefix:   &'static str,
   users:    BTreeMap<String, String>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Profile {
   #[serde(default, skip_serializing_if = "Option::is_none")]
   banner:         Option<String>,
   #[serde(default)]
   banner_omitted: bool,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Viewed {
   #[serde(default, skip_serializing_if = "Option::is_none")]
   user_profile:         Option<Profile>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   guild_member_profile: Option<Profile>,
}

fn empty_directory() -> Directory {
   Directory {
      endpoint: "https://usrbg.is-hardly.online",
      bucket:   "usrbg",
      prefix:   "v2/",
      users:    BTreeMap::new(),
   }
}

fn wearing(app: &App, user: User, etag: &str) {
   app.web(USERS_URL, 200, &Directory {
      users: BTreeMap::from([(user.id().to_string(), etag.to_owned())]),
      ..empty_directory()
   });
   app.restart();
}

fn banner_url(user: User, etag: &str) -> String {
   format!("{BASE}/{}?{etag}", user.id())
}

fn marker(url: &str) -> String {
   let mut hex = String::with_capacity(url.len() * 2);
   for byte in url.bytes() {
      let _ = write!(hex, "{byte:02x}");
   }
   format!("a_phx_u_{hex}")
}

fn seen(app: &App, user: User, own: Option<&str>) -> Viewed {
   let answer = Viewed {
      user_profile:         Some(Profile {
         banner:         own.map(str::to_owned),
         banner_omitted: own.is_none(),
      }),
      guild_member_profile: None,
   };
   app.reads(Read::Profile { user: user.id() }, &answer)
}

scenario!(adds_a_banner_to_a_profile, |app| {
   let user = app.user();
   wearing(app, user, "15a4");
   let expected = marker(&banner_url(user, "15a4"));

   let got = seen(app, user, None);
   let profile = got.user_profile.unwrap();
   assert_eq!(profile.banner.as_deref(), Some(expected.as_str()));
   assert!(!profile.banner_omitted);
});

scenario!(keeps_own_banner_until_switched_off, |app| {
   let user = app.user();
   let own = "https://example.com/banner.png";
   wearing(app, user, "15a4");

   let kept = seen(app, user, Some(own));
   assert_eq!(kept.user_profile.unwrap().banner.as_deref(), Some(own));

   app.setting("nitroFirst").switch(false);
   let expected = marker(&banner_url(user, "15a4"));
   let replaced = seen(app, user, Some(own));
   assert_eq!(
      replaced.user_profile.unwrap().banner.as_deref(),
      Some(expected.as_str())
   );
});

scenario!(leaves_people_without_usrbg_alone, |app| {
   let user = app.user();
   let other = app.user();
   wearing(app, user, "15a4");

   let got = seen(app, other, None);
   let profile = got.user_profile.unwrap();
   assert_eq!(profile.banner, None);
   assert!(profile.banner_omitted);
});

scenario!(keeps_profiles_when_the_directory_is_down, |app| {
   let user = app.user();
   app.web(USERS_URL, 503, &empty_directory());
   app.restart();

   let got = seen(app, user, None);
   assert_eq!(got.user_profile.unwrap().banner, None);
});

scenario!(opens_the_request_page, |app| {
   phoenix_runtime::press("usrbg", "request");
   app.elapse(Duration::ZERO);

   assert_eq!(app.opened(), [REQUEST_URL]);
});
