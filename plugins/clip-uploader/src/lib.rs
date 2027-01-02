//! Composer clip uploader. Reservation, clip marker, and delivery are adapted
//! from Sunbird's clip-upload by DarkPhilosophy.

use std::cell::{
   Cell,
   RefCell,
};

use exports::sunbird::plugin::ui_handler::Event;
use sunbird::plugin::{
   discord::{
      RequestError,
      Response,
   },
   discord_write::{
      Write,
      WriteMethod,
      send_as,
   },
   file_picker::{
      PreparedClip,
      pick_clip,
   },
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      current_user,
      defer,
      now,
      sleep,
   },
   http::{
      FetchError,
      Method,
      Request,
      fetch_with_redirects,
   },
   log::{
      Level,
      write as log_write,
   },
   messages::composer_text_in,
   settings::{
      Kind,
      define,
   },
   stores::{
      Cell as SqlCell,
      sql,
   },
   types::{
      Icon,
      Place,
   },
   ui::{
      Button,
      ButtonStyle,
      Component,
      Mounted,
      Node,
      mount,
      notify,
   },
};
use sunbird_sdk::{
   Event as GatewayEvent,
   Slot as UiSlot,
   USER_SETTINGS,
   UserSettings,
   clip::{
      MP4,
      MarkerPlacement,
      is_mp4,
      segment,
      stamp_mp4,
      timestamp,
   },
};

const LARGEST_MIB: usize = 100;
const CONFIRM_MS: u32 = 60_000;
const DISCORD_EPOCH: u64 = 1_420_070_400_000;
const PICK_OR_SEND: u32 = 0;
const CANCEL: u32 = 1;
const EXPIRE: u32 = 0;
const REFRESH_LOCALE: u32 = 1;
// Discord can dispatch a settings change before flushing it to the cache.
const CACHE_LAG_MS: u32 = 5000;
const CLIP_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#000" d="M3 4h18a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zm0 2v12h18V6H3zm6 2 7 4-7 4V8z"/></svg>"##;
const SEND_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#000" d="M22 2 2 9l8 4 4 9 8-20zM10 11l-4-2 11-4-7 6zm3 3 6-8-5 12-1-4z"/></svg>"##;
const CANCEL_ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#000" d="m5 3 7 7 7-7 2 2-7 7 7 7-2 2-7-7-7 7-2-2 7-7-7-7z"/></svg>"##;

#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum ClipDate {
   #[choice(value = "file", label = "File modification date")]
   File,
   #[choice(value = "now", label = "Time of sending")]
   Now,
   #[choice(value = "epoch", label = "January 1, 2015")]
   Epoch,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(key = "video", title = "Video clips", default = true)]
   video:    bool,
   #[setting(key = "audio", title = "Audio clips", default = true)]
   audio:    bool,
   #[setting(
      key = "zip",
      title = "Send other files as ZIP clips",
      description = "Remove the final .mp4 extension from the downloaded file to open it as a ZIP.",
      default = true
   )]
   zip:      bool,
   #[setting(
      key = "compress",
      title = "Compress large videos",
      description = "Compress videos between 100 and 300 MiB before sending.",
      default = true
   )]
   compress: bool,
   #[setting(key = "date", title = "Clip date", default = ClipDate::File)]
   date:     ClipDate,
}

