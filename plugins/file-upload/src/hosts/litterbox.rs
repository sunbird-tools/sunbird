//! Litterbox, which keeps files for a few days without an account and takes one
//! in a single request. poo.wang shows them, as Discord draws no preview for
//! its own links.

use super::{
   Uploaded,
   failed,
   plain_link,
   relay,
   send,
};
use crate::{
   Host,
   Keep,
   job::Job,
   sunbird::plugin::{
      host::now,
      http::{
         BodyPart,
         FileRange,
         Method,
         Request,
      },
   },
};

const API: &str = "https://litterbox.catbox.moe/resources/internals/api.php";
/// What every link to a file starts with.
const FILES: &str = "https://litter.catbox.moe/";
const LARGEST: u64 = 1_000_000_000;

/// Its own name for how long `keep` is when it takes a file called `name` for
/// that long, none when it doesn't. Its FAQ says which types it takes from
/// nobody, and it can't take a file down once it is opened.
pub fn takes(name: &str, size: u64, keep: Keep) -> Option<&'static str> {
   let kind = name
      .rsplit_once('.')
      .map(|(_, kind)| kind.to_ascii_lowercase())
      .unwrap_or_default();
   if size > LARGEST
      || matches!(kind.as_str(), "exe" | "scr" | "cpl" | "jar")
      || kind.starts_with("doc")
   {
      return None;
   }
   match keep {
      Keep::Hour => Some("1h"),
      Keep::HalfDay => Some("12h"),
      Keep::Day => Some("24h"),
      Keep::ThreeDays => Some("72h"),
      Keep::FirstOpen => None,
   }
}

/// Uploads the job's file for `time`, like `24h`.
pub async fn upload(job: &Job, time: &str) -> Result<Uploaded, String> {
   let url = post(job, &[("reqtype", "fileupload"), ("time", time)]).await?;
   Ok(Uploaded {
      url:     relay::shown(&url, &job.title, time).await.unwrap_or(url),
      once:    false,
      fragile: false,
   })
}

/// Posts `fields` and the job's file as a form, and returns the link it answers
/// with.
async fn post(job: &Job, fields: &[(&str, &str)]) -> Result<String, String> {
   let step = "upload a file";
   // Nobody picks what is in the file to end the part early: that takes the
   // moment of the upload.
   let boundary = format!("----{:016x}", now().wrapping_mul(0x9E37_79B9_7F4A_7C15));
   let mut head = String::new();
   for (name, value) in fields {
      head += &format!(
         "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
      );
   }
   head += &format!(
      "--{boundary}\r\nContent-Disposition: form-data; name=\"fileToUpload\"; \
       filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n",
      job.name
   );
   let body = vec![
      BodyPart::Bytes(head.into_bytes()),
      BodyPart::File(FileRange {
         offset: 0,
         length: job.size,
      }),
      BodyPart::Bytes(format!("\r\n--{boundary}--\r\n").into_bytes()),
   ];
   let request = Request {
      method:  Method::Post,
      url:     API.to_owned(),
      headers: vec![
         (
            "Content-Type".to_owned(),
            format!("multipart/form-data; boundary={boundary}"),
         ),
         // It hangs up on a request without one. This one says nothing about
         // who uploads.
         ("User-Agent".to_owned(), "Mozilla/5.0".to_owned()),
      ],
      body:    None,
   };
   job.sends_from(0);
   // Never sent twice: it may have the file even when its answer got lost.
   let answer = send(Host::Litterbox, step, request, &job.file, body).await?;
   if !(200..300).contains(&answer.status) {
      failed(step, &format!("status {}", answer.status));
      return Err(format!(
         "Litterbox didn't take the file: status {}",
         answer.status
      ));
   }
   let answer = String::from_utf8_lossy(&answer.body);
   // Its refusals are plain text too, with the same status.
   plain_link(answer.trim_end_matches(['\r', '\n']), FILES).ok_or_else(|| {
      failed(step, "an answer without a link");
      "Litterbox didn't take the file".to_owned()
   })
}
