// vencord's AddAttachments but for sunbird, og by lumap
// https://github.com/Vendicated/Vencord/tree/main/src/plugins/addAttachments

use std::cell::{
   Cell,
   RefCell,
};

use sunbird::plugin::{
   commands::{
      PickedFile,
      pick_file,
   },
   discord::get,
   discord_write::{
      Write,
      WriteMethod,
      send,
   },
   entities::{
      Message,
      MessageFlags,
   },
   host::current_user,
   http::{
      BodyPart,
      FileRange,
      Method,
      Request,
      send_file,
   },
   json::Value,
   types::Icon,
   ui::{
      Action,
      Choice,
      MessageAction,
      add_edit_button,
      toast,
   },
};
use sunbird_sdk::{
   FromJson,
   ToJson,
};

// discord says 10 files max, dont ask me why
const MAX: usize = 10;
const PLUS: &str = concat!(
   r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#000" d=""##,
   "M13 3a1 1 0 1 0-2 0v8H3a1 1 0 1 0 0 2h8v8a1 1 0 1 0 2 0v-8h8a1 1 0 1 0 0-2h-8V3Z",
   r##""/></svg>"##,
);

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Add,
}

#[derive(FromJson)]
struct Posted {
   id:          String,
   attachments: Vec<Old>,
}

#[derive(FromJson)]
struct Old {
   id: String,
}

#[derive(ToJson)]
struct Ask {
   files: Vec<Wanted>,
}

#[derive(ToJson)]
struct Wanted {
   id:                    String,
   filename:              String,
   file_size:             u64,
   original_content_type: &'static str,
}

#[derive(FromJson)]
struct Slots {
   attachments: Vec<Slot>,
}

#[derive(FromJson)]
struct Slot {
   upload_url:      String,
   upload_filename: String,
}

#[derive(ToJson)]
struct Edit {
   attachments: Vec<Attached>,
}

// old files are just the id, new ones need the rest
#[derive(Default, ToJson)]
struct Attached {
   id:                String,
   #[json(skip_if_none)]
   filename:          Option<String>,
   #[json(skip_if_none)]
   uploaded_filename: Option<String>,
}

thread_local! {
   // drop this and the button is gone
   static BUTTON: RefCell<Option<Action>> = const { RefCell::new(None) };
   // one at a time, two at once and the second one eats the first
   static BUSY: Cell<bool> = const { Cell::new(false) };
}

// google throws a 403 if this shit doesnt match what we told discord
fn kind(name: &str) -> &'static str {
   let ext = name.rsplit('.').next().unwrap_or_default();
   match ext.to_ascii_lowercase().as_str() {
      "png" => "image/png",
      "jpg" | "jpeg" => "image/jpeg",
      "gif" => "image/gif",
      "webp" => "image/webp",
      "mp4" => "video/mp4",
      "mov" => "video/quicktime",
      "webm" => "video/webm",
      "mp3" => "audio/mpeg",
      "ogg" => "audio/ogg",
      "wav" => "audio/wav",
      "txt" => "text/plain",
      "pdf" => "application/pdf",
      _ => "application/octet-stream",
   }
}

fn ok(status: u16) -> Result<(), String> {
   if (200..300).contains(&status) {
      Ok(())
   } else {
      Err(format!("discord said {status}"))
   }
}

async fn write(method: WriteMethod, path: String, body: String) -> Result<Option<Value>, String> {
   let body = Some(body);
   let res = send(Write { method, path, body })
      .await
      .map_err(|e| format!("{e:?}"))?;
   ok(res.status)?;
   Ok(Value::parse(&res.body))
}

// whats on the message rn, u cant ask for just one so its a list of 1
async fn old_files(channel: u64, message: u64) -> Result<Vec<Old>, String> {
   let res = get(format!(
      "/channels/{channel}/messages?around={message}&limit=1"
   ))
   .await
   .map_err(|e| format!("{e:?}"))?;
   ok(res.status)?;
   Value::parse(&res.body)
      .and_then(Vec::<Posted>::from_json)
      .and_then(|list| list.into_iter().find(|m| m.id == message.to_string()))
      .map(|m| m.attachments)
      .ok_or_else(|| "the message is gone".to_owned())
}