fn turkish_settings() {
   let [mut video, mut audio, mut zip, mut compress, mut date] = Options::specs();
   video.title = "Video klipleri".to_owned();
   audio.title = "Ses klipleri".to_owned();
   zip.title = "Diğer dosyaları ZIP klibi olarak gönder".to_owned();
   zip.description = Some(
      "Dosyayı ZIP olarak açmak için indirdikten sonra sondaki .mp4 uzantısını kaldırın."
         .to_owned(),
   );
   compress.title = "Büyük videoları sıkıştır".to_owned();
   compress.description =
      Some("100 ile 300 MiB arasındaki videoları göndermeden önce sıkıştırır.".to_owned());
   date.title = "Klip tarihi".to_owned();
   if let Kind::Select(select) = &mut date.kind {
      for choice in &mut select.options {
         let label = match choice.value.as_str() {
            "file" => "Dosyanın değiştirilme tarihi",
            "now" => "Gönderim zamanı",
            "epoch" => "1 Ocak 2015",
            _ => continue,
         };
         choice.label = label.to_owned();
      }
   }
   define(&[video, audio, zip, compress, date]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Destination {
   channel: u64,
   me:      u64,
}

struct Picked {
   file:       PreparedClip,
   created_at: u64,
   channel:    u64,
   me:         u64,
   content:    String,
}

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
   is_clip:              bool,
   clip_created_at:      String,
   clip_participant_ids: Vec<String>,
}

#[derive(sunbird_sdk::FromJson)]
struct Refusal {
   code:    u32,
   message: String,
}

/// The body of an answer that took the request, else why Discord didn't.
fn accepted(response: Response) -> Result<String, String> {
   if (200..300).contains(&response.status) {
      return Ok(response.body);
   }
   Err(match Refusal::parse(&response.body) {
      Some(Refusal { code: 50174, .. }) => {
         tr(
            "Discord says this is not a valid clip. Re-encode it to H.264 video with AAC audio \
             and try again.",
            "Discord klibi geçersiz buldu. H.264 video ve AAC ses olarak yeniden kodlayıp tekrar \
             deneyin.",
         )
         .to_owned()
      },
      Some(Refusal { code: 40005, .. }) => {
         tr(
            "The file is over Discord's own size limit for you here.",
            "Dosya, Discord’un bu kanalda sizin için uyguladığı boyut sınırını aşıyor.",
         )
         .to_owned()
      },
      Some(Refusal {
         code: 50001 | 50013,
         ..
      }) => {
         tr(
            "You aren't allowed to send files in this channel.",
            "Bu kanalda dosya gönderme izniniz yok.",
         )
         .to_owned()
      },
      Some(refusal) if TURKISH.get() => format!("Discord klibi reddetti (kod {}).", refusal.code),
      Some(refusal) => format!("Discord refused the clip: {}", refusal.message),
      None => {
         format!(
            "{} (HTTP {})",
            tr("Discord refused the clip", "Discord klibi reddetti"),
            response.status
         )
      },
   })
}

/// Has Discord reserve an upload of account `me` for `file`.
async fn reserve(file: &PreparedClip, channel: u64, me: u64) -> Result<Slot, String> {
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
            tr(
               "Discord has no session for this account, so nothing was sent.",
               "Discord’da bu hesabın oturumu açık olmadığı için klip gönderilemedi.",
            )
         },
         _ => tr("Could not reach Discord.", "Discord’a ulaşılamadı."),
      }
      .to_owned()
   })
   .and_then(accepted)?;
   Slots::parse(&slots)
      .and_then(|slots| slots.attachments.into_iter().next())
      .ok_or_else(|| {
         tr(
            "Discord gave the clip no place to upload to.",
            "Discord klip için bir yükleme adresi vermedi.",
         )
         .to_owned()
      })
}

/// Sends a confirmed clip, telling the user when the upload starts
/// and what went wrong.
async fn send_clip(picked: Picked) {
   let Picked {
      file,
      created_at,
      channel,
      me,
      content,
   } = picked;
   let (sent, slot) = match reserve(&file, channel, me).await {
      Ok(slot) => {
         toast(&format!(
            "{} · {}",
            tr("Starting upload", "Yükleme başlıyor"),
            file.filename
         ));
         let sent = deliver(file, created_at, &slot, channel, me, &content).await;
         (sent, Some(slot))
      },
      Err(why) => (Err(why), None),
   };
   let why = match sent {
      Ok(Delivery::Unknown) => {
         toast(tr(
            "Discord couldn't confirm the send. Check the channel before trying again.",
            "Discord gönderimi doğrulayamadı. Tekrar denemeden önce kanalı kontrol edin.",
         ));
         return;
      },
      Err(why) => why,
      Ok(Delivery::Sent) => {
         toast(if content.is_empty() {
            tr("Clip sent.", "Klip gönderildi.")
         } else {
            tr(
               "Clip and text sent. The text is still in the message box.",
               "Klip ve metin gönderildi. Metin mesaj kutusunda kaldı.",
            )
         });
         return;
      },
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
                  "clip-uploader: failed to delete unused upload (status {})",
                  response.status
               ),
            );
         },
         Err(_) => {
            log_write(
               Level::Warn,
               "clip-uploader: failed to delete unused upload (request failed)",
            );
         },
      }
   }
}

