//! The sites files go to. A new one is a module with an `upload`, a [`Host`]
//! and a line in each function below.

/// `$path` on poo.wang, whose address is only here.
macro_rules! poo_wang {
   ($path:literal) => {
      concat!("https://poo.wang", $path)
   };
}

mod litterbox;
mod poo_wang;
mod relay;

use crate::{
   Host,
   Options,
   job::Job,
   sunbird::plugin::{
      file_picker::PickedFile,
      http::{
         BodyPart,
         FetchError,
         Request,
         Response,
         send_file,
      },
      log::{
         Level,
         write as log_write,
      },
   },
};

/// A file that is on a host.
pub struct Uploaded {
   pub url:     String,
   /// Opening the link once takes the file down.
   pub once:    bool,
   /// So does Discord's look at it for a preview.
   pub fragile: bool,
}

impl Host {
   pub const ALL: [Self; 2] = [Self::Litterbox, Self::PooWang];

   /// What the user picks it by.
   pub const fn name(self) -> &'static str {
      match self {
         Self::Litterbox => "poo.wang (via Litterbox)",
         Self::PooWang => "poo.wang (direct)",
      }
   }

   /// Who gets the file.
   const fn site(self) -> &'static str {
      match self {
         Self::Litterbox => "Litterbox",
         Self::PooWang => "poo.wang",
      }
   }

   /// Uploads the job's file, else says what to tell the user. poo.wang takes
   /// what Litterbox doesn't.
   pub async fn upload(self, job: &Job, options: &Options) -> Result<Uploaded, String> {
      let mut refused = None;
      if self == Self::Litterbox
         && let Some(time) = litterbox::takes(&job.name, job.size, options.keep)
      {
         job.goes_to(Self::Litterbox);
         match litterbox::upload(job, time).await {
            Ok(uploaded) => return Ok(uploaded),
            Err(why) => refused = Some(why),
         }
      }
      job.goes_to(Self::PooWang);
      poo_wang::upload(job, options).await.map_err(|why| {
         match refused {
            Some(refused) => format!("{refused}. {why}"),
            None => why,
         }
      })
   }
}

fn extension(name: &str) -> Option<String> {
   let (_, extension) = name.rsplit_once('.')?;
   Some(extension.to_ascii_lowercase())
}

/// The media type of a picture, video or sound by how the name ends, empty for
/// anything else.
fn media_type(name: &str) -> &'static str {
   match extension(name).as_deref() {
      Some("avif") => "image/avif",
      Some("bmp") => "image/bmp",
      Some("gif") => "image/gif",
      Some("ico") => "image/x-icon",
      Some("jpeg" | "jpg") => "image/jpeg",
      Some("png") => "image/png",
      Some("svg") => "image/svg+xml",
      Some("webp") => "image/webp",
      Some("m4v") => "video/x-m4v",
      Some("mov") => "video/quicktime",
      Some("mp4") => "video/mp4",
      Some("webm") => "video/webm",
      Some("m4a") => "audio/mp4",
      Some("mp3") => "audio/mpeg",
      Some("ogg") => "audio/ogg",
      Some("wav") => "audio/wav",
      _ => "",
   }
}

/// Whether Discord draws a picture for a link to the file and hides the link,
/// by how the name ends.
pub fn is_picture(name: &str) -> bool {
   extension(name)
      .is_some_and(|kind| ["avif", "gif", "jpeg", "jpg", "png", "webp"].contains(&kind.as_str()))
}

/// `url` when it is `start` and one plain name after it. It goes into a message
/// as it is, so nothing else does.
fn plain_link(url: &str, start: &str) -> Option<String> {
   let name = url.strip_prefix(start)?;
   let plain = name.starts_with(|first: char| first.is_ascii_alphanumeric())
      && name
         .bytes()
         .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte));
   plain.then(|| url.to_owned())
}

/// Logs that `step` failed. `what` must not quote a request or an answer: the
/// log holds no names or links.
pub fn failed(step: &str, what: &str) {
   log_write(Level::Warn, &format!("could not {step}: {what}"));
}

/// `host`'s answer to `request` with `body` read from `file`, else that none
/// came. No redirect is followed, which would hand the file to another site.
async fn send(
   host: Host,
   step: &str,
   request: Request,
   file: &PickedFile,
   body: Vec<BodyPart>,
) -> Result<Response, String> {
   send_file(request, file, body)
      .await
      .map_err(|err| no_answer(host, step, &err))
}

/// What to tell the user when `host` never answered.
fn no_answer(host: Host, step: &str, err: &FetchError) -> String {
   failed(step, match err {
      FetchError::TooLarge => "an answer too large",
      _ => "no answer",
   });
   format!("Couldn't reach {}", host.site())
}
