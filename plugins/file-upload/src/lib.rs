//! Uploads a file the user picks to a host outside Discord, tells in the chat
//! how far it is, then sends its link or puts it in the message box.

mod hosts;
mod job;

use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::VecDeque,
   rc::Rc,
};

use exports::sunbird::plugin::ui_handler::Event;
use hosts::{
   Uploaded,
   failed,
   is_picture,
};
use job::{
   Job,
   size,
};
use sunbird::plugin::{
   commands::{
      Choice as OptionChoice,
      ChoiceValue,
      Command,
      CommandOption,
      CommandShape,
      Invocation,
      OptionKind,
      OptionValue,
      Outcome,
      declare_command,
   },
   discord_write::{
      Write,
      WriteMethod,
      send_as,
   },
   entities::Message as ClickedMessage,
   file_picker::{
      self,
      PickedFile,
      Refusal as WhyRefused,
      RefusedFiles,
      on_refused_files,
   },
   host::{
      current_user,
      defer,
      now,
      sleep,
   },
   log::{
      Level,
      write as log_write,
   },
   settings::{
      Value,
      set,
   },
   types::{
      Icon,
      Place,
   },
   ui::{
      Action,
      Button,
      ButtonStyle,
      Choice as Row,
      ClickSpot,
      Component,
      MenuAction,
      MenuTarget,
      Mounted,
      Node,
      add_attach_action,
      add_message_click,
      choose,
      clicked_on,
      copy,
      current_place,
      insert_composer_at,
      mount,
      toast,
   },
};
use sunbird_sdk::Slot;

/// How often the messages about uploads are brought up to date.
const TICK_MS: u32 = 500;
/// How many failed uploads keep their file open for another try.
const FAILED_KEPT: usize = 3;
/// The largest file any host takes, in bytes.
const LARGEST: u64 = 1 << 30;

/// An arrow up out of a tray, in the chat bar's 20px box.
const GLYPH: &str = concat!(
   r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#000" d=""##,
   "M12 2a1 1 0 0 1 .7.3l5 5a1 1 0 0 1-1.4 1.4L13 5.42V15a1 1 0 1 1-2 0V5.4L7.7 8.7a1 1 0 0 \
    1-1.4-1.4",
   "l5-5A1 1 0 0 1 12 2Z",
   "M3 14a1 1 0 0 1 1 1v3a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-3a1 1 0 1 1 2 0v3a4 4 0 0 1-4 4H6a4 4 0 \
    0 1-4-4",
   "v-3a1 1 0 0 1 1-1Z",
   r##""/></svg>"##,
);

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Task {
   /// The file picker, for `/upload`.
   Pick,
   /// Files Discord refuses.
   Refused,
   /// Another try of a failed upload.
   Retry,
   Tick,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum Host {
   #[choice(
      value = "litterbox",
      label = "poo.wang (via Litterbox): faster, and direct when Litterbox can't take a file"
   )]
   Litterbox,
   #[choice(value = "poo.wang", label = "poo.wang (direct)")]
   PooWang,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum Keep {
   #[choice(value = "1h", label = "1 hour")]
   Hour,
   #[choice(value = "12h", label = "12 hours")]
   HalfDay,
   #[choice(value = "24h", label = "24 hours")]
   Day,
   #[choice(value = "72h", label = "3 days")]
   ThreeDays,
   #[choice(
      value = "once",
      label = "Until someone opens it, 24 hours at most, always direct"
   )]
   FirstOpen,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum Shown {
   #[choice(value = "command", label = "Only as /upload")]
   Command,
   #[choice(value = "bar", label = "In the chat bar")]
   Bar,
   #[choice(value = "menu", label = "In the + menu")]
   Menu,
   #[choice(value = "both", label = "In both")]
   Both,
}

#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum After {
   #[choice(value = "send", label = "Send the link and copy it")]
   Send,
   #[choice(value = "insert", label = "Put the link in the message box")]
   Insert,
}

