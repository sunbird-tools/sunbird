use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::HashSet,
};

use exports::sunbird::plugin::ui_handler::Event;
use sunbird::plugin::{
   discord::get,
   entities::Message,
   host::{
      now,
      sleep,
   },
   json::{
      Kind as JsonKind,
      Value,
   },
   log::{
      Level,
      write,
   },
   ui::{
      Action,
      Align,
      Button,
      ButtonStyle,
      Choice,
      Component,
      MessageAction,
      Mounted,
      Node,
      Space,
      Stack,
      Text,
      TextStyle,
      add_message_action,
      copy,
      open_page,
      toast,
   },
};

const DEFAULT_CHAT_MESSAGES: usize = 2_000;
const MAX_CHAT_MESSAGES: usize = 15_000;
const PAGE_LIMIT: usize = 100;
const PAGE_DELAY_MS: u32 = 250;

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum ExportFormat {
   #[choice(value = "text", label = "Text")]
   Text,
   #[choice(value = "json", label = "JSON")]
   Json,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "howToUse",
      title = "How to use",
      description = "Open a message menu → Export Messages to copy a message or full chat as text \
                     or JSON.",
      default = "Exporting over 2,000 messages as JSON is not recommended. Large exports can use \
                 substantial memory and may slow or freeze Discord. Do this at your own risk."
   )]
   how_to_use: String,

   #[setting(
      key = "defaultFormat",
      title = "Default export format",
      description = "Used when Export Messages is pressed directly or on clients without submenu support.",
      default = ExportFormat::Text
   )]
   default_format: ExportFormat,

   #[setting(
      key = "maxMessages",
      title = "Max messages per chat",
      description = "Maximum messages exported per chat. Default 2,000; range 1–15,000.",
      default = 2_000.0
   )]
   max_messages: f64,

   #[setting(
      key = "includeMetadata",
      title = "Include timestamps & edited status",
      description = "Include message timestamps and edit markers in text exports.",
      default = true
   )]
   include_metadata: bool,

   #[setting(
      key = "includeAttachmentsAndEmbeds",
      title = "Include attachments & embeds",
      description = "Append attachment filenames/URLs and embed titles/URLs in text exports.",
      default = true
   )]
   include_attachments_and_embeds: bool,

   #[setting(
      key = "showPreviewSheet",
      title = "Show export window after exporting",
      description = "Open a preview page with a button to copy all exported messages again.",
      default = true
   )]
   show_preview_sheet: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Export,
   Preview,
   CopyAll,
}

struct PreviewPage {
   _mounted:      Mounted,
   output:        String,
   message_count: usize,
}

thread_local! {
   static ACTION: RefCell<Option<Action>> = const { RefCell::new(None) };
   static PAGE: RefCell<Option<PreviewPage>> = const { RefCell::new(None) };
   static BUSY: Cell<bool> = const { Cell::new(false) };
}

#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_sign_loss,
   reason = "The value is clamped to the 1..=15,000 range before conversion"
)]
fn max_messages(options: &Options) -> usize {
   if !options.max_messages.is_finite() {
      return DEFAULT_CHAT_MESSAGES;
   }

   let rounded = options.max_messages.round().clamp(1.0, 15_000.0);
   rounded as usize
}

fn text_field(value: &Value, key: &str) -> Option<String> {
   value
      .get(key)
      .and_then(|field| field.text())
      .filter(|text| !text.is_empty())
}

fn format_author(message: &Value) -> String {
   let Some(author) = message.get("author") else {
      return "@unknown".to_owned();
   };

   let global_name = text_field(&author, "global_name");
   let username = text_field(&author, "username");

   match (global_name, username) {
      (Some(global), Some(username)) => format!("{global} (@{username})"),
      (Some(global), None) => global,
      (None, Some(username)) => format!("@{username}"),
      (None, None) => "@unknown".to_owned(),
   }
}