async fn upload(file: &PickedFile, url: String) -> Result<(), String> {
   let request = Request {
      method: Method::Put,
      url,
      headers: vec![("Content-Type".to_owned(), kind(&file.name()).to_owned())],
      body: None,
   };
   let all = BodyPart::File(FileRange {
      offset: 0,
      length: file.size(),
   });
   // dont show the real error, the link in it lets anyone upload there
   let res = send_file(request, file, vec![all])
      .await
      .map_err(|_| "the upload died")?;
   ok(res.status)
}

async fn attach(channel: u64, message: u64, files: &[PickedFile]) -> Result<(), String> {
   let old = old_files(channel, message).await?;
   if old.len() + files.len() > MAX {
      return Err("thats over 10 files".to_owned());
   }
   let ask = Ask {
      files: files
         .iter()
         .enumerate()
         .map(|(i, file)| {
            Wanted {
               id:                    i.to_string(),
               filename:              file.name(),
               file_size:             file.size(),
               original_content_type: kind(&file.name()),
            }
         })
         .collect(),
   };
   let slots = write(
      WriteMethod::Post,
      format!("/channels/{channel}/attachments"),
      ask.to_json(),
   )
   .await?
   .and_then(Slots::from_json)
   .map(|slots| slots.attachments)
   .filter(|slots| slots.len() == files.len())
   .ok_or("discord sent junk")?;

   // this swaps the whole list so the old files gotta come too or theyre fucked
   let mut attachments = old
      .into_iter()
      .map(|old| {
         Attached {
            id: old.id,
            ..Attached::default()
         }
      })
      .collect::<Vec<_>>();
   for (i, (file, slot)) in files.iter().zip(slots).enumerate() {
      upload(file, slot.upload_url).await?;
      attachments.push(Attached {
         id:                i.to_string(),
         filename:          Some(file.name()),
         uploaded_filename: Some(slot.upload_filename),
      });
   }
   write(
      WriteMethod::Patch,
      format!("/channels/{channel}/messages/{message}"),
      Edit { attachments }.to_json(),
   )
   .await?;
   Ok(())
}

// pasted files if there are any, otherwise go pick one
async fn add(channel: u64, message: u64) -> Result<(), String> {
   let pasted = BUTTON.with_borrow(|button| button.as_ref().map(Action::pasted));
   let mut files = pasted.transpose()?.unwrap_or_default();
   if files.is_empty() {
      files.extend(pick_file().await?);
   }
   if files.is_empty() {
      return Ok(());
   }
   if BUSY.replace(true) {
      return Err("still doing the last one, try again in a sec".to_owned());
   }
   let done = attach(channel, message, &files).await;
   BUSY.set(false);
   done
}

struct AddAttachments;

#[sunbird_sdk::plugin(
   tags: Hook,
   grants: [discord_write, http],
   description: "Adds attachments to messages you already sent, with the + in the edit box or by pasting",
   version: "1.0.0",
   platform: "desktop",
   author: "proimpacts",
)]
impl Plugin for AddAttachments {
   async fn init() -> Result<(), String> {
      let button = add_edit_button(Hook::Add.into(), &MessageAction {
         row:         Choice {
            label:  "Add Attachments".to_owned(),
            icon:   Some(Icon::Svg(PLUS.to_owned())),
            danger: false,
         },
         priority:    0,
         conditional: true,
         children:    vec![],
      })
      .map_err(|e| e.name().to_owned())?;
      button.take_pastes().map_err(|e| e.name().to_owned())?;
      BUTTON.set(Some(button));
      Ok(())
   }

   // voice messages break if u edit them so no button there
   fn action_visible(_tag: Hook, message: &Message) -> bool {
      let me = current_user();
      me.is_some()
         && message.author().and_then(|a| a.id()) == me
         && !message.flags().contains(MessageFlags::IS_VOICE_MESSAGE)
         && message.attachments().len() < MAX
   }

   // the file showing up is the success message, so only cry when it breaks
   async fn message_action(_tag: Hook, _child: Option<u32>, message: &Message) {
      if let (Some(channel), Some(id)) = (message.channel(), message.id())
         && let Err(why) = add(channel, id).await
      {
         toast(&format!("Couldn't add it: {why}"));
      }
   }
}