// Only report known stages and numeric codes. Raw messages may contain a signed
// URL.
fn upload_error(err: &FetchError) -> String {
   let reason = match err {
      FetchError::BadUrl => {
         tr(
            "Upload address or redirect rejected",
            "Yükleme adresi veya yönlendirme reddedildi",
         )
         .to_owned()
      },
      FetchError::Timeout => tr("Connection timed out", "Bağlantı zaman aşımına uğradı").to_owned(),
      FetchError::TooLarge => tr("Response too large", "Yanıt çok büyük").to_owned(),
      FetchError::Network(raw) => {
         let stage = match raw.split(':').next().unwrap_or_default() {
            "WinHttpConnect" => tr("Connection", "Bağlantı"),
            "WinHttpSendRequest" => tr("Starting request", "İstek başlatma"),
            "WinHttpWriteData" => tr("Data transfer", "Veri aktarımı"),
            "WinHttpReceiveResponse" => tr("Server response", "Sunucu yanıtı"),
            "WinHttpReadData" | "WinHttpQueryDataAvailable" | "WinHttpQueryHeaders" => {
               tr("Reading response", "Yanıtı okuma")
            },
            _ => tr("Network connection", "Ağ bağlantısı"),
         };
         let code = raw
            .rsplit_once("os error ")
            .and_then(|(_, n)| n.strip_suffix(')'))
            .and_then(|v| v.parse::<u32>().ok());
         let detail = match code {
            Some(12002) => tr("timed out", "zaman aşımı"),
            Some(12007) => tr("DNS error", "DNS hatası"),
            Some(12029) => tr("server unreachable", "sunucuya ulaşılamıyor"),
            Some(12030) => tr("connection lost", "bağlantı kesildi"),
            Some(12175) => tr("TLS error", "TLS hatası"),
            _ => tr("failed", "başarısız"),
         };
         code.map_or_else(
            || format!("{stage} {detail}"),
            |n| format!("{stage} {detail} ({n})"),
         )
      },
   };
   format!(
      "{} · {reason}",
      tr("Could not send clip", "Klip gönderilemedi")
   )
}

enum Delivery {
   Sent,
   // The message may already reference the upload. Never delete or retry it.
   Unknown,
}

/// Uploads `file` to `slot`, then posts the message that uses it.
async fn deliver(
   file: PreparedClip,
   created_at: u64,
   slot: &Slot,
   channel: u64,
   me: u64,
   content: &str,
) -> Result<Delivery, String> {
   // Only the HTTPS destination returned by the reservation may receive bytes.
   // A redirect, including a 307 or 308, must never replay this PUT.
   let authority = slot
      .upload_url
      .strip_prefix("https://")
      .and_then(|rest| rest.split_once('/'))
      .map(|(host, _)| host)
      .unwrap_or_default();
   if authority.is_empty()
      || !authority
         .bytes()
         .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
   {
      return Err(
         tr(
            "The upload address was invalid. Nothing was uploaded.",
            "Yükleme adresi geçersiz olduğundan dosya yüklenemedi.",
         )
         .to_owned(),
      );
   }
   let put = fetch_with_redirects(
      Request {
         method:  Method::Put,
         url:     slot.upload_url.clone(),
         headers: vec![("Content-Type".to_owned(), MP4.to_owned())],
         body:    Some(file.bytes),
      },
      Vec::new(),
   )
   .await;
   match put {
      Ok(response) if (200..300).contains(&response.status) => {},
      Ok(response) => {
         return Err(format!(
            "{} (HTTP {})",
            tr("Upload rejected", "Yükleme reddedildi"),
            response.status
         ));
      },
      Err(err) => return Err(upload_error(&err)),
   }
   let message = Message {
      content,
      attachments: vec![Clip {
         id:                   "0",
         filename:             &file.filename,
         uploaded_filename:    &slot.upload_filename,
         is_clip:              true,
         clip_created_at:      timestamp(created_at),
         // Only who sends it, since the file doesn't say who else is in it.
         clip_participant_ids: vec![me.to_string()],
      }],
   };
   let body = message.to_json();
   // The user may have another account in front by now.
   match send_as(me, Write {
      method: WriteMethod::Post,
      path:   format!("/channels/{channel}/messages"),
      body:   Some(body),
   })
   .await
   {
      // A gateway failure can arrive after the message was stored.
      Ok(response) if (500..600).contains(&response.status) => Ok(Delivery::Unknown),
      Ok(response) => accepted(response).map(|_| Delivery::Sent),
      Err(RequestError::NoSessionYet) => {
         Err(
            tr(
               "You signed out during the upload, so nothing was sent.",
               "Yükleme sırasında oturum kapandığı için klip gönderilemedi.",
            )
            .to_owned(),
         )
      },
      Err(_) => Ok(Delivery::Unknown),
   }
}