#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum Look {
   #[choice(value = "preview", label = "The file's name")]
   Name,
   #[choice(value = "link", label = "The whole link")]
   Link,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum Refused {
   #[choice(value = "ask", label = "Ask to upload them")]
   Ask,
   #[choice(value = "always", label = "Upload them")]
   Always,
   #[choice(value = "never", label = "Leave them to Discord")]
   Never,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "host",
      title = "Upload to",
      description = "Anyone who has a file's link can open it. /upload can name another one for \
                     one file",
      default = Host::Litterbox
   )]
   host:        Host,
   #[setting(
      key = "shown",
      title = "Where Upload shows",
      description = "/upload is always there. The + menu takes it on phones, Windows and Linux. \
                     Elsewhere it is in the chat bar",
      default = Shown::Menu
   )]
   shown:       Shown,
   #[setting(
      key = "refused",
      title = "Files too large for Discord",
      description = "Files up to 1 GB you drop, paste or add that Discord won't take. Only on \
                     Windows and Linux. With Nitro, Discord tries to shrink videos and pictures \
                     itself, so those stay with it",
      default = Refused::Ask
   )]
   refused:     Refused,
   #[setting(key = "after", title = "After an upload", default = After::Send)]
   after:       After,
   #[setting(
      key = "look",
      title = "Links show as",
      description = "The link to a picture goes out alone, and Discord hides it when it draws the \
                     picture",
      default = Look::Name
   )]
   look:        Look,
   #[setting(
      key = "keep",
      title = "Keep files for",
      description = "Nobody can delete a file sooner. One kept until someone opens it gets no \
                     preview, which would open it",
      default = Keep::Day
   )]
   keep:        Keep,
   #[setting(
      key = "randomName",
      title = "Random file names",
      description = "Whoever opens the link sees 12 random letters and digits in place of the \
                     file's name",
      default = false
   )]
   random_name: bool,
}

#[derive(sunbird_sdk::ToJson)]
struct Message<'a> {
   content: &'a str,
}

/// What Discord says is wrong.
#[derive(sunbird_sdk::FromJson)]
struct Refusal {
   message: Option<String>,
}

/// An `/upload` whose picker has yet to open.
struct Asked {
   place: Place,
   host:  Option<Host>,
}

thread_local! {
   static COMMAND: RefCell<Option<Command>> = const { RefCell::new(None) };
   static BUTTON: RefCell<Option<(Node, Mounted)>> = const { RefCell::new(None) };
   static ROW: RefCell<Option<Action>> = const { RefCell::new(None) };
   /// Hears presses on "Retry" while there are uploads.
   static CLICKS: RefCell<Option<Mounted>> = const { RefCell::new(None) };
   /// Has Discord ask about files it refuses.
   static REFUSED: RefCell<Option<RefusedFiles>> = const { RefCell::new(None) };
   /// The limit of the refused files that wait for the user's answer.
   static LIMIT: Cell<u64> = const { Cell::new(0) };
   static ASKED: RefCell<VecDeque<Asked>> = const { RefCell::new(VecDeque::new()) };
   /// Uploads under way and those that failed, oldest first.
   static JOBS: RefCell<Vec<Rc<Job>>> = const { RefCell::new(Vec::new()) };
   static TICKING: Cell<bool> = const { Cell::new(false) };
}

/// `name` in ASCII, and without what would end a quoted header or the code it
/// shows as. poo.wang fails on a letter past Latin-1, after counting the
/// upload.
fn plain_name(name: &str) -> String {
   name
      .chars()
      .map(|letter| {
         match letter {
            ' '..='~' if !matches!(letter, '"' | '\\' | '`') => letter,
            _ => '_',
         }
      })
      .collect()
}

