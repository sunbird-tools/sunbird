//! `/clip` sends an MP4 as a Discord clip: it reserves an upload, puts the file
//! there, then posts the message that uses it.

use std::{
   cell::RefCell,
   collections::VecDeque,
};

use sunbird::plugin::{
   commands::{
      Command,
      CommandOption,
      CommandShape,
      File,
      Invocation,
      OptionKind,
      OptionValue,
      Outcome,
      declare_command,
   },
   discord::{
      RequestError,
      Response,
   },
   discord_write::{
      Write,
      WriteMethod,
      send_as,
   },
   host::{
      current_user,
      defer,
      now,
   },
   http::{
      Method,
      Request,
      fetch,
   },
   log::{
      Level,
      write as log_write,
   },
   types::Place,
   ui::toast,
};

use sunbird_sdk::clip::{
   MP4,
   MarkerPlacement,
   is_mp4,
   segment,
   stamp_mp4,
   timestamp,
};

/// What the host's file picker stops at.
const LARGEST_MIB: usize = 25;

#[derive(sunbird_sdk::ToJson)]
struct Reservation<'a> {
   files: Vec<Reserved<'a>>,
}

#[derive(sunbird_sdk::ToJson)]
struct Reserved<'a> {
   filename:              &'a str,
   file_size:             usize,
   is_clip:               bool,
   original_content_type: &'a str,
}

#[derive(sunbird_sdk::FromJson)]
struct Slots {
   attachments: Vec<Slot>,
}

/// Where Discord takes a reserved upload, and its name for it.
#[derive(sunbird_sdk::FromJson)]
struct Slot {
   upload_url:      String,
   upload_filename: String,
}

#[derive(sunbird_sdk::ToJson)]
struct Message<'a> {
   content:     &'a str,
   attachments: Vec<Clip<'a>>,
}

#[derive(sunbird_sdk::ToJson)]
struct Clip<'a> {
   id:                   &'a str,
   filename:             &'a str,
   uploaded_filename:    &'a str,
   #[json(skip_if_none)]
   title:                Option<String>,
   is_clip:              bool,
   clip_created_at:      String,
   clip_participant_ids: Vec<String>,
}

#[derive(sunbird_sdk::FromJson)]
struct Refusal {
   code:    u32,
   message: String,
}

/// A file for `channel`, sent as account `me`.
struct Picked {
   file:    File,
   title:   Option<String>,
   channel: u64,
   me:      u64,
}