struct Pending {
   file:        PreparedClip,
   date:        ClipDate,
   destination: Destination,
   id:          u64,
   deadline:    u64,
}

#[derive(Default)]
enum State {
   #[default]
   Idle,
   Preparing {
      cancelled: bool,
   },
   Ready(Pending),
   Uploading,
}

struct ComposerButton {
   node:     Node,
   _mounted: Mounted,
}

thread_local! {
   static STATE: RefCell<State> = const { RefCell::new(State::Idle) };
   static NEXT_ID: Cell<u64> = const { Cell::new(0) };
   static MAIN_BUTTON: RefCell<Option<ComposerButton>> = const { RefCell::new(None) };
   static CANCEL_BUTTON: RefCell<Option<ComposerButton>> = const { RefCell::new(None) };
   static TURKISH: Cell<bool> = const { Cell::new(false) };
   static LOCALE_READ: Cell<u64> = const { Cell::new(0) };
   static LOCALE_SUBSCRIPTIONS: RefCell<Vec<Subscription>> = const { RefCell::new(Vec::new()) };
}

fn tr<'a>(english: &'a str, turkish: &'a str) -> &'a str {
   if TURKISH.get() { turkish } else { english }
}

fn toast(text: &str) {
   notify(text, None, false);
}

async fn refresh_locale() {
   let user = current_user();
   let Ok(settings) = sql(USER_SETTINGS.to_owned(), Vec::new()).await else {
      return;
   };
   if current_user() != user {
      return;
   }
   let turkish = settings
      .rows
      .first()
      .and_then(|row| row.first())
      .and_then(|cell| {
         match cell {
            SqlCell::Blob(proto) => UserSettings::new(proto).locale(),
            _ => None,
         }
      })
      .is_some_and(|locale| {
         locale
            .split('-')
            .next()
            .is_some_and(|language| language.eq_ignore_ascii_case("tr"))
      });
   if TURKISH.replace(turkish) != turkish {
      if turkish {
         turkish_settings();
      } else {
         Options::define();
      }
      refresh_button();
   }
}

fn schedule_locale_refresh() {
   let id = LOCALE_READ.get().wrapping_add(1);
   LOCALE_READ.set(id);
   defer(REFRESH_LOCALE, id);
}

fn button(label: &str, glyph: &str, active: bool, disabled: bool) -> Component {
   Component::Button(Button {
      label: label.to_owned(),
      icon: Some(Icon::Svg(glyph.to_owned())),
      style: ButtonStyle::Icon,
      active,
      disabled,
   })
}

fn composer_button(tag: u32, component: &Component) -> Result<ComposerButton, String> {
   let error = |err: sunbird::plugin::ui::UiError| {
      format!(
         "{} ({})",
         tr("Couldn't open the clip button", "Klip düğmesi açılamadı"),
         err.name()
      )
   };
   let node = Node::create(tag, component).map_err(error)?;
   let mounted = mount(UiSlot::ComposerActions.name(), &node).map_err(error)?;
   Ok(ComposerButton {
      node,
      _mounted: mounted,
   })
}

fn choose_button() -> Component {
   button(tr("Choose a clip", "Klip seç"), CLIP_ICON, false, false)
}

fn cancel_button() -> Component {
   button(
      tr("Cancel prepared clip", "Hazırlanan klibi iptal et"),
      CANCEL_ICON,
      false,
      false,
   )
}

fn refresh_button() {
   let component = STATE.with_borrow(|state| {
      match state {
         State::Idle => choose_button(),
         State::Preparing { .. } => {
            button(
               tr("Preparing clip", "Klip hazırlanıyor"),
               CLIP_ICON,
               false,
               true,
            )
         },
         State::Ready(_) => {
            button(
               tr("Send prepared clip", "Hazırlanan klibi gönder"),
               SEND_ICON,
               true,
               false,
            )
         },
         State::Uploading => {
            button(
               tr("Uploading clip", "Klip yükleniyor"),
               SEND_ICON,
               false,
               true,
            )
         },
      }
   });
   MAIN_BUTTON.with_borrow(|main| {
      if let Some(main) = main {
         let _ = main.node.update(&component);
      }
   });
   CANCEL_BUTTON.with_borrow(|cancel| {
      if let Some(cancel) = cancel {
         let _ = cancel.node.update(&cancel_button());
      }
   });
}

