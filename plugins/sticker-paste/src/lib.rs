use std::{
   cell::RefCell,
   collections::HashMap,
};

use sunbird::plugin::{
   discord::get,
   host::defer,
   json::Value,
   messages::{
      PickHook,
      hook_sticker_picks,
   },
   types::Place,
   ui::{
      copy,
      insert_composer,
      toast,
   },
};

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum LinkFormat {
   #[choice(value = "url", label = "Direct sticker URL")]
   Url,
   #[choice(value = "masked", label = "Masked markdown link [name](url)")]
   Masked,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum StickerSize {
   #[choice(value = "160", label = "160px (default)")]
   Px160,
   #[choice(value = "320", label = "320px (high-res)")]
   Px320,
}

impl StickerSize {
   const fn px(self) -> u16 {
      match self {
         Self::Px160 => 160,
         Self::Px320 => 320,
      }
   }
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "format",
      title = "Link format",
      default = LinkFormat::Url
   )]
   format: LinkFormat,
   #[setting(
      key = "size",
      title = "Sticker size",
      default = StickerSize::Px160
   )]
   size:   StickerSize,
}

#[derive(Clone)]
struct Meta {
   name:        String,
   format_type: u64,
}

thread_local! {
   static HOOK: RefCell<Option<PickHook>> = const { RefCell::new(None) };
   static CACHE: RefCell<HashMap<u64, Meta>> = RefCell::new(HashMap::new());
}

async fn resolve(sticker: u64) -> Meta {
   if let Some(hit) = CACHE.with_borrow(|cache| cache.get(&sticker).cloned()) {
      return hit;
   }
   let mut meta = Meta {
      name:        "sticker".to_owned(),
      format_type: 1,
   };
   if let Ok(res) = get(format!("/stickers/{sticker}")).await
      && (200..300).contains(&res.status)
      && let Some(json) = Value::parse(&res.body)
   {
      if let Some(name) = json.get("name").and_then(|v| v.text())
         && !name.is_empty()
      {
         meta.name = name;
      }
      if let Some(kind) = json.get("format_type").and_then(|v| v.unsigned()) {
         meta.format_type = kind;
      }
   }
   CACHE.with_borrow_mut(|cache| {
      if cache.len() >= 500 {
         cache.clear();
      }
      cache.insert(sticker, meta.clone());
   });
   meta
}

fn sticker_url(id: u64, format_type: u64, size: u16) -> String {
   if format_type == 4 {
      format!("https://media.discordapp.net/stickers/{id}.gif?size={size}")
   } else {
      format!("https://media.discordapp.net/stickers/{id}.png?size={size}&quality=lossless")
   }
}

struct StickerPaste;

#[sunbird_sdk::plugin(
   platform: "desktop",
   settings: Options,
   grants: [discord_read, messages],
   description: "Puts picked stickers in the message box instead of sending them (Desktop)",
   version: "0.1.0",
   author: "SYNLiquify",
)]
impl Plugin for StickerPaste {
   async fn init() -> Result<(), String> {
      HOOK.set(Some(hook_sticker_picks(0)));
      Ok(())
   }

   fn sticker_picked(_tag: u32, sticker: u64, _place: Place) -> bool {
      defer(0, sticker);
      true
   }

   async fn deferred(_tag: u32, sticker: u64) {
      let options = Options::load();
      let meta = resolve(sticker).await;
      let url = sticker_url(sticker, meta.format_type, options.size.px());
      let text = match options.format {
         LinkFormat::Url => format!("{url} "),
         LinkFormat::Masked => {
            let safe: String = meta
               .name
               .chars()
               .filter(|&ch| ch != '[' && ch != ']')
               .collect();
            format!("[{safe}]({url}) ")
         },
      };
      if insert_composer(&text).is_err() {
         copy(text.trim_end());
         toast("Copied sticker link to clipboard");
      }
   }
}