fn format_message_text(message: &Value, options: &Options) -> String {
   let author = format_author(message);
   let timestamp = text_field(message, "timestamp");

   let header = if options.include_metadata {
      timestamp.map_or_else(
         || format!("{author}:"),
         |timestamp| format!("[{timestamp}] {author}:"),
      )
   } else {
      format!("{author}:")
   };

   let mut lines = vec![header];

   if let Some(content) = text_field(message, "content") {
      lines.push(content);
   }

   if options.include_attachments_and_embeds {
      if let Some(attachments) = message.get("attachments") {
         for attachment in attachments.items() {
            let filename = text_field(&attachment, "filename");
            let url = text_field(&attachment, "url");

            let details = [filename, url].into_iter().flatten().collect::<Vec<_>>();

            if !details.is_empty() {
               lines.push(format!("Attachment: {}", details.join(" ")));
            }
         }
      }

      if let Some(embeds) = message.get("embeds") {
         for embed in embeds.items() {
            let title = text_field(&embed, "title");
            let url = text_field(&embed, "url");

            let details = [title, url].into_iter().flatten().collect::<Vec<_>>();

            if !details.is_empty() {
               lines.push(format!("Embed: {}", details.join(" ")));
            }
         }
      }
   }

   if options.include_metadata
      && let Some(edited) = text_field(message, "edited_timestamp")
   {
      lines.push(format!("(edited {edited})"));
   }

   lines.join("\n")
}

fn build_text_export(
   channel_id: u64,
   messages: &[Value],
   configured_limit: usize,
   options: &Options,
) -> String {
   let header = [
      format!("Channel ID: {channel_id}"),
      format!(
         "Messages exported: {} (limit {configured_limit}, max {MAX_CHAT_MESSAGES})",
         messages.len()
      ),
      "----------------------------------------".to_owned(),
   ];

   let body = messages
      .iter()
      .map(|message| format_message_text(message, options))
      .collect::<Vec<_>>()
      .join("\n\n");

   format!("{}\n\n{body}", header.join("\n"))
}

fn json_quote(value: &str) -> String {
   let mut quoted = String::with_capacity(value.len() + 2);
   quoted.push('"');

   for character in value.chars() {
      match character {
         '"' => quoted.push_str("\\\""),
         '\\' => quoted.push_str("\\\\"),
         '\n' => quoted.push_str("\\n"),
         '\r' => quoted.push_str("\\r"),
         '\t' => quoted.push_str("\\t"),
         character if character <= '\u{001f}' => {
            quoted.push_str(&format!("\\u{:04x}", u32::from(character)));
         },
         character => quoted.push(character),
      }
   }

   quoted.push('"');
   quoted
}

fn build_json_export(
   channel_id: u64,
   messages: &[Value],
   configured_limit: usize,
   exported_at: &str,
) -> String {
   let messages_json = messages
      .iter()
      .map(|message| message.to_text())
      .collect::<Vec<_>>()
      .join(",");

   let raw = format!(
      "{{\"channel_id\":{},\"exported_at\":{},\"message_limit\":{configured_limit},\"\
       max_allowed_limit\":{MAX_CHAT_MESSAGES},\"message_count\":{},\"messages\":\
       [{messages_json}]}}",
      json_quote(&channel_id.to_string()),
      json_quote(exported_at),
      messages.len(),
   );

   Value::parse(&raw).map_or(raw, |value| value.to_pretty_text())
}

fn civil_from_days(days: u64) -> (u64, u64, u64) {
   let z = days + 719_468;
   let era = z / 146_097;
   let day_of_era = z % 146_097;

   let year_of_era =
      (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;

   let mut year = year_of_era + era * 400;

   let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);

   let shifted = (5 * day_of_year + 2) / 153;
   let day = day_of_year - (153 * shifted + 2) / 5 + 1;
   let month = if shifted < 10 {
      shifted + 3
   } else {
      shifted - 9
   };

   if month <= 2 {
      year += 1;
   }

   (year, month, day)
}