/// 12 random letters and digits in place of `name`, which keeps its ending.
fn random_name(name: &str) -> String {
   // SplitMix64 of the clock. The link has a random id of its own, so the name
   // only has to tell nothing.
   let mut bits = now().wrapping_add(0x9E37_79B9_7F4A_7C15);
   bits = (bits ^ (bits >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
   bits = (bits ^ (bits >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
   bits ^= bits >> 31;
   let mut random = String::new();
   for _ in 0..12 {
      random.push(char::from(
         b"0123456789abcdefghijklmnopqrstuvwxyz"[(bits % 36) as usize],
      ));
      bits /= 36;
   }
   // Anything else after a dot is part of the name.
   if let Some((stem, kind)) = name.rsplit_once('.')
      && !stem.is_empty()
      && (1..=16).contains(&kind.len())
      && kind.bytes().all(|byte| byte.is_ascii_alphanumeric())
   {
      let tar = if stem.to_ascii_lowercase().ends_with(".tar") {
         4
      } else {
         0
      };
      random.push_str(&name[stem.len() - tar..]);
   }
   random
}

/// Lets the user pick a file and uploads it for `place`.
async fn pick(place: Place, host: Option<Host>) {
   let (Some(channel), Some(me)) = (place.channel, current_user()) else {
      return toast("Open a channel to send a file in");
   };
   match file_picker::open().await {
      Ok(Some(file)) => upload(file, place, channel, me, host).await,
      Ok(None) => {},
      Err(why) => toast(&format!("Can't upload: {why}")),
   }
}

/// Uploads `file` to `host`, else the one in the settings, for `channel` as
/// `me`.
async fn upload(file: PickedFile, place: Place, channel: u64, me: u64, host: Option<Host>) {
   let options = Options::load();
   let host = host.unwrap_or(options.host);
   let name = file.name();
   if file.size() == 0 {
      return toast("The file is empty");
   }
   let title = if options.random_name {
      random_name(&name)
   } else {
      name
   };
   let name = plain_name(&title);
   let job = Rc::new(Job::new(file, title, name, host, place, channel, me));
   JOBS.with_borrow_mut(|jobs| jobs.push(Rc::clone(&job)));
   run(job).await;
}

/// Whether the user wants `files`, which are over `limit` bytes, uploaded.
async fn wants(files: &[PickedFile], limit: u64) -> bool {
   let options = Options::load();
   if options.refused == Refused::Always {
      return true;
   }
   let limit = size(limit);
   let host = options.host.name();
   let (title, text) = match files {
      [file] => {
         (
            "Upload this file to a host?",
            format!(
               "{} is {}, and Discord takes {limit} here. It would go to {host}, where anyone \
                with its link can open it.",
               file.name(),
               size(file.size()),
            ),
         )
      },
      _ => {
         (
            "Upload these files to a host?",
            format!(
               "{} files are over the {limit} Discord takes here. They would go to {host}, where \
                anyone with their links can open them.",
               files.len(),
            ),
         )
      },
   };
   let answers = ["Upload", "Always upload", "Cancel"].map(|label| {
      Row {
         label:  label.to_owned(),
         icon:   None,
         danger: false,
      }
   });
   match choose(Some(title.to_owned()), Some(text), answers.to_vec()).await {
      Some(0) => true,
      Some(1) => {
         if !set("refused", &Value::Text(Refused::Always.as_str().to_owned())) {
            log_write(Level::Warn, "the answer to upload always is not saved");
         }
         true
      },
      _ => false,
   }
}

/// Has Discord ask about files it refuses, unless the user wants those left to
/// it.
fn watch_refused(refused: Refused) {
   if refused == Refused::Never {
      drop(REFUSED.take());
   } else if REFUSED.with_borrow(Option::is_none) {
      match on_refused_files(Task::Refused.into()) {
         Ok(watch) => REFUSED.set(Some(watch)),
         Err(why) => {
            log_write(
               Level::Info,
               &format!("files too large stay with Discord: {why}"),
            )
         },
      }
   }
}

/// Uploads `job`'s file and delivers its link. One that fails stays, for the
/// "Retry" under its message.
async fn run(job: Rc<Job>) {
   hear_clicks();
   job.begins();
   if !TICKING.replace(true) {
      defer(Task::Tick.into(), 0);
   }
   let options = Options::load();
   match job.host.upload(&job, &options).await {
      Ok(uploaded) => {
         let told = deliver(&uploaded, &options, &job).await;
         // Its message goes with it, now that the link is there.
         JOBS.with_borrow_mut(|jobs| jobs.retain(|known| !Rc::ptr_eq(known, &job)));
         if let Some(told) = told {
            toast(&told);
         }
      },
      Err(why) => {
         job.fails(why);
         JOBS.with_borrow_mut(|jobs| {
            let failed = jobs.iter().filter(|job| job.has_failed()).count();
            if failed > FAILED_KEPT
               && let Some(oldest) = jobs.iter().position(|job| job.has_failed())
            {
               jobs.remove(oldest);
            }
         });
         job.tell();
      },
   }
   hear_clicks();
}

/// Asks for clicks on messages only while one has or may get a "Retry", which
/// takes them only when they are asked for as it is drawn.
fn hear_clicks() {
   let wanted = JOBS.with_borrow(|jobs| !jobs.is_empty());
   CLICKS.with_borrow_mut(|clicks| {
      if !wanted {
         *clicks = None;
      } else if clicks.is_none() {
         match add_message_click(0) {
            Ok(mounted) => *clicks = Some(mounted),
            Err(err) => {
               log_write(
                  Level::Warn,
                  &format!("no click to try an upload again: {}", err.name()),
               );
            },
         }
      }
   });
}

/// `name` as the text of a link, which Discord reads as Markdown but without
/// taking backslashes: a name with a mark in it goes in as code. A long one
/// loses its middle, so that its ending stays.
fn label(name: &str) -> String {
   const LONGEST: usize = 80;
   const ENDING: usize = 20;
   // What can't be seen could leave nothing to click, or turn the ending
   // around.
   let unseen = |letter: char| {
      letter.is_control()
         || matches!(letter, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
   };
   let mut letters: Vec<char> = name
      .chars()
      .filter(|letter| !unseen(*letter))
      .map(|letter| {
         match letter {
            '[' => '(',
            ']' => ')',
            '`' => '\'',
            letter => letter,
         }
      })
      .collect();
   if letters.len() > LONGEST {
      drop(letters.splice(LONGEST - ENDING - 1..letters.len() - ENDING, ['…']));
   }
   let text: String = letters.iter().collect();
   // Discord leaves an underscore inside a word alone.
   let in_word = |at: usize| {
      letters
         .get(at)
         .is_some_and(|letter| letter.is_alphanumeric())
   };
   let marked = text.contains(['*', '<', '>', '\\', '@'])
      || text.contains("~~")
      || text.contains("||")
      || (0..letters.len())
         .any(|at| letters[at] == '_' && !(at > 0 && in_word(at - 1) && in_word(at + 1)));
   match text.trim() {
      "" => "file".to_owned(),
      text if marked => format!("`{text}`"),
      text => text.to_owned(),
   }
}

/// The link to `uploaded`, a file called `name`, as it goes into a message. It
/// never leaves the message empty, whatever Discord draws for the link.
fn link(uploaded: &Uploaded, name: &str, options: &Options) -> String {
   let url = &uploaded.url;
   if uploaded.fragile {
      return format!("<{url}>");
   }
   match options.look {
      Look::Name if uploaded.once || !is_picture(name) => format!("[{}]({url})", label(name)),
      _ => url.clone(),
   }
}

/// Sends the link to `uploaded` or types it, and returns what to tell the user
/// when the chat doesn't show it.
async fn deliver(uploaded: &Uploaded, options: &Options, job: &Job) -> Option<String> {
   let link = link(uploaded, &job.title, options);
   let why = match (options.after, post(&link, options.after, job).await) {
      (After::Insert, Ok(())) => return None,
      // The message may not show it, when Discord draws no preview.
      (After::Send, Ok(())) => "Sent, and the link is in your clipboard".to_owned(),
      (_, Err(why)) => format!("{why}, so the link is in your clipboard"),
   };
   // A host tells where the file is only once.
   copy(&uploaded.url);
   Some(why)
}

/// Sends `text` to the job's channel or types it there, else says why not.
async fn post(text: &str, after: After, job: &Job) -> Result<(), String> {
   // An upload outlasts a switch to another account.
   let switched = || current_user() != Some(job.me);
   match after {
      After::Send => {
         let answer = send_as(job.me, Write {
            method: WriteMethod::Post,
            path:   format!("/channels/{}/messages", job.channel),
            body:   Some(Message { content: text }.to_json()),
         })
         .await
         .map_err(|_| {
            // A phone sends as the account in front alone.
            if switched() {
               "You switched accounts"
            } else {
               "Discord didn't answer"
            }
            .to_owned()
         })?;
         if (200..300).contains(&answer.status) {
            return Ok(());
         }
         failed("send a link", &format!("status {}", answer.status));
         let why = Refusal::parse(&answer.body)
            .and_then(|refusal| refusal.message)
            .unwrap_or_else(|| format!("status {}", answer.status));
         // Short, since a phone cuts a toast after two lines.
         Err(format!("Discord didn't take it ({why})"))
      },
      After::Insert if switched() => Err("You switched accounts".to_owned()),
      After::Insert => {
         insert_composer_at(job.place, text)
            .map_err(|_| "There is no message box to put it in".to_owned())
      },
   }
}

/// Puts Upload where the user wants it, and in the chat bar where the client's
/// `+` menu takes no rows.
fn show(shown: Shown) {
   drop(BUTTON.take());
   drop(ROW.take());
   if shown == Shown::Command {
      return;
   }
   if shown != Shown::Bar {
      let row = MenuAction {
         row:         Row {
            label:  "Upload to a host".to_owned(),
            icon:   Some(Icon::Mana("CloudUpload".to_owned())),
            danger: false,
         },
         priority:    0,
         conditional: false,
         children:    Vec::new(),
      };
      match add_attach_action(0, &row) {
         Ok(row) => ROW.set(Some(row)),
         Err(err) => {
            log_write(
               Level::Info,
               &format!("no row in the + menu: {}", err.name()),
            );
         },
      }
   }
   if shown == Shown::Menu && ROW.with_borrow(Option::is_some) {
      return;
   }
   let button = Component::Button(Button {
      label:    "Upload to a host".to_owned(),
      icon:     Some(Icon::Svg(GLYPH.to_owned())),
      style:    ButtonStyle::Icon,
      active:   false,
      disabled: false,
   });
   let made = Node::create(Task::Pick.into(), &button)
      .and_then(|node| mount(Slot::ComposerActions.name(), &node).map(|mounted| (node, mounted)));
   match made {
      Ok(made) => BUTTON.set(Some(made)),
      Err(err) => log_write(Level::Info, &format!("no chat bar button: {}", err.name())),
   }
}

struct FileUpload;

#[sunbird_sdk::plugin(
   tags: Task,
   settings: Options,
   platform: ["android", "desktop"],
   grants: [discord_write, http, file_picker, messages],
   description: "Uploads a file with /upload or a button to poo.wang, which keeps it itself or on \
                 Litterbox, and sends its link, which anyone who has it can open (Desktop and Android)",
   version: "1.0.0",
   min_sunbird: "2026.12.27.1915",
   author: "DarkPhilosophy",
)]
impl Plugin for FileUpload {
   async fn init() -> Result<(), String> {
      let command = declare_command(
         Task::Pick.into(),
         "upload",
         "Uploads a file you pick to a host outside Discord, where anyone with its link can open \
          it",
         None,
         &CommandShape::Options(vec![CommandOption {
            name: "host".to_owned(),
            description: "Where it goes, in place of the host in the settings".to_owned(),
            kind: OptionKind::Text,
            choices: Host::ALL
               .into_iter()
               .map(|host| {
                  OptionChoice {
                     name:  host.name().to_owned(),
                     value: ChoiceValue::Text(host.as_str().to_owned()),
                  }
               })
               .collect(),
            ..Default::default()
         }]),
      )
      .map_err(|err| format!("no /upload: {err:?}"))?;
      COMMAND.set(Some(command));
      let options = Options::load();
      show(options.shown);
      watch_refused(options.refused);
      Ok(())
   }

   async fn setting_changed(key: OptionsKey, options: Options) {
      match key {
         OptionsKey::Shown => show(options.shown),
         OptionsKey::Refused => watch_refused(options.refused),
         _ => {},
      }
   }

   async fn invoked(_tag: Task, invocation: Invocation, place: Place) -> Outcome {
      let named = invocation.arguments.into_iter().find_map(|argument| {
         match argument.value {
            OptionValue::Text(host) => Some(host),
            _ => None,
         }
      });
      let host = named.and_then(|named| Host::ALL.into_iter().find(|host| host.as_str() == named));
      ASKED.with_borrow_mut(|asked| asked.push_back(Asked { place, host }));
      // A command has ten seconds to answer, and people take longer to pick.
      defer(Task::Pick.into(), 0);
      Outcome::None
   }

   async fn menu_action(_tag: Task, _child: Option<u32>, _target: MenuTarget, channel: u64) {
      // Two message boxes on screen are a channel's and its thread's, in one
      // server.
      let place = Place {
         channel: Some(channel),
         ..current_place()
      };
      pick(place, None).await;
   }

   async fn ui_event(_tag: Task, event: Event, place: Place) {
      if matches!(event, Event::Press) {
         pick(place, None).await;
      }
   }

   fn takes_refused_files(_tag: Task, why: WhyRefused, sizes: Vec<u64>, limit: u64) -> bool {
      let takes = why == WhyRefused::TooLarge && sizes.iter().all(|&size| size <= LARGEST);
      if takes {
         LIMIT.set(limit);
      }
      takes
   }

   async fn refused_files(_tag: Task, files: Vec<PickedFile>, place: Place) {
      let (Some(channel), Some(me)) = (place.channel, current_user()) else {
         return toast("Open a channel to send a file in");
      };
      if !wants(&files, LIMIT.get()).await {
         return;
      }
      for file in files {
         upload(file, place, channel, me, None).await;
      }
   }

   fn message_clicked(_tag: Task, message: &ClickedMessage) -> bool {
      // The rest of the message is Discord's, with its "Dismiss message".
      let Some(id) = message
         .id()
         .filter(|_| clicked_on() == ClickSpot::Decoration)
      else {
         return false;
      };
      let failed = JOBS.with_borrow(|jobs| {
         jobs
            .iter()
            .any(|job| job.has_failed() && job.is_told_by(id))
      });
      if failed {
         defer(Task::Retry.into(), id);
      }
      failed
   }

   async fn deferred(tag: Task, id: u64) {
      match tag {
         Task::Pick => {
            if let Some(Asked { place, host }) = ASKED.with_borrow_mut(VecDeque::pop_front) {
               pick(place, host).await;
            }
         },
         // Never deferred.
         Task::Refused => {},
         Task::Retry => {
            let job = JOBS.with_borrow(|jobs| {
               jobs
                  .iter()
                  .find(|job| job.has_failed() && job.is_told_by(id))
                  .cloned()
            });
            if let Some(job) = job {
               run(job).await;
            }
         },
         Task::Tick => {
            loop {
               let under_way = JOBS.with_borrow(|jobs| {
                  jobs
                     .iter()
                     .filter(|job| !job.has_failed())
                     .cloned()
                     .collect::<Vec<_>>()
               });
               if under_way.is_empty() {
                  break;
               }
               for job in under_way {
                  job.tell();
               }
               sleep(TICK_MS).await;
            }
            TICKING.set(false);
         },
      }
   }
}
