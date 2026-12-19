//! The account's voice call and its Go Live share, as Discord plays them for
//! `discord-write.share-screen` and `stop-stream`, with the voice state
//! updates the gateway sends for them.

use phoenix_runtime::{
   Share,
   ShareSource,
   ShareSources,
};

use crate::recorder::ACCOUNT;

/// The account's own share in its call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stream {
   /// The screen, window or camera shared, by the id Go Live lists it under.
   pub source:  String,
   pub sound:   bool,
   /// Others see a preview of it, which Discord decides when it starts.
   pub preview: bool,
}

#[derive(Default)]
pub struct GoLive {
   /// The server and voice channel the account is in.
   call:         Option<(u64, u64)>,
   screens:      Vec<ShareSource>,
   cameras:      Vec<ShareSource>,
   front:        Option<ShareSource>,
   stream:       Option<Stream>,
   /// What the account's last share started with, from any path.
   last:         Option<Share>,
   /// Sunbird missed this build's share op, so it neither sets a share's
   /// sound nor notes what a share captures.
   missed:       bool,
   /// The account's setting that hides its streams' previews.
   previews_off: bool,
   /// Cameras plugged in and windows opened so far, which number the next
   /// one's id.
   made:         usize,
   /// The `VOICE_STATE_UPDATE` frames the gateway has yet to deliver.
   updates:      Vec<String>,
}

impl GoLive {
   /// Puts the account in voice channel `channel` of `server`. Joining another
   /// call ends the share of the one before.
   pub fn join(&mut self, server: u64, channel: u64) {
      self.call = Some((server, channel));
      self.stream = None;
      self.tell();
   }

   /// A new display, listed after the ones before, and its id.
   pub fn add_screen(&mut self, name: &str) -> String {
      let id = format!("screen-handle:{}", 65_537 + self.screens.len());
      self.screens.push(ShareSource {
         id:   id.clone(),
         name: name.to_owned(),
      });
      id
   }

   /// A new camera or capture card, and the id a share of it names.
   pub fn add_camera(&mut self, name: &str) -> String {
      self.made += 1;
      let id = format!(r"camera:\\?\USB#VID_{:04X}", self.made);
      self.cameras.push(ShareSource {
         id:   id.clone(),
         name: name.to_owned(),
      });
      id
   }

   pub fn unplug_camera(&mut self, camera: &str) {
      self.cameras.retain(|listed| listed.id != camera);
   }

   /// Puts a window titled `title` in front of Discord, and gives its id.
   pub fn front_window(&mut self, title: &str) -> String {
      self.made += 1;
      let id = format!("window:{}", 1_000 + self.made);
      self.front = Some(ShareSource {
         id:   id.clone(),
         name: title.to_owned(),
      });
      id
   }

   pub fn stream(&self) -> Option<Stream> {
      self.stream.clone()
   }

   pub const fn previews_off(&self) -> bool {
      self.previews_off
   }

   pub const fn set_previews_off(&mut self, off: bool) {
      self.previews_off = off;
   }

   pub const fn miss(&mut self) {
      self.missed = true;
   }

   pub const fn missed(&self) -> bool {
      self.missed
   }

   pub fn sources(&self) -> ShareSources {
      ShareSources {
         screens:      self.screens.clone(),
         cameras:      self.cameras.clone(),
         front_window: self.front.clone(),
      }
   }

   pub fn last(&self) -> Option<Share> {
      self.last.clone().filter(|_| !self.missed)
   }

   /// Shares display `at` from Discord's own picker, with sound, or switches
   /// the running share to it as Change Stream does.
   pub fn share_from_picker(&mut self, at: usize) {
      if let Some(screen) = self.screens.get(at) {
         let source = screen.id.clone();
         self.share(&source, true);
      }
   }

   /// What Go Live's start does with `source`: shares it, or switches the
   /// running share to it in place. Outside a call, and for a source Go Live
   /// doesn't list, it does nothing. `sound` without the shim is refused
   /// before Discord.
   pub fn start(&mut self, source: &str, sound: Option<bool>) {
      // Discord's saved Go Live sound, which this Discord keeps on.
      self.share(source, sound.unwrap_or(true));
   }

   fn share(&mut self, source: &str, sound: bool) {
      let listed = self
         .screens
         .iter()
         .chain(&self.cameras)
         .chain(&self.front)
         .any(|listed| listed.id == source);
      if self.call.is_none() || !listed {
         return;
      }
      let preview = self
         .stream
         .as_ref()
         .map_or(!self.previews_off, |running| running.preview);
      let started = self.stream.is_none();
      self.stream = Some(Stream {
         source: source.to_owned(),
         sound,
         preview,
      });
      self.last = Some(Share {
         source: source.to_owned(),
         sound,
      });
      if started {
         self.tell();
      }
   }

   /// Stops the account's share when `key` is its stream's. Discord sends any
   /// other key to the gateway, which ignores it.
   pub fn stop(&mut self, key: &str) {
      if self.stream.is_some() && self.key().as_deref() == Some(key) {
         self.stream = None;
         self.tell();
      }
   }

   /// The key Discord gives the account's share in its call.
   fn key(&self) -> Option<String> {
      let (server, channel) = self.call?;
      Some(format!("guild:{server}:{channel}:{ACCOUNT}"))
   }

   /// Queues the voice state update the gateway sends for the account now.
   fn tell(&mut self) {
      let state = serde_json::json!({
         "user_id": ACCOUNT.to_string(),
         "session_id": "harness",
         "guild_id": self.call.map(|(server, _)| server.to_string()),
         "channel_id": self.call.map(|(_, channel)| channel.to_string()),
         "self_mute": true,
         "self_deaf": false,
         "self_video": false,
         "self_stream": self.stream.is_some(),
         "mute": false,
         "deaf": false,
         "suppress": false,
      });
      self
         .updates
         .push(format!(r#"{{"t":"VOICE_STATE_UPDATE","d":{state}}}"#));
   }

   /// The voice state updates the gateway has yet to deliver, oldest first.
   pub fn take_updates(&mut self) -> Vec<String> {
      std::mem::take(&mut self.updates)
   }
}