fn cancel_ready(message: &str) {
   STATE.set(State::Idle);
   CANCEL_BUTTON.set(None);
   refresh_button();
   toast(message);
}

fn expire_ready() {
   cancel_ready(tr(
      "The prepared clip expired. Choose the file again.",
      "Hazırlanan klibin gönderim süresi doldu. Dosyayı tekrar seçin.",
   ));
}

fn verify(mut file: PreparedClip) -> Result<PreparedClip, String> {
   if !is_mp4(&file.bytes) {
      return Err(
         tr(
            "The prepared file isn't an MP4 clip.",
            "Hazırlanan dosya bir MP4 klibi değil.",
         )
         .to_owned(),
      );
   }
   stamp_mp4(&mut file.bytes, MarkerPlacement::End);
   if file.bytes.len() > LARGEST_MIB << 20 {
      return Err(if TURKISH.get() {
         format!("Hazırlanan klip {LARGEST_MIB} MiB sınırını aşıyor.")
      } else {
         format!("The prepared clip exceeds {LARGEST_MIB} MiB.")
      });
   }
   Ok(file)
}

async fn prepare(destination: Destination) {
   let options = Options::load();
   if !(options.video || options.audio || options.zip) {
      toast(tr(
         "Enable a clip file type in the plugin settings.",
         "Eklenti ayarlarında en az bir klip dosyası türünü etkinleştirin.",
      ));
      return;
   }

   STATE.set(State::Preparing { cancelled: false });
   refresh_button();
   toast(tr(
      "Choose a file to prepare as a clip.",
      "Klip olarak hazırlamak için bir dosya seçin.",
   ));
   let picked = pick_clip(
      options.video,
      options.audio,
      options.compress,
      options.zip,
      TURKISH.get(),
   )
   .await;
   let cancelled = STATE
      .with_borrow(|state| !matches!(state, State::Preparing { cancelled: false }))
      || current_user() != Some(destination.me);

   if cancelled {
      STATE.set(State::Idle);
      refresh_button();
      return;
   }

   let file = match picked.and_then(|file| file.map(verify).transpose()) {
      Ok(Some(file)) => file,
      Ok(None) => {
         STATE.set(State::Idle);
         refresh_button();
         toast(tr("Clip selection cancelled.", "Klip seçimi iptal edildi."));
         return;
      },
      Err(why) => {
         STATE.set(State::Idle);
         refresh_button();
         toast(&why);
         return;
      },
   };

   let cancel = match composer_button(CANCEL, &cancel_button()) {
      Ok(cancel) => cancel,
      Err(why) => {
         STATE.set(State::Idle);
         refresh_button();
         toast(&why);
         return;
      },
   };

   let id = NEXT_ID.get().wrapping_add(1);
   NEXT_ID.set(id);
   let name = &file.filename;
   let seconds = CONFIRM_MS / 1000;
   toast(&if TURKISH.get() {
      format!(
         "{name} hazır. İsterseniz mesaj kutusuna metin yazın. Klip ve metni göndermek için \
          {seconds} saniye içinde klip düğmesine tekrar basın."
      )
   } else {
      format!(
         "{name} is ready. You can add text in the message box. Press the clip button again \
          within {seconds} seconds to send the clip and text."
      )
   });
   STATE.set(State::Ready(Pending {
      file,
      date: options.date,
      destination,
      id,
      deadline: now().saturating_add(u64::from(CONFIRM_MS)),
   }));
   CANCEL_BUTTON.set(Some(cancel));
   refresh_button();
   defer(EXPIRE, id);
}

enum Press {
   Prepare,
   Busy,
   Expired,
   ChangedDestination,
   Send,
}

