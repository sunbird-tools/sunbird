//! GIFs from Tenor, Giphy, or Klipy through Discord.

use crate::{
   Provider,
   library::{
      Gif,
      still,
   },
   sunbird::plugin::{
      discord::get,
      http::{
         Method,
         Request,
         fetch,
      },
      json::Value,
   },
};

// The keys gif-provider-switcher uses.
const TENOR_KEY: &str = "3Z0688EVWYKH";
const GIPHY_KEY: &str = "Gc7131jiJuvI7IdN0HZ1D7nh0ow5BU6g";
const LIMIT: usize = 40;

fn encode(text: &str) -> String {
   use std::fmt::Write as _;

   text.bytes().fold(String::new(), |mut out, byte| {
      if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
         out.push(char::from(byte));
      } else {
         let _ = write!(out, "%{byte:02X}");
      }
      out
   })
}

fn walk(value: &Value, path: &[&str]) -> Option<Value> {
   let (first, rest) = path.split_first()?;
   rest
      .iter()
      .try_fold(value.get(first)?, |at, key| at.get(key))
}

fn text(value: &Value, path: &[&str]) -> Option<String> {
   walk(value, path)?.text().filter(|text| !text.is_empty())
}

fn size(value: Option<Value>) -> u32 {
   value
      .and_then(|value| value.unsigned())
      .and_then(|size| u32::try_from(size).ok())
      .unwrap_or(0)
}

fn tenor(item: &Value) -> Option<Gif> {
   let media = item.get("media")?.items().into_iter().next()?;
   let small = media.get("tinygif").or_else(|| media.get("gif"))?;
   let mut sides = small.get("dims")?.items().into_iter();
   Some(Gif {
      url:    text(item, &["itemurl"])?,
      src:    text(&small, &["url"])?,
      title:  text(item, &["content_description"])
         .or_else(|| text(item, &["title"]))
         .unwrap_or_default(),
      width:  size(sides.next()),
      height: size(sides.next()),
   })
}

fn giphy(item: &Value) -> Option<Gif> {
   let small = walk(item, &["images", "fixed_width"])?;
   Some(Gif {
      url:    text(item, &["url"])?,
      src:    text(&small, &["url"])?,
      title:  text(item, &["title"]).unwrap_or_default(),
      width:  size(small.get("width")),
      height: size(small.get("height")),
   })
}

fn klipy(item: &Value) -> Option<Gif> {
   Some(Gif {
      url:    text(item, &["url"])?,
      src:    still(&text(item, &["src"]).or_else(|| text(item, &["gif_src"]))?),
      title:  text(item, &["title"]).unwrap_or_default(),
      width:  size(item.get("width")),
      height: size(item.get("height")),
   })
}

async fn body(url: String) -> Result<Value, String> {
   let response = fetch(Request {
      method: Method::Get,
      url,
      headers: Vec::new(),
      body: None,
   })
   .await
   .map_err(|err| format!("{err:?}"))?;
   if !(200..300).contains(&response.status) {
      return Err(format!("status {}", response.status));
   }
   String::from_utf8(response.body)
      .ok()
      .and_then(|text| Value::parse(&text))
      .ok_or_else(|| "not JSON".to_owned())
}

/// What `provider` has for `query`, or what is popular there without one.
pub async fn find(provider: Provider, query: &str) -> Result<Vec<Gif>, String> {
   let q = encode(query);
   let (found, read): (Value, fn(&Value) -> Option<Gif>) = match provider {
      Provider::Tenor => {
         let path = if q.is_empty() {
            "trending?".to_owned()
         } else {
            format!("search?q={q}&")
         };
         let url = format!("https://api.tenor.com/v1/{path}key={TENOR_KEY}&limit={LIMIT}");
         (body(url).await?.get("results").ok_or("no results")?, tenor)
      },
      Provider::Giphy => {
         let path = if q.is_empty() {
            "trending?".to_owned()
         } else {
            format!("search?q={q}&")
         };
         let url = format!("https://api.giphy.com/v1/gifs/{path}api_key={GIPHY_KEY}&limit={LIMIT}");
         (body(url).await?.get("data").ok_or("no data")?, giphy)
      },
      Provider::Klipy => {
         let path = if q.is_empty() {
            "trending-gifs?".to_owned()
         } else {
            format!("search?q={q}&")
         };
         let path = format!("/gifs/{path}media_format=webp&provider=klipy&locale=en-US");
         let response = get(path).await.map_err(|err| format!("{err:?}"))?;
         if response.status != 200 {
            return Err(format!("status {}", response.status));
         }
         (Value::parse(&response.body).ok_or("not JSON")?, klipy)
      },
   };
   Ok(found.items().iter().filter_map(read).collect())
}