fn iso8601(milliseconds: u64) -> String {
   let seconds = milliseconds / 1_000;
   let (year, month, day) = civil_from_days(seconds / 86_400);
   let clock = seconds % 86_400;

   format!(
      "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
      clock / 3_600,
      clock % 3_600 / 60,
      clock % 60,
      milliseconds % 1_000,
   )
}

async fn fetch_full_chat(channel_id: u64, max_total: usize) -> Result<Vec<Value>, String> {
   let mut collected = Vec::with_capacity(max_total.min(1_000));
   let mut seen_ids = HashSet::new();
   let mut before_id = None;

   while collected.len() < max_total {
      let remaining = max_total - collected.len();
      let batch_size = PAGE_LIMIT.min(remaining);

      let query = before_id.map_or_else(
         || format!("?limit={batch_size}"),
         |id| format!("?limit={batch_size}&before={id}"),
      );

      let path = format!("/channels/{channel_id}/messages{query}");

      let response = get(path)
         .await
         .map_err(|error| format!("Discord request failed: {error:?}"))?;

      if !(200..300).contains(&response.status) {
         return Err(format!("Discord returned HTTP {}", response.status));
      }

      let page = Value::parse(&response.body)
         .ok_or_else(|| "Discord returned an unreadable message response".to_owned())?;

      if page.kind() != JsonKind::Array {
         return Err("Discord returned an unexpected message response".to_owned());
      }

      let batch = page.items();

      if batch.is_empty() {
         break;
      }

      let batch_len = batch.len();
      let mut added_in_batch = 0;

      for message in batch {
         let Some(id) = message.get("id").and_then(|id| {
            id.unsigned()
               .or_else(|| id.text().and_then(|text| text.parse::<u64>().ok()))
         }) else {
            continue;
         };

         before_id = Some(id);

         if seen_ids.insert(id) {
            collected.push(message);
            added_in_batch += 1;

            if collected.len() >= max_total {
               break;
            }
         }
      }

      if added_in_batch == 0 || batch_len < batch_size {
         break;
      }

      if collected.len() < max_total {
         sleep(PAGE_DELAY_MS).await;
      }
   }

   collected.reverse();
   Ok(collected)
}

fn stack(gap: Space, align: Align) -> Stack {
   Stack {
      gap,
      align,
      wrap: false,
   }
}

fn text_node(value: String, style: TextStyle, tag: Hook) -> Result<Node, String> {
   Node::create(
      u32::from(tag),
      &Component::Text(Text {
         value,
         style,
         color: None,
      }),
   )
   .map_err(|error| error.name().to_owned())
}

fn open_preview(
   title: &str,
   output: String,
   is_json: bool,
   message_count: usize,
) -> Result<(), String> {
   let root = Node::create(
      u32::from(Hook::Preview),
      &Component::Column(stack(Space::Md, Align::Stretch)),
   )
   .map_err(|error| error.name().to_owned())?;

   let actions = Node::create(
      u32::from(Hook::Preview),
      &Component::Row(stack(Space::Sm, Align::Center)),
   )
   .map_err(|error| error.name().to_owned())?;

   let copy_button = Node::create(
      u32::from(Hook::CopyAll),
      &Component::Button(Button {
         label:    "Copy All Messages".to_owned(),
         icon:     None,
         style:    ButtonStyle::Primary,
         active:   false,
         disabled: false,
      }),
   )
   .map_err(|error| error.name().to_owned())?;

   actions.insert(&copy_button, None);
   root.insert(&actions, None);

   let body = text_node(
      output.clone(),
      if is_json {
         TextStyle::Code
      } else {
         TextStyle::Body
      },
      Hook::Preview,
   )?;

   if is_json {
      body
         .set_code_highlight(true)
         .map_err(|error| error.name().to_owned())?;
   }

   root.insert(&body, None);

   let mounted = open_page(title, &root).map_err(|error| error.name().to_owned())?;

   PAGE.set(Some(PreviewPage {
      _mounted: mounted,
      output,
      message_count,
   }));

   Ok(())
}

