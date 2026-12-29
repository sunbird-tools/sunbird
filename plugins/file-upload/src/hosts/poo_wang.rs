//! poo.wang without an account, where an internet address has a daily share and
//! nothing is kept past 3 days. It says how large a file may be when asked to
//! take one.

use super::{
   Uploaded,
   failed,
   media_type,
   no_answer,
   plain_link,
   send,
};
use crate::{
   FromJson,
   Host,
   Keep,
   Options,
   ToJson,
   job::Job,
   sunbird::plugin::{
      file_picker::PickedFile,
      host::sleep,
      http::{
         BodyPart,
         FileRange,
         Method,
         Request,
         Response,
         fetch_with_redirects,
      },
   },
};

const UPLOADS: &str = poo_wang!("/api/upload/session");
/// What every link to an uploaded file starts with.
const FILES: &str = poo_wang!("/f/");

#[derive(sunbird_sdk::ToJson)]
struct Start<'a> {
   name:      &'a str,
   #[json(rename = "type")]
   kind:      &'a str,
   size:      u64,
   #[json(rename = "burnMode")]
   burn_mode: &'a str,
}

/// Its own name for how long to keep a file, all it takes without an account.
const fn burn_mode(keep: Keep) -> &'static str {
   match keep {
      Keep::Hour => "Burn after 1 hour",
      Keep::HalfDay => "Burn after 12 hours",
      Keep::Day => "Burn after 24 hours",
      Keep::ThreeDays => "Burn after 72 hours",
      Keep::FirstOpen => "Burn after first read",
   }
}

/// An upload it takes in parts of `part_size` bytes, the last shorter.
#[derive(sunbird_sdk::FromJson)]
struct Session {
   token:     String,
   #[json(rename = "partSize")]
   part_size: u64,
}

#[derive(sunbird_sdk::FromJson)]
struct Part {
   receipt: String,
}

#[derive(sunbird_sdk::ToJson)]
struct Finish<'a> {
   token:    &'a str,
   receipts: &'a [String],
}

#[derive(sunbird_sdk::FromJson)]
struct Finished {
   files: Vec<Stored>,
}

#[derive(sunbird_sdk::FromJson)]
struct Stored {
   url:         String,
   /// Whether a preview leaves a file that can be opened once. Only a site that
   /// sees to that says so.
   previewable: Option<bool>,
}

#[derive(Default, sunbird_sdk::FromJson)]
struct Refusal {
   error: Option<String>,
}

/// The body of an answer that took the request, else its status, 0 without
/// one, and what to tell the user.
fn taken(step: &str, answer: Result<Response, String>) -> Result<String, (u16, String)> {
   let answer = answer.map_err(|why| (0, why))?;
   let body = String::from_utf8_lossy(&answer.body).into_owned();
   if (200..300).contains(&answer.status) {
      return Ok(body);
   }
   failed(step, &format!("status {}", answer.status));
   let why = Refusal::parse(&body)
      .and_then(|refusal| refusal.error)
      .unwrap_or_else(|| format!("status {}", answer.status));
   Err((
      answer.status,
      format!("poo.wang didn't take the file: {why}"),
   ))
}

async fn ask(step: &str, request: Request) -> Result<String, (u16, String)> {
   let answer = fetch_with_redirects(request, Vec::new())
      .await
      .map_err(|err| no_answer(Host::PooWang, step, &err));
   taken(step, answer)
}

/// Asks what it can be sent again up to three times while it is busy or out of
/// reach.
async fn insist(
   mut attempt: impl AsyncFnMut() -> Result<String, (u16, String)>,
) -> Result<String, String> {
   let mut wait = 1000;
   loop {
      match attempt().await {
         Err((0 | 429 | 500.., _)) if wait <= 2000 => {
            sleep(wait).await;
            wait *= 2;
         },
         // It answers a file it already has with no link.
         Err((409, _)) if wait > 1000 => {
            return Err("poo.wang has the file, but its answer with the link got lost".to_owned());
         },
         answer => return answer.map_err(|(_, why)| why),
      }
   }
}

pub fn json(url: &str, body: String) -> Request {
   Request {
      method:  Method::Post,
      url:     url.to_owned(),
      headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
      body:    Some(body.into_bytes()),
   }
}

async fn send_part(
   file: &PickedFile,
   token: &str,
   index: usize,
   range: FileRange,
) -> Result<String, (u16, String)> {
   let step = "upload a part";
   let request = Request {
      method:  Method::Put,
      url:     format!("{UPLOADS}/part?index={index}"),
      headers: vec![
         (
            "Content-Type".to_owned(),
            "application/octet-stream".to_owned(),
         ),
         ("X-Upload-Session".to_owned(), token.to_owned()),
      ],
      body:    None,
   };
   let sent = send(Host::PooWang, step, request, file, vec![BodyPart::File(
      range,
   )])
   .await;
   taken(step, sent)
}

pub async fn upload(job: &Job, options: &Options) -> Result<Uploaded, String> {
   let odd = || "poo.wang answered with something else".to_owned();
   let start = Start {
      name:      &job.name,
      // It serves a picture as this says, and Discord shows none without it.
      kind:      media_type(&job.name),
      size:      job.size,
      burn_mode: burn_mode(options.keep),
   };
   let mut start = json(UPLOADS, start.to_json());
   // What stands in for an account. With an Origin or a cookie it would take
   // this for a browser and refuse.
   start
      .headers
      .push(("X-Poo-Upload-Client".to_owned(), "native".to_owned()));
   // Never sent twice, since each start uses up one of the day's uploads.
   let session = ask("start an upload", start)
      .await
      .map_err(|(status, why)| {
         if status == 429 {
            why + " Everyone on your internet address shares it, and it starts over at midnight UTC"
         } else {
            why
         }
      })?;
   let session = Session::parse(&session)
      .filter(|session| session.part_size > 0)
      .ok_or_else(odd)?;

   let mut receipts = Vec::new();
   let mut offset = 0;
   while offset < job.size {
      let length = session.part_size.min(job.size - offset);
      let index = receipts.len();
      job.sends_from(offset);
      let answer = insist(async || {
         let range = FileRange { offset, length };
         send_part(&job.file, &session.token, index, range).await
      })
      .await?;
      receipts.push(Part::parse(&answer).ok_or_else(odd)?.receipt);
      offset += length;
   }
   job.finishes();

   let finish = Finish {
      token:    &session.token,
      receipts: &receipts,
   }
   .to_json();
   let url = format!("{UPLOADS}/complete");
   let answer = insist(async || ask("finish an upload", json(&url, finish.clone())).await).await?;
   let stored = Finished::parse(&answer)
      .and_then(|finished| finished.files.into_iter().next())
      .ok_or_else(odd)?;
   let once = options.keep == Keep::FirstOpen;
   Ok(Uploaded {
      url: plain_link(&stored.url, FILES).ok_or_else(odd)?,
      once,
      fragile: once && stored.previewable != Some(true),
   })
}