thread_local! {
   static COMMAND: RefCell<Option<Command>> = const { RefCell::new(None) };
   /// What `deferred` has yet to send.
   static PICKED: RefCell<VecDeque<Picked>> = const { RefCell::new(VecDeque::new()) };
   /// The accounts a clip is uploading for. An upload outlasts a switch to
   /// another account, which can send its own meanwhile.
   static UPLOADING: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

/// The body of an answer that took the request, else why Discord didn't.
fn accepted(response: Response) -> Result<String, String> {
   if (200..300).contains(&response.status) {
      return Ok(response.body);
   }
   Err(match Refusal::parse(&response.body) {
      Some(Refusal { code: 50174, .. }) => {
         "Discord says this is not a valid clip. Re-encode it to H.264 video with AAC audio and \
          try again"
            .to_owned()
      },
      Some(Refusal { code: 40005, .. }) => {
         "The file is over Discord's own size limit for you here".to_owned()
      },
      Some(Refusal {
         code: 50001 | 50013,
         ..
      }) => "You aren't allowed to send files in this channel".to_owned(),
      Some(refusal) => format!("Discord refused the clip: {}", refusal.message),
      None => format!("Discord refused the clip ({})", response.status),
   })
}

/// Marks the account in front as uploading and returns it, else says why `file`
/// can't go out.
fn start(file: &File) -> Result<u64, String> {
   let me = current_user().ok_or("Discord has not signed in yet")?;
   if file.bytes.len() > LARGEST_MIB << 20 {
      return Err(format!(
         "{} is over {LARGEST_MIB} MiB, the most /clip takes",
         file.filename
      ));
   }
   if !is_mp4(&file.bytes) {
      return Err(format!("{} is not an MP4", file.filename));
   }
   if UPLOADING.with_borrow(|uploading| uploading.contains(&me)) {
      return Err("A clip is still uploading, so this one was not sent".to_owned());
   }
   UPLOADING.with_borrow_mut(|uploading| uploading.push(me));
   Ok(me)
}

/// Has Discord reserve an upload of account `me` for `file`.
async fn reserve(file: &File, channel: u64, me: u64) -> Result<Slot, String> {
   let reservation = Reservation {
      files: vec![Reserved {
         filename:              &file.filename,
         file_size:             file.bytes.len(),
         is_clip:               true,
         original_content_type: MP4,
      }],
   };
   let slots = send_as(me, Write {
      method: WriteMethod::Post,
      path:   format!("/channels/{channel}/attachments"),
      body:   Some(reservation.to_json()),
   })
   .await
   .map_err(|err| {
      match err {
         RequestError::NoSessionYet => {
            "Discord has no session for this account, so nothing was sent"
         },
         _ => "Could not reach Discord",
      }
      .to_owned()
   })
   .and_then(accepted)?;
   Slots::parse(&slots)
      .and_then(|slots| slots.attachments.into_iter().next())
      .ok_or_else(|| "Discord gave the clip no place to upload to".to_owned())
}

/// Sends a clip [`start`] let through, telling the user when the upload starts
/// and what went wrong.
async fn send_clip(picked: Picked) {
   let Picked {
      mut file,
      title,
      channel,
      me,
   } = picked;
   stamp_mp4(&mut file.bytes, MarkerPlacement::Anywhere);
   let (sent, slot) = match reserve(&file, channel, me).await {
      Ok(slot) => {
         toast(&format!("Uploading {}", file.filename));
         let sent = deliver(file, title, &slot, channel, me).await;
         (sent, Some(slot))
      },
      Err(why) => (Err(why), None),
   };
   UPLOADING.with_borrow_mut(|uploading| uploading.retain(|&account| account != me));
   let Err(why) = sent else {
      return;
   };
   // Told before the cleanup, which a dead network can hold for 30 seconds.
   toast(&why);
   if let Some(slot) = slot {
      // An upload no message uses is the client's to delete
      // (<https://docs.discord.food/topics/cloud-uploads#delete-attachment>).
      match send_as(me, Write {
         method: WriteMethod::Delete,
         path:   format!("/attachments/{}", segment(&slot.upload_filename)),
         body:   None,
      })
      .await
      {
         Ok(response) if (200..300).contains(&response.status) || response.status == 404 => {},
         Ok(response) => {
            log_write(
               Level::Warn,
               &format!(
                  "clip-upload: failed to delete unused upload (status {})",
                  response.status
               ),
            );
         },
         Err(_) => {
            log_write(
               Level::Warn,
               "clip-upload: failed to delete unused upload (request failed)",
            );
         },
      }
   }
}

/// Uploads `file` to `slot`, then posts the message that uses it.
async fn deliver(
   file: File,
   title: Option<String>,
   slot: &Slot,
   channel: u64,
   me: u64,
) -> Result<(), String> {
   let put = fetch(Request {
      method:  Method::Put,
      url:     slot.upload_url.clone(),
      headers: vec![("Content-Type".to_owned(), MP4.to_owned())],
      body:    Some(file.bytes),
   })
   .await;
   match put {
      Ok(response) if (200..300).contains(&response.status) => {},
      Ok(response) => {
         return Err(format!(
            "The upload failed ({}), so nothing was sent",
            response.status
         ));
      },
      // The error quotes the upload URL, which lets anyone write to it.
      Err(_) => return Err("The upload failed, so nothing was sent".to_owned()),
   }
   let message = Message {
      content:     "",
      attachments: vec![Clip {
         id: "0",
         filename: &file.filename,
         uploaded_filename: &slot.upload_filename,
         title,
         is_clip: true,
         // The picker hands over no date.
         clip_created_at: timestamp(now()),
         // Only who sends it, since the file doesn't say who else is in it.
         clip_participant_ids: vec![me.to_string()],
      }],
   };
   let body = message.to_json();
   // The user may have another account in front by now.
   send_as(me, Write {
      method: WriteMethod::Post,
      path:   format!("/channels/{channel}/messages"),
      body:   Some(body),
   })
   .await
   .map_err(|err| {
      match err {
         RequestError::NoSessionYet => "You signed out during the upload, so nothing was sent",
         _ => "Discord didn't answer, so check whether the clip is there before trying again",
      }
      .to_owned()
   })
   .and_then(accepted)
   .map(drop)
}

struct ClipUpload;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [discord_write, http],
   description: "Sends an MP4 of up to 25 MiB as a Discord clip with /clip, opening a file picker \
                 when run (Desktop)",
   version: "0.2.0",
   // The first release that sends as an account that is not in front.
   min_sunbird: "2026.12.25.1603",
   author: "DarkPhilosophy",
)]
impl Plugin for ClipUpload {
   async fn init() -> Result<(), String> {
      let command = declare_command(
         0,
         "clip",
         "Opens a file picker to send an MP4 as a clip",
         None,
         &CommandShape::Options(vec![
            CommandOption {
               name: "clip".to_owned(),
               description: format!("An MP4 of up to {LARGEST_MIB} MiB"),
               kind: OptionKind::Attachment,
               required: true,
               ..Default::default()
            },
            CommandOption {
               name: "title".to_owned(),
               description: "Optional clip title (a file picker opens when you send /clip)"
                  .to_owned(),
               max_length: Some(1024),
               ..Default::default()
            },
         ]),
      )
      .map_err(|err| format!("no /clip: {err:?}"))?;
      COMMAND.set(Some(command));
      Ok(())
   }

   async fn invoked(_tag: u32, invocation: Invocation, place: Place) -> Outcome {
      let (mut file, mut title) = (None, None);
      for argument in invocation.arguments {
         match argument.value {
            OptionValue::Attachment(picked) => file = Some(picked),
            OptionValue::Text(typed) => {
               let trimmed = typed.trim();
               if !trimmed.is_empty() {
                  title = Some(trimmed.to_owned());
               }
            },
            _ => {},
         }
      }
      let Some(channel) = place.channel else {
         return Outcome::Reply("Open a channel to send a clip in".to_owned());
      };
      let Some(file) = file else {
         return Outcome::Reply("Pick an MP4 to send as a clip".to_owned());
      };
      // Checked before the command returns: by the time `deferred` runs, the
      // upload that should stop this one may have ended.
      let me = match start(&file) {
         Ok(me) => me,
         Err(why) => return Outcome::Reply(why),
      };
      let picked = Picked {
         file,
         title,
         channel,
         me,
      };
      PICKED.with_borrow_mut(|waiting| waiting.push_back(picked));
      // JavaScript plugins stand still until a command returns, so the upload
      // starts after this one has.
      defer(0, 0);
      Outcome::None
   }

   async fn deferred(_tag: u32, _id: u64) {
      if let Some(picked) = PICKED.with_borrow_mut(VecDeque::pop_front) {
         send_clip(picked).await;
      }
   }
}