struct ExportMessages;

#[sunbird_sdk::plugin(
   tags: Hook,
   settings: Options,
   grants: [discord_read],
   description: "Exports messages from the message menu as text or JSON, up to 15,000 messages per chat",
   version: "1.2.8",
   author: "Toxin.Zero",
   warning: "Large JSON exports can consume substantial memory and may slow or freeze Discord. Start with a smaller export.",
)]
impl Plugin for ExportMessages {
   async fn init() -> Result<(), String> {
      let action = add_message_action(u32::from(Hook::Export), &MessageAction {
         row:         Choice {
            label:  "Export Messages".to_owned(),
            icon:   None,
            danger: false,
         },
         priority:    0,
         conditional: true,
         children:    vec![
            Choice {
               label:  "As text".to_owned(),
               icon:   None,
               danger: false,
            },
            Choice {
               label:  "As JSON".to_owned(),
               icon:   None,
               danger: false,
            },
         ],
      })
      .map_err(|error| error.name().to_owned())?;

      ACTION.set(Some(action));

      Ok(())
   }

   fn action_visible(_tag: Hook, message: &Message) -> bool {
      message.channel().is_some()
   }

   async fn message_action(_tag: Hook, child: Option<u32>, message: &Message) {
      let Some(channel_id) = message.channel() else {
         toast("Could not determine channel or DM");
         return;
      };

      if BUSY.replace(true) {
         toast("Chat export already in progress");
         return;
      }

      let options = Options::load();
      let _usage_note = options.how_to_use.as_str();

      let max_total = max_messages(&options);

      let format = match child {
         Some(0) => ExportFormat::Text,
         Some(1) => ExportFormat::Json,
         _ => options.default_format,
      };

      toast(&format!("Fetching up to {max_total} chat messages..."));

      let result = async {
         let messages = fetch_full_chat(channel_id, max_total).await?;

         if messages.is_empty() {
            return Err("No messages found to export".to_owned());
         }

         let exported_at = iso8601(now());
         let is_json = format == ExportFormat::Json;

         let output = if is_json {
            build_json_export(channel_id, &messages, max_total, &exported_at)
         } else {
            build_text_export(channel_id, &messages, max_total, &options)
         };

         Ok::<_, String>((output, messages.len(), is_json))
      }
      .await;

      BUSY.set(false);

      match result {
         Ok((output, message_count, is_json)) => {
            copy(&output);

            let format_name = if is_json { "JSON" } else { "text" };

            let title = format!("Exported {message_count} messages as {format_name}");

            if options.show_preview_sheet {
               if let Err(error) = open_preview(&title, output, is_json, message_count) {
                  write(
                     Level::Warn,
                     &format!("export-messages: couldn't open preview page: {error}"),
                  );

                  toast("Messages were copied, but the preview window could not be opened");
               }
            } else {
               toast(&format!("{title} (copied)"));
            }
         },

         Err(error) => {
            write(Level::Warn, &format!("export-messages: {error}"));

            toast(&format!("Couldn't export chat: {error}"));
         },
      }
   }

   async fn ui_event(tag: Hook, event: Event, _place: sunbird::plugin::types::Place) {
      match (tag, event) {
         (Hook::Preview, Event::Dismissed) => {
            PAGE.set(None);
         },

         (Hook::CopyAll, Event::Press) => {
            PAGE.with_borrow(|page| {
               if let Some(page) = page {
                  copy(&page.output);

                  let ending = if page.message_count == 1 { "" } else { "s" };

                  toast(&format!(
                     "Copied all {} exported message{ending} to clipboard",
                     page.message_count
                  ));
               }
            });
         },

         _ => {},
      }
   }
}
