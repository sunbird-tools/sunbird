//! poo.wang's own address for a file on Litterbox. It gets the link alone, and
//! passes the file on to whoever opens the address.

use super::{
   failed,
   plain_link,
   poo_wang::json,
};
use crate::{
   FromJson,
   ToJson,
   sunbird::plugin::http::fetch_with_redirects,
};

const API: &str = poo_wang!("/api/relay");
/// What every address it gives starts with.
const SHOWN: &str = poo_wang!("/r/");

#[derive(sunbird_sdk::ToJson)]
struct Ask<'a> {
   url:  &'a str,
   name: &'a str,
   time: &'a str,
}

#[derive(sunbird_sdk::FromJson)]
struct Given {
   url: String,
}

/// `url` when it is an address of its own. The file's name is behind it, but
/// not from a site that is older than that.
fn address(url: &str) -> Option<String> {
   let Some((link, name)) = url.strip_prefix(SHOWN)?.split_once('/') else {
      return plain_link(url, SHOWN);
   };
   let encoded = !name.is_empty()
      && name
         .bytes()
         .all(|byte| byte.is_ascii_alphanumeric() || b"-_.~%".contains(&byte));
   plain_link(&format!("{SHOWN}{link}"), SHOWN)
      .filter(|_| encoded)
      .map(|_| url.to_owned())
}

/// The address that shows the file at `url`, or none when it gives none, which
/// leaves the file as it is. It tells of the file what its card says: its name,
/// and the `time` it is kept.
pub async fn shown(url: &str, name: &str, time: &str) -> Option<String> {
   let step = "have a file shown through poo.wang";
   let mut request = json(API, Ask { url, name, time }.to_json());
   request
      .headers
      .push(("X-Poo-Upload-Client".to_owned(), "native".to_owned()));
   let Ok(answer) = fetch_with_redirects(request, Vec::new()).await else {
      failed(step, "no answer");
      return None;
   };
   if !(200..300).contains(&answer.status) {
      failed(step, &format!("status {}", answer.status));
      return None;
   }
   Given::parse(&String::from_utf8_lossy(&answer.body)).and_then(|given| address(&given.url))
}