async fn press(destination: Destination) {
   let action = STATE.with_borrow(|state| {
      match state {
         State::Idle => Press::Prepare,
         State::Preparing { .. } | State::Uploading => Press::Busy,
         State::Ready(pending) if now() >= pending.deadline => Press::Expired,
         State::Ready(pending) if pending.destination != destination => Press::ChangedDestination,
         State::Ready(_) => Press::Send,
      }
   });
   match action {
      Press::Prepare => prepare(destination).await,
      Press::Busy => {
         toast(tr(
            "A clip is already being prepared or uploaded.",
            "Bir klip zaten hazırlanıyor veya yükleniyor.",
         ))
      },
      Press::Expired => expire_ready(),
      Press::ChangedDestination => {
         cancel_ready(tr(
            "The prepared clip was cancelled because the channel or account changed.",
            "Kanal veya hesap değiştiği için hazırlanan klip iptal edildi.",
         ));
      },
      Press::Send => {
         let Some(mut content) = composer_text_in(destination.channel) else {
            toast(tr(
               "Could not read the message box. Return to the original channel and confirm again.",
               "Mesaj kutusu okunamadı. İlk kanala dönüp yeniden onaylayın.",
            ));
            return;
         };
         if content.trim().is_empty() {
            content.clear();
         }
         let State::Ready(pending) = STATE.replace(State::Uploading) else {
            return;
         };
         CANCEL_BUTTON.set(None);
         refresh_button();
         let created_at = match pending.date {
            ClipDate::File if pending.file.modified != 0 => pending.file.modified,
            ClipDate::File | ClipDate::Now => now(),
            ClipDate::Epoch => DISCORD_EPOCH,
         };
         send_clip(Picked {
            file: pending.file,
            created_at,
            channel: pending.destination.channel,
            me: pending.destination.me,
            content,
         })
         .await;
         STATE.set(State::Idle);
         refresh_button();
      },
   }
}

struct ClipUploader;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64"],
   settings: Options,
   grants: [discord_write, http, file_picker, gateway, messages],
   description: "Choose and confirm a file of up to 100 MiB as a Discord clip from the chat bar.",
   warning: "Requires local FFmpeg and FFprobe. ZIP clips contain the complete original file.",
   min_sunbird: "2026.12.30.2040",
   version: "0.1.4",
   author: "isimsizman09",
)]
impl Plugin for ClipUploader {
   async fn init() -> Result<(), String> {
      refresh_locale().await;
      MAIN_BUTTON.set(Some(composer_button(PICK_OR_SEND, &choose_button())?));
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      LOCALE_SUBSCRIPTIONS.set(
         [GatewayEvent::Ready, GatewayEvent::UserSettingsProtoUpdate]
            .into_iter()
            .filter_map(|event| subscribe(0, event.name(), all).ok())
            .collect(),
      );
      Ok(())
   }

   async fn stopping() {
      STATE.set(State::Idle);
      CANCEL_BUTTON.set(None);
      MAIN_BUTTON.set(None);
      LOCALE_SUBSCRIPTIONS.set(Vec::new());
      TURKISH.set(false);
   }

   async fn gateway_event(_tag: u32, _payload: &Payload) {
      refresh_locale().await;
      schedule_locale_refresh();
   }

   async fn ui_event(tag: u32, event: Event, place: Place) {
      if !matches!(event, Event::Press) {
         return;
      }
      if tag == CANCEL {
         if STATE.with_borrow(|state| matches!(state, State::Ready(_))) {
            cancel_ready(tr(
               "Prepared clip cancelled.",
               "Hazırlanan klip iptal edildi.",
            ));
         }
         return;
      }
      // Decide synchronously. A language lookup must never turn a pick into a
      // send.
      let (Some(channel), Some(me)) = (place.channel, current_user()) else {
         toast(tr(
            "Open a channel while signed in to send a clip.",
            "Klip göndermek için oturum açıp bir kanal açın.",
         ));
         return;
      };
      press(Destination { channel, me }).await;
   }

   async fn deferred(tag: u32, id: u64) {
      if tag == REFRESH_LOCALE {
         sleep(CACHE_LAG_MS).await;
         if LOCALE_READ.get() == id {
            refresh_locale().await;
         }
         return;
      }
      sleep(CONFIRM_MS).await;
      if STATE.with_borrow(|state| matches!(state, State::Ready(pending) if pending.id == id)) {
         expire_ready();
      }
   }

   async fn account_switched(_user: u64) {
      let preparing = STATE.with_borrow_mut(|state| {
         if let State::Preparing { cancelled } = state {
            let was_preparing = !*cancelled;
            *cancelled = true;
            return was_preparing;
         }
         false
      });
      if preparing {
         toast(tr(
            "Clip selection cancelled because the account changed.",
            "Hesap değiştiği için klip seçimi iptal edildi.",
         ));
      } else if STATE.with_borrow(|state| matches!(state, State::Ready(_))) {
         cancel_ready(tr(
            "The prepared clip was cancelled because the account changed.",
            "Hesap değiştiği için hazırlanan klip iptal edildi.",
         ));
      }
      refresh_locale().await;
      schedule_locale_refresh();
   }
}
