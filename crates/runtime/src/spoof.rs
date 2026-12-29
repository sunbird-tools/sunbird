//! The platform the client presents itself as, for
//! `gateway-send.spoof-platform`.
//!
//! Discord ends a token the moment it speaks as another platform than the one
//! it signed in as: an Identify or API request whose `os` and `browser` differ
//! from its sign-in's loses the token within a second, however the session
//! got there and whatever its other requests carry. So a platform is chosen
//! for a sign-in, never for a session:
//!
//! - Requests without a token, which sign-ins are, present the platform asked
//!   for. Discord's answer to a sign-in holds the token it made, or a ticket
//!   whose second factor goes on as that sign-in.
//! - A token speaks as what its sign-in presented from then on, in Identify and
//!   every API request, across launches and whatever is asked for since. One
//!   the client held before Sunbird saw it sign in takes the real platform. An
//!   API request which can't present its token's platform is not sent.
//! - Asking for another platform while signed in changes nothing on the wire:
//!   the account is told that it takes a new sign-in.
//!
//! Only `os` and `browser` change; every other byte stays as Discord's client
//! wrote it, key order included. No token is kept: a sign-in is remembered by
//! a number made of its token's user id and issue time, never of its secret.

use std::{
   cell::Cell,
   io::ErrorKind,
   ops::Range,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
   },
   time::{
      Duration,
      Instant,
   },
};

use base64::{
   Engine as _,
   alphabet,
   engine::general_purpose::{
      GeneralPurpose,
      NO_PAD,
      STANDARD,
      STANDARD_NO_PAD,
      URL_SAFE_NO_PAD,
   },
};

/// What the client presents itself as: `os`, unless kept, and `browser`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Platform {
   pub os:      Option<String>,
   pub browser: String,
}

/// How many tickets for a second factor are remembered, the newest ones.
const MOST_TICKETS: usize = 32;
/// How long requests are held back, once, while the remembered sign-ins are
/// there but can't be read, as when another program has the file open: a
/// token that signed in as another platform would go out as the real one and
/// end. Past it they go out all the same, since a file that never reads must
/// not keep Discord offline. Shorter than the five seconds after which a
/// system takes an app for hung.
const READ_WAIT: Duration = Duration::from_secs(3);
/// How far this device's clock may be ahead of Discord's, in seconds.
const CLOCKS_APART: u64 = 600;

/// When Discord issued `token`, in Unix seconds, from its middle part: four
/// bytes counting from 1970 or from 2011.
fn issued_at(token: &str) -> Option<u64> {
   const SINCE_2011: u64 = 1_293_840_000;
   // Six symbols hold four bits more than the time, which need not be zero.
   const ISSUED: GeneralPurpose = GeneralPurpose::new(
      &alphabet::URL_SAFE,
      NO_PAD.with_decode_allow_trailing_bits(true),
   );
   let part = token.trim().split('.').nth(1)?;
   let bytes = ISSUED.decode(part.trim_end_matches('=')).ok()?;
   let at = u64::from(u32::from_be_bytes(*bytes.first_chunk()?));
   Some(if at < SINCE_2011 { at + SINCE_2011 } else { at })
}

/// A sign-in, by the number of its token, and the platform it presented:
/// `None` for the real one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SignIn {
   token:    u64,
   platform: Option<Platform>,
}

/// A sign-in request, by the platform it presented: `None` for the real one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SigningIn {
   platform: Option<Platform>,
   /// When it went out, in Unix seconds.
   at:       u64,
}

struct State {
   /// The platforms asked for, newest last, by request id.
   asked:         Vec<(u64, Platform)>,
   /// Whether the remembered sign-ins were read.
   loaded:        bool,
   /// How long to wait for them yet, while they are there but can't be read.
   patience:      Duration,
   /// Whether `sign_ins` holds some the file does not.
   unsaved:       bool,
   sign_ins:      Vec<SignIn>,
   /// The tokens in `sign_ins` whose platform was assumed before the
   /// remembered sign-ins were read, which may know better.
   assumed:       Vec<u64>,
   /// The last sign-in whose answer can't tell its token, until that shows
   /// up: one which is not seen here, or holds it sealed for the client.
   signing_in:    Option<SigningIn>,
   /// What each sign-in Discord asked for a second factor presented, newest
   /// last, by the number of the ticket it goes on with.
   tickets_given: Vec<(u64, Option<Platform>)>,
   /// The token each account spoke with last, in a request or an Identify.
   spoken:        Vec<(u64, u64)>,
}

impl State {
   const fn new() -> Self {
      Self {
         asked:         Vec::new(),
         loaded:        false,
         patience:      READ_WAIT,
         unsaved:       false,
         sign_ins:      Vec::new(),
         assumed:       Vec::new(),
         signing_in:    None,
         tickets_given: Vec::new(),
         spoken:        Vec::new(),
      }
   }

   /// The newest platform asked for, `None` for the real one.
   fn wanted(&self) -> Option<Platform> {
      self.asked.last().map(|(_, platform)| platform.clone())
   }

   /// What `user`'s token speaks as, once one of its requests went out.
   fn spoken(&self, user: u64) -> Option<&Option<Platform>> {
      let (_, token) = self.spoken.iter().find(|(own, _)| *own == user)?;
      self
         .sign_ins
         .iter()
         .find(|sign_in| sign_in.token == *token)
         .map(|sign_in| &sign_in.platform)
   }

   /// What a sign-in request presents: the platform asked for, and with the
   /// `ticket` of a sign-in that takes a second factor what that one did. It
   /// is the real one when the file at `store` can't be written, as the next
   /// launch would not know the token and have it speak as that.
   fn signs_in_as(&mut self, ticket: Option<u64>, store: Option<&Path>) -> Option<Platform> {
      if let Some((_, presented)) = self
         .tickets_given
         .iter()
         .find(|(own, _)| Some(*own) == ticket)
      {
         return presented.clone();
      }
      let wanted = self.wanted()?;
      self.unsaved = !self.save(store);
      if self.unsaved {
         log::error!("platform: a sign-in can't be remembered, it presents the real platform");
         return None;
      }
      Some(wanted)
   }

   /// The platform `token` signed in as, and whether it was learnt just now,
   /// the first time the token showed up. `None` for a credential which is
   /// no user's token: those go out as the client wrote them.
   fn platform_of(&mut self, token: &str) -> Option<(Option<Platform>, bool)> {
      let (user, number) = sign_in_of(token)?;
      let known = self
         .sign_ins
         .iter()
         .find(|sign_in| sign_in.token == number)
         .map(|sign_in| sign_in.platform.clone());
      let learnt = known.is_none();
      let platform = known.unwrap_or_else(|| {
         // A sign-in whose answer did not tell its token made one issued
         // since. One Discord handed a signed-in account in place of its old
         // one takes what that one spoke as. One the client held before any
         // sign-in was seen takes the real platform.
         let presented = self
            .signing_in
            .take_if(|sign_in| issued_at(token).is_some_and(|at| at + CLOCKS_APART >= sign_in.at))
            .map(|sign_in| sign_in.platform);
         if presented.is_none() && !self.loaded {
            self.assumed.push(number);
         }
         let platform = presented
            .or_else(|| self.spoken(user).cloned())
            .unwrap_or(None);
         self.keep(number, platform.clone());
         platform
      });
      match self.spoken.iter_mut().find(|(own, _)| *own == user) {
         Some((_, spoken)) => *spoken = number,
         None => self.spoken.push((user, number)),
      }
      Some((platform, learnt))
   }

   /// Keep even the real platform. A forgotten token can look like a
   /// replacement for another token of the same account.
   fn keep(&mut self, number: u64, platform: Option<Platform>) {
      self.sign_ins.retain(|sign_in| sign_in.token != number);
      self.sign_ins.push(SignIn {
         token: number,
         platform,
      });
      self.unsaved = true;
   }

   /// Whether anything may go out as another platform than the real one: one
   /// is asked for, or a remembered sign-in presented one.
   fn engaged(&self) -> bool {
      !self.asked.is_empty()
         || self
            .sign_ins
            .iter()
            .any(|sign_in| sign_in.platform.is_some())
   }

   /// Puts the `read` sign-ins before the ones learnt since, which win unless
   /// their platform was only assumed.
   fn remember(&mut self, mut read: Vec<SignIn>) {
      let holds = |all: &[SignIn], token| all.iter().any(|sign_in| sign_in.token == token);
      let assumed = std::mem::take(&mut self.assumed);
      self
         .sign_ins
         .retain(|new| !assumed.contains(&new.token) || !holds(&read, new.token));
      read.retain(|old| !holds(&self.sign_ins, old.token));
      read.append(&mut self.sign_ins);
      self.sign_ins = read;
   }

   /// Reads the sign-ins remembered in the file at `path`. One that is there
   /// but can't be read is waited for as long as there is `patience`, then
   /// tried again with each request, and nothing is written before.
   fn load(&mut self, path: &Path) {
      match read_patiently(std::mem::take(&mut self.patience), || std::fs::read(path)) {
         Ok(bytes) => {
            if let Some(sign_ins) = std::str::from_utf8(&bytes).ok().and_then(decode_sign_ins) {
               log::info!("platform: sign-ins remembered: {}", sign_ins.len());
               self.remember(sign_ins);
            } else {
               // It never will read, and saving would wait for it for good.
               // Set aside, what it holds is not written over either.
               if let Err(err) = std::fs::rename(path, path.with_extension("unreadable")) {
                  log::warn!("platform: the unreadable sign-ins can't be set aside yet: {err}");
                  return;
               }
               log::warn!("platform: the remembered sign-ins are unreadable, they are set aside");
            }
         },
         Err(err) if err.kind() == ErrorKind::NotFound => {},
         Err(err) => {
            log::warn!("platform: the remembered sign-ins can't be read yet: {err}");
            return;
         },
      }
      self.loaded = true;
   }

   /// Writes the sign-ins to the file at `store`, and whether that worked.
   /// While it could not be read it is left alone, since what it holds is not
   /// in `self`. Without one they last as long as the process.
   fn save(&self, store: Option<&Path>) -> bool {
      let Some(path) = store else {
         return true;
      };
      if !self.loaded {
         return false;
      }
      crate::atomic_file::replace(path, encode_sign_ins(&self.sign_ins).as_bytes())
         .inspect_err(|err| log::warn!("platform: the sign-ins can't be remembered: {err}"))
         .is_ok()
   }

   /// Notes that `token` asks to sign out, so the account's next token is a
   /// sign-in like any other. What `token` itself speaks as stays remembered:
   /// the request can still fail or be dropped, and a live token must not
   /// change its platform.
   fn signing_out(&mut self, token: &str) {
      if let Some((user, _)) = sign_in_of(token) {
         self.spoken.retain(|(own, _)| *own != user);
      }
   }
}

static STATE: Mutex<State> = Mutex::new(State::new());
/// The file sign-ins are remembered in between launches.
static STORE: OnceLock<PathBuf> = OnceLock::new();

/// Remembers sign-ins in the file at `path` between launches; without it
/// they last as long as the process. Set before the client's first request,
/// which must know what its token signed in as.
pub fn remember_in(path: PathBuf) {
   let _ = STORE.set(path);
}

fn store() -> Option<&'static Path> {
   STORE.get().map(PathBuf::as_path)
}

fn lock() -> MutexGuard<'static, State> {
   let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
   if !state.loaded
      && let Some(path) = store()
   {
      state.load(path);
   }
   state
}

/// What `read` gets of a file, asked again for as long as `patience` while the
/// file is there but can't be read.
fn read_patiently(
   patience: Duration,
   mut read: impl FnMut() -> std::io::Result<Vec<u8>>,
) -> std::io::Result<Vec<u8>> {
   let until = Instant::now() + patience;
   loop {
      match read() {
         Err(err) if err.kind() != ErrorKind::NotFound && Instant::now() < until => {
            std::thread::sleep(Duration::from_millis(50));
         },
         read => return read,
      }
   }
}

fn encode_sign_ins(sign_ins: &[SignIn]) -> String {
   let sign_ins = sign_ins
      .iter()
      .map(|sign_in| {
         serde_json::json!({
            "token": format!("{:016x}", sign_in.token),
            "os": sign_in.platform.as_ref().and_then(|platform| platform.os.clone()),
            "browser": sign_in.platform.as_ref().map(|platform| platform.browser.clone()),
         })
      })
      .collect::<Vec<_>>();
   serde_json::json!({ "v": 1, "sign_ins": sign_ins }).to_string()
}

fn decode_sign_ins(text: &str) -> Option<Vec<SignIn>> {
   let value = serde_json::from_str::<serde_json::Value>(text).ok()?;
   if value.get("v")?.as_u64()? != 1 {
      return None;
   }
   value
      .get("sign_ins")?
      .as_array()?
      .iter()
      .map(|sign_in| {
         let text = |key: &str| {
            sign_in
               .get(key)
               .and_then(serde_json::Value::as_str)
               .map(str::to_owned)
         };
         Some(SignIn {
            token:    u64::from_str_radix(&text("token")?, 16).ok()?,
            platform: text("browser").map(|browser| {
               Platform {
                  os: text("os"),
                  browser,
               }
            }),
         })
      })
      .collect()
}

fn name(platform: Option<&Platform>) -> String {
   platform.map_or_else(
      || "the real platform".to_owned(),
      |platform| {
         format!(
            "{} on {}",
            platform.browser,
            platform.os.as_deref().unwrap_or("the real os")
         )
      },
   )
}

/// Asks for `platform` under `id` until [`withdraw`]: sign-ins present it
/// from now on.
///
/// An account already signed in as another stays as it is, which the one
/// asking tells the user, since only it knows a pick made by hand from the
/// saved one a start asks for again.
pub fn ask(id: u64, platform: Platform) {
   let mut state = lock();
   let before = state.wanted();
   state.asked.retain(|(other, _)| *other != id);
   state.asked.push((id, platform));
   let wanted = state.wanted();
   drop(state);
   if before != wanted {
      log::info!(
         "platform: sign-ins present {} from now on",
         name(wanted.as_ref())
      );
   }
}

/// Stops asking for the platform asked for under `id`.
pub fn withdraw(id: u64) {
   let mut state = lock();
   let before = state.wanted();
   state.asked.retain(|(other, _)| *other != id);
   let wanted = state.wanted();
   drop(state);
   if before != wanted {
      log::info!(
         "platform: sign-ins present {} from now on",
         name(wanted.as_ref())
      );
   }
}

/// What the account in front presents: what its token signed in as, or what
/// a sign-in would present while nobody is signed in.
#[must_use]
pub fn current() -> Option<Platform> {
   // Nothing the client sends is changed there.
   if cfg!(target_os = "ios") {
      return REAL.get().cloned();
   }
   let front = crate::account::current_user();
   let state = lock();
   let presented = front.map_or_else(
      || state.wanted(),
      // One not heard of yet takes the real platform with its first request.
      |user| state.spoken(user).cloned().flatten(),
   );
   drop(state);
   presented.or_else(|| REAL.get().cloned())
}

/// Whether a request or an Identify may have to change before it leaves.
///
/// A platform which can't read what the client sends from its first moment
/// holds the client's requests back until it can, while this is true: one
/// which left as the client wrote it would end a token that signed in as
/// another platform.
#[must_use]
pub fn engaged() -> bool {
   lock().engaged()
}

/// The platform the client really runs on, as its first request told it.
static REAL: OnceLock<Platform> = OnceLock::new();

/// Learns the real platform from an `X-Super-Properties` `value` the client
/// wrote.
fn learn_real(value: &str) {
   if REAL.get().is_some() {
      return;
   }
   let Some(properties) =
      decode(value).and_then(|(_, json)| serde_json::from_str::<serde_json::Value>(&json).ok())
   else {
      return;
   };
   let text = |key: &str| {
      properties
         .get(key)
         .and_then(serde_json::Value::as_str)
         .map(str::to_owned)
   };
   if let Some(browser) = text("browser") {
      let real = Platform {
         os: text("os"),
         browser,
      };
      log::info!("platform: the client is {}", name(Some(&real)));
      let _ = REAL.set(real);
   }
}

/// The account `authorization` is a user's token of, `None` for every other
/// credential.
#[must_use]
pub fn account_of(authorization: &str) -> Option<u64> {
   sign_in_of(authorization).map(|(user, _)| user)
}

/// The account `token` signs in, and a number which tells its sign-in from
/// every other: read off the token's user id and issue time, the two parts
/// of it which are no secret. `None` for anything but a user's token; a
/// credential of an unknown format is never guessed at.
fn sign_in_of(token: &str) -> Option<(u64, u64)> {
   let mut parts = token.trim().splitn(3, '.');
   let (id, issued, _secret) = (parts.next()?, parts.next()?, parts.next()?);
   if id.len() > 28 || issued.is_empty() {
      return None;
   }
   let bytes = URL_SAFE_NO_PAD.decode(id.trim_end_matches('=')).ok()?;
   let user = std::str::from_utf8(&bytes).ok()?.parse().ok()?;
   Some((
      user,
      number_of(id.bytes().chain(*b".").chain(issued.bytes())),
   ))
}

/// A number that tells `bytes` from others where they are not to be kept:
/// FNV-1a, which every build and machine computes the same.
fn number_of(bytes: impl Iterator<Item = u8>) -> u64 {
   bytes.fold(0xCBF2_9CE4_8422_2325, |hash, byte| {
      (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01B3)
   })
}

/// The number of the ticket a sign-in request with `body` goes on with. A
/// ticket is a secret like a token, and as little is kept of it.
fn ticket_in(body: &[u8]) -> Option<u64> {
   #[derive(serde::Deserialize)]
   struct Body<'a> {
      ticket: &'a str,
   }

   let body = serde_json::from_slice::<Body<'_>>(body).ok()?;
   Some(number_of(body.ticket.bytes()))
}

/// Whether a request for `method path` without a token signs an account in,
/// and so mints a token which takes the platform the request presented.
fn signs_in(method: &str, path: &str) -> bool {
   method.eq_ignore_ascii_case("POST")
      && (path.starts_with("/auth/") || path.starts_with("/users/@me/remote-auth"))
}

/// What `token` speaks as when that is not the real platform. A sign-in
/// seen for the first time is remembered from here on.
fn speaks_as(token: &str) -> Option<Platform> {
   let mut state = lock();
   let (platform, learnt) = state.platform_of(token)?;
   if learnt {
      log::info!(
         "platform: a new sign-in speaks as {}",
         name(platform.as_ref())
      );
   }
   if state.unsaved {
      // Tried again with the next request while it does not work.
      state.unsaved = !state.save(store());
   }
   platform
}

/// The `X-Super-Properties` a request for `method path` (under the API base)
/// goes out with in place of `super_properties`.
///
/// Given the `authorization` the client gave it, that is what its token
/// signed in as, or the platform asked for when it has none. `None` leaves
/// the request as it is. A second factor's ticket is in its body, which
/// [`rewrite_headers`] reads.
#[must_use]
pub fn request(
   method: &str,
   path: &str,
   authorization: Option<&str>,
   super_properties: &str,
) -> Option<String> {
   let mut value = super_properties.to_owned();
   let presented = present(method, path, authorization, &[], &mut [&mut value]);
   (presented == Presented::Changed).then_some(value)
}

/// `super_properties` with the `os` and `browser` of `platform`.
fn presenting(super_properties: &str, platform: &Platform) -> Option<String> {
   let (engine, json) = decode(super_properties)?;
   Some(engine.encode(with_platform(&json, object_at(&json, &[])?, platform)?))
}

/// What became of a request's `X-Super-Properties`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Presented {
   /// They stay as they are, which presents the real platform.
   AsWritten,
   Changed,
   /// They stay as they are, though the token signed in as another platform.
   Unchangeable,
}

/// Writes the platform a request with `body` speaks as into each of its
/// `X-Super-Properties`, which keep the rest of what they say.
fn present(
   method: &str,
   path: &str,
   authorization: Option<&str>,
   body: &[u8],
   properties: &mut [&mut String],
) -> Presented {
   if let Some(first) = properties.first() {
      learn_real(first);
   }
   let path = path.split('?').next().unwrap_or(path);
   let token = authorization
      .map(str::trim)
      .filter(|value| !value.is_empty());
   let signing_in = token.is_none() && signs_in(method, path);
   let signing_out = method.eq_ignore_ascii_case("POST") && path == "/auth/logout";
   let platform = token.map_or_else(
      || {
         let mut state = lock();
         if signing_in {
            state.signs_in_as(ticket_in(body), store())
         } else {
            state.wanted()
         }
      },
      |token| {
         let platform = speaks_as(token);
         if signing_out {
            // The sign-out itself goes out like the rest of its sign-in.
            lock().signing_out(token);
         }
         platform
      },
   );
   // All of them or none, since each may go out.
   let changed = platform.as_ref().and_then(|platform| {
      properties
         .iter()
         .map(|value| presenting(value, platform))
         .collect::<Option<Vec<_>>>()
   });
   let presented = if changed.is_some() {
      Presented::Changed
   } else if token.is_some()
      // To end the token is what a sign-out is for.
      && !signing_out
      // Asked for by name, the real platform is what they present already.
      && platform.as_ref().is_some_and(|platform| REAL.get() != Some(platform))
   {
      Presented::Unchangeable
   } else {
      Presented::AsWritten
   };
   for (value, changed) in properties.iter_mut().zip(changed.into_iter().flatten()) {
      **value = changed;
   }
   let sign_in = signing_in.then(|| {
      // Properties that could not be changed present the real platform.
      let platform = platform.filter(|_| presented == Presented::Changed);
      log::info!("platform: signing in as {}", name(platform.as_ref()));
      SigningIn {
         platform,
         at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |now| now.as_secs()),
      }
   });
   if sign_in.is_some() {
      lock().signing_in.clone_from(&sign_in);
   }
   SENDING.set(sign_in);
   presented
}

thread_local! {
   /// The sign-in in the request this thread presented last, for [`sent`]. A
   /// request is presented and has its answer watched on one thread, so two
   /// sign-ins sent at once never take each other's platform.
   #[cfg_attr(target_os = "android", allow(
      clippy::missing_const_for_thread_local,
      reason = "fires on Android only, where the initializer is already const"
   ))]
   static SENDING: Cell<Option<SigningIn>> = const { Cell::new(None) };
}

/// The sign-in in the request for `method path` this thread presented last,
/// for the one watching its answer, which hands both to [`answered`].
pub(crate) fn sent(method: &str, path: &str) -> Option<SigningIn> {
   if !signs_in(method, path) {
      return None;
   }
   let sign_in = SENDING.take()?;
   // Its answer tells its token, which is not left to be guessed at.
   let mut state = lock();
   if state.signing_in.as_ref() == Some(&sign_in) {
      state.signing_in = None;
   }
   drop(state);
   Some(sign_in)
}

/// Has the token in Discord's answer to `sign_in` speak as what that
/// presented. A sign-in that failed made no token, and nothing is kept of it.
///
/// The answer holds the token itself, or a ticket that leads to it: they are
/// read in place, and neither they nor an error about them is ever logged.
pub(crate) fn answered(sign_in: SigningIn, status: i32, body: &[u8]) {
   #[derive(Default, serde::Deserialize)]
   #[serde(default)]
   struct Answer<'a> {
      token:           Option<&'a str>,
      /// A QR sign-in's token, which only the client can open.
      encrypted_token: Option<serde::de::IgnoredAny>,
      /// What a second factor goes on with, asked for before there is a token.
      ticket:          Option<&'a str>,
   }

   if !(200..300).contains(&status) {
      return;
   }
   let answer = serde_json::from_slice::<Answer<'_>>(body).unwrap_or_default();
   let mut state = lock();
   if let Some((_, number)) = answer.token.and_then(sign_in_of) {
      log::info!(
         "platform: a new sign-in speaks as {}",
         name(sign_in.platform.as_ref())
      );
      state.keep(number, sign_in.platform);
      state.unsaved = !state.save(store());
   } else if answer.encrypted_token.is_some() {
      state.signing_in = Some(sign_in);
   } else if let Some(ticket) = answer.ticket {
      // Nothing tells of a sign-in given up on the way, so the oldest gives
      // way.
      if state.tickets_given.len() == MOST_TICKETS {
         state.tickets_given.remove(0);
      }
      state
         .tickets_given
         .push((number_of(ticket.bytes()), sign_in.platform));
   }
}

/// A request whose `X-Super-Properties` can't present the platform its token
/// signed in as. Sent as it is, it would end the token.
#[derive(Debug, flub::Error)]
#[error("its X-Super-Properties can't present the platform the account signed in as")]
pub struct Unpresentable;

/// [`rewrite_headers`] for a request whose token a plugin wrote.
///
/// One no sign-in here is known by goes out as the plugin wrote it, and is
/// not remembered: it would take the place of the account's own, or the
/// platform of a sign-in under way.
pub fn rewrite_plugin_headers(
   method: &str,
   url: &str,
   headers: &mut [(String, String)],
   body: &[u8],
) -> Result<(), Unpresentable> {
   let known = |token: &str| {
      sign_in_of(token).is_some_and(|(_, number)| {
         lock().sign_ins.iter().any(|sign_in| sign_in.token == number)
      })
   };
   let own = headers
      .iter()
      .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
      .all(|(_, token)| known(token));
   if own {
      rewrite_headers(method, url, headers, body)
   } else {
      Ok(())
   }
}

/// Puts what [`request`] answers into `headers`, a request for `url` with
/// `body`. When that is not possible they stay as they are, and must not go
/// out.
pub fn rewrite_headers(
   method: &str,
   url: &str,
   headers: &mut [(String, String)],
   body: &[u8],
) -> Result<(), Unpresentable> {
   let Some(path) = crate::discord::api_path(url) else {
      return Ok(());
   };
   let at = |name: &str| {
      headers
         .iter()
         .position(|(own, _)| own.eq_ignore_ascii_case(name))
   };
   // Any a plugin wrote in another case is changed too, since each may go out.
   if at("x-super-properties").is_none() {
      return Ok(());
   }
   let authorization = at("authorization").map(|at| headers[at].1.clone());
   let mut properties = headers
      .iter_mut()
      .filter(|(name, _)| name.eq_ignore_ascii_case("x-super-properties"))
      .map(|(_, value)| value)
      .collect::<Vec<_>>();
   match present(
      method,
      path,
      authorization.as_deref(),
      body,
      &mut properties,
   ) {
      Presented::AsWritten | Presented::Changed => Ok(()),
      Presented::Unchangeable => Err(Unpresentable),
   }
}

/// The account an Identify signs in. `None` for every other frame, and for
/// an Identify whose credential is no user's token.
#[must_use]
pub fn identifies(frame: &str) -> Option<u64> {
   if !frame.contains("\"properties\"") || op(frame)? != 2 {
      return None;
   }
   let token = string_at(frame, &["d"], "token")?;
   account_of(&frame[token.start + 1..token.end - 1])
}

/// An Identify presenting what its token signed in as, changing only the
/// two property values. `None` for every other frame, and for an Identify
/// of the real platform.
#[must_use]
pub fn frame(frame: &str) -> Option<String> {
   if !frame.contains("\"properties\"") || op(frame)? != 2 {
      return None;
   }
   let token = string_at(frame, &["d"], "token")?;
   let Some(platform) = speaks_as(&frame[token.start + 1..token.end - 1]) else {
      log::info!("platform: Identify as the real platform");
      return None;
   };
   let Some(edited) = object_at(frame, &["d", "properties"])
      .and_then(|properties| with_platform(frame, properties, &platform))
   else {
      // Kept back like a request it would leave the account without a session
      // for good. One whose token ends can sign in again.
      log::error!(
         "platform: an Identify has no os and browser to change, it goes out as the client wrote \
          it"
      );
      return None;
   };
   log::info!("platform: Identify as {}", name(Some(&platform)));
   Some(edited)
}

/// The span of the string value of `key` in the object at `path`.
fn string_at(json: &str, path: &[&str], key: &str) -> Option<Range<usize>> {
   members(json, object_at(json, path)?)?
      .into_iter()
      .find(|(name, value)| &json[name.clone()] == key && json[value.clone()].starts_with('"'))
      .map(|(_, value)| value)
}

/// `json` with each span of `edits` replaced by its text.
fn apply(json: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
   edits.sort_by_key(|(at, _)| std::cmp::Reverse(at.start));
   let mut out = json.to_owned();
   for (at, text) in edits {
      out.replace_range(at, &text);
   }
   out
}

/// The base64 engine `value` was written with, and its JSON.
fn decode(value: &str) -> Option<(&'static base64::engine::GeneralPurpose, String)> {
   let value = value.trim();
   let padded = value.ends_with('=') || value.len() % 4 == 0;
   let engine = if padded { &STANDARD } else { &STANDARD_NO_PAD };
   Some((engine, String::from_utf8(engine.decode(value).ok()?).ok()?))
}

fn platform_edits(
   json: &str,
   object: Range<usize>,
   platform: &Platform,
) -> Option<Vec<(Range<usize>, String)>> {
   let members = members(json, object)?;
   let value_of = |key: &str| {
      members
         .iter()
         .find(|(name, _)| json[name.clone()] == *key)
         .map(|(_, value)| value.clone())
   };
   let text_at = |key: &str| value_of(key).filter(|at| json[at.clone()].starts_with('"'));
   let mut edits = vec![(text_at("browser")?, json_string(&platform.browser))];
   if let Some(os) = &platform.os {
      edits.push((text_at("os")?, json_string(os)));
   }

   Some(edits)
}

/// `json` with the object at `object` presenting `platform`, every other byte
/// as it was.
fn with_platform(json: &str, object: Range<usize>, platform: &Platform) -> Option<String> {
   Some(apply(json, platform_edits(json, object, platform)?))
}

fn json_string(text: &str) -> String {
   serde_json::to_string(text).unwrap_or_else(|_| String::from("\"\""))
}

/// The frame's `op`, read without parsing the rest.
fn op(frame: &str) -> Option<u64> {
   let object = object_at(frame, &[])?;
   members(frame, object)?
      .into_iter()
      .find(|(name, _)| &frame[name.clone()] == "op")
      .and_then(|(_, value)| frame[value].trim().parse().ok())
}

/// The span, braces included, of the object reached from the top one by
/// `path`'s keys.
fn object_at(json: &str, path: &[&str]) -> Option<Range<usize>> {
   let start = skip_space(json.as_bytes(), 0);
   let mut object = start..value_end(json.as_bytes(), start)?;
   for key in path {
      object = members(json, object)?
         .into_iter()
         .find(|(name, _)| json[name.clone()] == **key)
         .map(|(_, value)| value)?;
   }
   json
      .as_bytes()
      .get(object.start)
      .is_some_and(|&b| b == b'{')
      .then_some(object)
}

/// The members of the object spanning `object`: each key's text between its
/// quotes and its value's span.
fn members(json: &str, object: Range<usize>) -> Option<Vec<(Range<usize>, Range<usize>)>> {
   let bytes = json.as_bytes();
   if bytes.get(object.start) != Some(&b'{') {
      return None;
   }
   let mut out = Vec::new();
   let mut at = skip_space(bytes, object.start + 1);
   if bytes.get(at) == Some(&b'}') {
      return Some(out);
   }
   loop {
      if bytes.get(at) != Some(&b'"') {
         return None;
      }
      let key_end = string_end(bytes, at)?;
      let key = at + 1..key_end - 1;
      at = skip_space(bytes, key_end);
      if bytes.get(at) != Some(&b':') {
         return None;
      }
      let value_start = skip_space(bytes, at + 1);
      let value_end = value_end(bytes, value_start)?;
      out.push((key, value_start..value_end));
      at = skip_space(bytes, value_end);
      match bytes.get(at) {
         Some(b',') => at = skip_space(bytes, at + 1),
         Some(b'}') if at + 1 == object.end => return Some(out),
         _ => return None,
      }
   }
}

fn skip_space(bytes: &[u8], mut at: usize) -> usize {
   while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
      at += 1;
   }
   at
}

/// The index past the string whose opening quote is at `at`.
fn string_end(bytes: &[u8], at: usize) -> Option<usize> {
   let mut i = at + 1;
   while let Some(&b) = bytes.get(i) {
      match b {
         b'\\' => i += 2,
         b'"' => return Some(i + 1),
         _ => i += 1,
      }
   }
   None
}

/// The index past the value that starts at `at`.
fn value_end(bytes: &[u8], at: usize) -> Option<usize> {
   match *bytes.get(at)? {
      b'"' => string_end(bytes, at),
      b'{' | b'[' => {
         let mut depth = 0_usize;
         let mut i = at;
         while let Some(&b) = bytes.get(i) {
            match b {
               b'"' => {
                  i = string_end(bytes, i)?;
                  continue;
               },
               b'{' | b'[' => depth += 1,
               b'}' | b']' => {
                  depth -= 1;
                  if depth == 0 {
                     return Some(i + 1);
                  }
               },
               _ => {},
            }
            i += 1;
         }
         None
      },
      _ => {
         let mut i = at;
         while bytes
            .get(i)
            .is_some_and(|&b| !matches!(b, b',' | b'}' | b']') && !b.is_ascii_whitespace())
         {
            i += 1;
         }
         (i > at).then_some(i)
      },
   }
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::discord::{
      InFlight,
      run_response_hooks,
      watch_response,
   };

   fn platform(os: &str, browser: &str) -> Platform {
      Platform {
         os:      Some(os.to_owned()),
         browser: browser.to_owned(),
      }
   }

   /// A token of `user`, issued at `issued` once that is six symbols long,
   /// with a secret which no test reads.
   fn token(user: u64, issued: &str) -> String {
      format!(
         "{}.{issued:A<6}.fixture",
         URL_SAFE_NO_PAD.encode(user.to_string())
      )
   }

   /// A token of `user` issued `at` that Unix time.
   fn token_at(user: u64, at: u64) -> String {
      let at = u32::try_from(at).unwrap();
      token(user, &URL_SAFE_NO_PAD.encode(at.to_be_bytes()))
   }

   fn now() -> u64 {
      std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()
   }

   fn number(token: &str) -> u64 {
      sign_in_of(token).unwrap().1
   }

   /// A sign-in from before any token here was issued.
   fn signing_in(platform: Option<&Platform>) -> SigningIn {
      SigningIn {
         platform: platform.cloned(),
         at:       0,
      }
   }

   fn properties(os: &str, browser: &str) -> String {
      STANDARD.encode(format!(
         r#"{{"os":"{os}","browser":"{browser}","release_channel":"stable","client_build_number":7}}"#
      ))
   }

   #[test]
   fn a_token_only_a_plugin_wrote_is_not_remembered() {
      let url = "https://discord.com/api/v9/users/@me";
      let native = properties("Linux", "Discord Client");
      let sent = |token: &str| {
         let mut headers = [("Authorization", token), ("X-Super-Properties", &native)]
            .map(|(name, value)| (name.to_owned(), value.to_owned()));
         rewrite_plugin_headers("GET", url, &mut headers, &[]).unwrap();
         let [_, (_, properties)] = headers;
         properties
      };

      let foreign = token(880, "a");
      assert_eq!(sent(&foreign), native);
      let state = lock();
      assert!(state.spoken(880).is_none());
      assert!(!state.sign_ins.iter().any(|sign_in| sign_in.token == number(&foreign)));
      drop(state);

      // One an account here signed in with goes out as that did.
      let own = token(881, "a");
      lock().keep(number(&own), Some(platform("Playstation", "Discord Embedded")));
      assert_eq!(sent(&own), properties("Playstation", "Discord Embedded"));
   }

   #[test]
   fn a_token_keeps_the_platform_its_sign_in_presented() {
      let mut state = State::new();
      let console = platform("Playstation", "Discord Embedded");
      let mobile = platform("Android", "Discord Android");
      let first = token(1, "a");
      // Held before any sign-in was seen: the real platform.
      assert_eq!(state.platform_of(&first), Some((None, true)));
      assert_eq!(state.platform_of(&first), Some((None, false)));
      // A sign-in's token takes what the sign-in presented, once.
      state.signing_in = Some(signing_in(Some(&console)));
      let second = token(2, "a");
      assert_eq!(
         state.platform_of(&second),
         Some((Some(console.clone()), true))
      );
      assert_eq!(state.signing_in, None);
      // Whatever is asked for since, and whoever signs in next.
      state.asked.push((7, mobile.clone()));
      state.signing_in = Some(signing_in(Some(&mobile)));
      assert_eq!(
         state.platform_of(&second),
         Some((Some(console.clone()), false))
      );
      assert_eq!(state.platform_of(&first), Some((None, false)));
      assert_eq!(
         state.signing_in,
         Some(signing_in(Some(&mobile))),
         "a known token is no sign-in"
      );
      let third = token(3, "a");
      assert_eq!(
         state.platform_of(&third),
         Some((Some(mobile.clone()), true))
      );
      assert_eq!(state.spoken(2), Some(&Some(console.clone())));
      assert_eq!(state.spoken(3), Some(&Some(mobile)));
      assert_eq!(state.spoken(4), None);
      // The same account signing in again is another sign-in.
      state.signing_in = Some(signing_in(None));
      assert_eq!(state.platform_of(&token(2, "b")), Some((None, true)));
      assert_eq!(
         state.platform_of(&second),
         Some((Some(console), false)),
         "the older sign-in is still what it was"
      );
   }

   #[test]
   fn only_another_platform_than_the_real_one_engages() {
      let mut state = State::new();
      assert!(!state.engaged());
      // Tokens of the real platform go out as the client wrote them.
      assert_eq!(state.platform_of(&token(1, "a")), Some((None, true)));
      assert!(!state.engaged());
      // A platform asked for may be what the next sign-in presents.
      state.asked.push((7, platform("Xbox", "Discord Embedded")));
      assert!(state.engaged());
      state.asked.clear();
      assert!(!state.engaged());
      // A sign-in which presented one speaks as it whatever is asked for.
      state.signing_in = Some(signing_in(Some(&platform("Xbox", "Discord Embedded"))));
      assert!(state.platform_of(&token(2, "a")).is_some());
      assert!(state.engaged());
      // Asking to sign out changes nothing for a token that may live on.
      state.signing_out(&token(2, "a"));
      assert!(state.engaged());
      assert_eq!(
         state.platform_of(&token(2, "a")),
         Some((Some(platform("Xbox", "Discord Embedded")), false))
      );
   }

   #[test]
   fn sign_ins_read_late_do_not_replace_newer_ones() {
      let console = platform("Xbox", "Discord Embedded");
      let mut state = State::new();
      state.signing_in = Some(signing_in(Some(&console)));
      state.platform_of(&token(1, "a"));
      let (_, known) = sign_in_of(&token(1, "a")).unwrap();
      let sign_in = |token| {
         SignIn {
            token,
            platform: None,
         }
      };
      state.remember(vec![sign_in(5), sign_in(known)]);
      let kept = state.sign_ins.iter().map(|sign_in| sign_in.token).collect::<Vec<_>>();
      assert_eq!(kept, [5, known]);
      assert_eq!(state.platform_of(&token(1, "a")), Some((Some(console), false)));
   }

   #[test]
   fn a_token_discord_hands_a_signed_in_account_speaks_as_the_one_it_replaces() {
      let mut state = State::new();
      let console = platform("Xbox", "Discord Embedded");
      state.signing_in = Some(signing_in(Some(&console)));
      assert_eq!(
         state.platform_of(&token(1, "a")),
         Some((Some(console.clone()), true))
      );
      assert_eq!(
         state.platform_of(&token(1, "b")),
         Some((Some(console.clone()), true))
      );
      // Another account never borrows it.
      assert_eq!(state.platform_of(&token(2, "a")), Some((None, true)));
      assert_eq!(
         state.platform_of(&token(1, "c")),
         Some((Some(console), true))
      );
      state.signing_in = Some(signing_in(None));
      assert_eq!(state.platform_of(&token(3, "a")), Some((None, true)));
      // Signed out, the account's next token is a sign-in like any other.
      state.signing_out(&token(3, "a"));
      assert_eq!(state.spoken(3), None);
      assert_eq!(state.platform_of(&token(3, "b")), Some((None, true)));
   }

   #[test]
   fn only_user_tokens_are_told_apart_and_never_by_their_secret() {
      let (user, number) = sign_in_of("MQ.issued.secret").unwrap();
      assert_eq!(user, 1);
      assert_eq!(sign_in_of("MQ.issued.other-secret"), Some((1, number)));
      assert_eq!(sign_in_of(" MQ.issued.secret "), Some((1, number)));
      assert_ne!(sign_in_of("MQ.later.secret"), Some((1, number)));
      assert_ne!(sign_in_of("Mg.issued.secret").unwrap().1, number);
      for other in [
         "",
         "not-a-token",
         "MQ.issued",
         "MQ..secret",
         "mfa.issued.secret",
         "Bearer MQ.issued.secret",
         "Bot MQ.issued.secret",
      ] {
         assert_eq!(sign_in_of(other), None, "{other}");
      }
      let mut state = State::new();
      assert_eq!(state.platform_of("Bearer abc"), None);
      assert_eq!(state.sign_ins.len(), 0);
   }

   #[test]
   fn only_an_identify_names_the_account_it_signs_in() {
      let identify = |token: &str| {
         format!(
            r#"{{"op":2,"d":{{"token":"{token}","properties":{{"os":"Linux","browser":"Discord Client"}}}}}}"#
         )
      };
      assert_eq!(identifies(&identify("MTAw.issued.secret")), Some(100));
      assert_eq!(identifies(&identify("MjAw.issued.secret")), Some(200));
      assert_eq!(identifies(&identify("Bot abc")), None);
      // A Resume holds a token too, and so may a session kept in the back.
      assert_eq!(
         identifies(r#"{"op":6,"d":{"token":"MTAw.issued.secret","session_id":"s","seq":1}}"#),
         None
      );
      assert_eq!(identifies(r#"{"op":3,"d":{"properties":{}}}"#), None);
   }

   #[test]
   fn sign_ins_are_remembered_between_launches() {
      let mut state = State::new();
      let console = platform("Playstation", "Discord Embedded");
      state.signing_in = Some(signing_in(Some(&console)));
      state.platform_of(&token(1, "a"));
      state.signing_in = Some(signing_in(Some(&Platform {
         os:      None,
         browser: "Discord Embedded".to_owned(),
      })));
      state.platform_of(&token(2, "a"));
      state.platform_of(&token(3, "a"));
      let text = encode_sign_ins(&state.sign_ins);
      assert!(!text.contains("fixture"), "{text}");
      assert_eq!(decode_sign_ins(&text), Some(state.sign_ins.clone()));
      let mut next = State::new();
      next.sign_ins = decode_sign_ins(&text).unwrap();
      assert_eq!(
         next.platform_of(&token(1, "a")),
         Some((Some(console), false))
      );
      assert_eq!(next.platform_of(&token(3, "a")), Some((None, false)));
      for unreadable in [
         "",
         "{}",
         r#"{"v":2,"sign_ins":[]}"#,
         r#"{"v":1,"sign_ins":[{"token":"x"}]}"#,
      ] {
         assert_eq!(decode_sign_ins(unreadable), None, "{unreadable}");
      }
      assert_eq!(
         decode_sign_ins(r#"{"v":1,"sign_ins":[]}"#),
         Some(Vec::new())
      );
   }

   /// Held by a test which goes through the process-wide state, as the hooks
   /// do.
   fn wire() -> MutexGuard<'static, ()> {
      static WIRE: Mutex<()> = Mutex::new(());
      WIRE.lock().unwrap_or_else(PoisonError::into_inner)
   }

   /// The `os` and `browser` in changed properties, whose rest is kept.
   fn named(value: Option<String>) -> Option<String> {
      let json = String::from_utf8(STANDARD.decode(value?).unwrap()).unwrap();
      let all = serde_json::from_str::<serde_json::Value>(&json).unwrap();
      assert_eq!(all["release_channel"], "stable");
      assert_eq!(all["client_build_number"], 7);
      Some(format!(
         "{}/{}",
         all["os"].as_str().unwrap(),
         all["browser"].as_str().unwrap()
      ))
   }

   #[test]
   #[expect(
      clippy::too_many_lines,
      reason = "one sign-in from its start to its end"
   )]
   fn the_wire_carries_what_each_token_signed_in_as() {
      let _wire = wire();
      let native = properties("Linux", "Discord Client");
      let held = token(9001, "held");
      // Nothing asked for: sign-ins and a token held before stay as they are.
      assert_eq!(request("POST", "/auth/login", None, &native), None);
      assert_eq!(request("GET", "/users/@me", Some(&held), &native), None);
      ask(900, platform("Playstation", "Discord Embedded"));
      assert_eq!(
         named(request("GET", "/experiments", None, &native)).as_deref(),
         Some("Playstation/Discord Embedded")
      );
      assert_eq!(
         request("GET", "/users/@me", Some(&held), &native),
         None,
         "the token held before stays real"
      );
      assert_eq!(
         named(request("POST", "/auth/login?x=1", None, &native)).as_deref(),
         Some("Playstation/Discord Embedded")
      );
      // Another platform is asked for while the sign-in is under way.
      ask(901, platform("Android", "Discord Android"));
      withdraw(900);
      let fresh = token(9002, "fresh");
      let identify = format!(
         r#"{{"op":2,"d":{{"token":"{fresh}","properties":{{"os":"Linux","browser":"Discord Client","design_id":0}},"compress":false}}}}"#
      );
      assert_eq!(
         frame(&identify).unwrap(),
         identify.replace(
            r#""os":"Linux","browser":"Discord Client""#,
            r#""os":"Playstation","browser":"Discord Embedded""#
         )
      );
      assert_eq!(
         named(request("GET", "/users/@me", Some(&fresh), &native)).as_deref(),
         Some("Playstation/Discord Embedded")
      );
      assert_eq!(
         named(request("GET", "/experiments", None, &native)).as_deref(),
         Some("Android/Discord Android")
      );
      // Resume and every other frame are the client's own.
      assert_eq!(
         frame(&format!(
            r#"{{"op":6,"d":{{"token":"{fresh}","session_id":"s","seq":1}}}}"#
         )),
         None
      );
      assert_eq!(frame(r#"{"op":3,"d":{"properties":{}}}"#), None);
      assert_eq!(
         frame(&identify.replace(&fresh, &held)),
         None,
         "the real platform"
      );
      let mut headers = vec![
         ("Authorization".to_owned(), fresh.clone()),
         ("X-Super-Properties".to_owned(), native.clone()),
      ];
      let me = "https://discord.com/api/v9/users/@me";
      rewrite_headers("GET", me, &mut headers, &[]).unwrap();
      assert_eq!(headers[0].1, fresh);
      assert_eq!(
         named(Some(headers[1].1.clone())).as_deref(),
         Some("Playstation/Discord Embedded")
      );
      // The sign-out goes out as its sign-in did, and so does what the token
      // still sends after it, since a sign-out can fail.
      assert_eq!(
         named(request("POST", "/auth/logout", Some(&fresh), &native)).as_deref(),
         Some("Playstation/Discord Embedded")
      );
      withdraw(901);
      assert_eq!(
         named(request("GET", "/users/@me", Some(&fresh), &native)).as_deref(),
         Some("Playstation/Discord Embedded")
      );
      assert_eq!(request("GET", "/experiments", None, &native), None);

      // Each of two headers keeps the rest of its own properties.
      ask(902, platform("Xbox", "Discord Embedded"));
      let canary = STANDARD
         .encode(r#"{"os":"Linux","browser":"Discord Client","release_channel":"canary"}"#);
      let mut headers = vec![
         ("X-Super-Properties".to_owned(), native.clone()),
         ("x-super-properties".to_owned(), canary),
      ];
      rewrite_headers(
         "GET",
         "https://discord.com/api/v9/experiments",
         &mut headers,
         &[],
      )
      .unwrap();
      assert_eq!(
         named(Some(headers[0].1.clone())).as_deref(),
         Some("Xbox/Discord Embedded")
      );
      let second = String::from_utf8(STANDARD.decode(&headers[1].1).unwrap()).unwrap();
      assert_eq!(
         second,
         r#"{"os":"Xbox","browser":"Discord Embedded","release_channel":"canary"}"#
      );
      // A sign-in whose properties can't be changed presents the real
      // platform, and so does its token.
      assert_eq!(request("POST", "/auth/login", None, "no properties"), None);
      assert_eq!(
         request("GET", "/users/@me", Some(&token_at(77, now())), &native),
         None
      );
      // One of two that can't be changed keeps both as they are, and has a
      // request whose token signed in as another platform kept back.
      let partial = STANDARD.encode(r#"{"browser":"Discord Client"}"#);
      let mut headers = vec![
         ("X-Super-Properties".to_owned(), native.clone()),
         ("x-super-properties".to_owned(), partial.clone()),
      ];
      let url = "https://discord.com/api/v9/experiments";
      assert!(
         rewrite_headers("GET", url, &mut headers, &[]).is_ok(),
         "no token to lose"
      );
      headers.push(("Authorization".to_owned(), held));
      assert!(
         rewrite_headers("GET", url, &mut headers, &[]).is_ok(),
         "the real platform"
      );
      headers[2].1 = fresh;
      assert!(rewrite_headers("GET", url, &mut headers, &[]).is_err());
      assert_eq!([&headers[0].1, &headers[1].1], [&native, &partial]);
      withdraw(902);
   }

   /// Sends a sign-in as a platform does: what it presents, and the watch on
   /// its answer.
   fn sign_in(path: &str) -> (Option<String>, InFlight) {
      sign_in_with(path, "")
   }

   /// [`sign_in`] with a `body`.
   fn sign_in_with(path: &str, body: &str) -> (Option<String>, InFlight) {
      let native = properties("Linux", "Discord Client");
      let url = format!("https://discord.com/api/v9{path}");
      let mut headers = [("X-Super-Properties".to_owned(), native.clone())];
      rewrite_headers("POST", &url, &mut headers, body.as_bytes()).unwrap();
      let watched = watch_response("POST", &url).expect("its answer is watched");
      let [(_, sent)] = headers;
      (named((sent != native).then_some(sent)), watched)
   }

   /// Has Discord answer a sign-in, which the client gets as it came.
   fn answer(sign_in: InFlight, status: i32, body: &str) {
      let got = run_response_hooks(sign_in, status, body.as_bytes().to_vec());
      assert_eq!(got, (status, body.as_bytes().to_vec()));
   }

   /// What a request with `token` speaks as, `None` for the real platform.
   fn speaks(token: &str) -> Option<String> {
      let native = properties("Linux", "Discord Client");
      named(request("GET", "/users/@me", Some(token), &native))
   }

   #[test]
   fn a_sign_in_gives_its_platform_to_the_token_in_its_answer_alone() {
      let _wire = wire();
      let console = Some("Playstation/Discord Embedded");
      ask(910, platform("Playstation", "Discord Embedded"));

      let (presented, login) = sign_in("/auth/login");
      assert_eq!(presented.as_deref(), console);
      let minted = token_at(9101, now());
      assert_eq!(
         speaks(&token_at(9102, now() - 60)),
         None,
         "held, before the answer"
      );
      answer(
         login,
         200,
         &format!(r#"{{"user_id":"9101","token":"{minted}"}}"#),
      );
      assert_eq!(
         speaks(&token_at(9103, now() - 60)),
         None,
         "held, after the answer"
      );
      assert_eq!(speaks(&minted).as_deref(), console);

      // One that failed leaves nothing for any other token, whenever issued.
      let (_, failed) = sign_in("/auth/login");
      answer(
         failed,
         400,
         r#"{"code":50035,"message":"Invalid Form Body"}"#,
      );
      assert_eq!(speaks(&token_at(9104, now() + 1)), None);

      // A QR sign-in's token is sealed, so its issue time has to tell it.
      let (_, sealed) = sign_in("/users/@me/remote-auth/login");
      answer(sealed, 200, r#"{"encrypted_token":"c2VhbGVk"}"#);
      assert_eq!(speaks(&token_at(9105, now() - 86_400)), None);
      assert_eq!(speaks(&token_at(9106, now() + 1)).as_deref(), console);
      assert_eq!(speaks(&token_at(9107, now() + 1)), None, "one token alone");
      withdraw(910);
   }

   #[test]
   fn only_a_request_that_would_end_its_token_is_kept_back() {
      let _wire = wire();
      let signed_in_as = |id, user, wanted| {
         ask(id, wanted);
         let (_, login) = sign_in("/auth/login");
         withdraw(id);
         let token = token_at(user, now());
         answer(login, 200, &format!(r#"{{"token":"{token}"}}"#));
         token
      };
      let console = signed_in_as(940, 9401, platform("Xbox", "Discord Embedded"));
      let by_choice = signed_in_as(941, 9402, platform("Linux", "Discord Client"));
      let held = token_at(9403, now() - 60);
      let goes_out = |method: &str, path: &str, token: &str| {
         let url = format!("https://discord.com/api/v9{path}");
         let mut headers = [
            ("Authorization".to_owned(), token.to_owned()),
            ("X-Super-Properties".to_owned(), "unreadable".to_owned()),
         ];
         let goes_out = rewrite_headers(method, &url, &mut headers, &[]).is_ok();
         assert_eq!(headers[1].1, "unreadable");
         goes_out
      };
      assert!(!goes_out("GET", "/users/@me", &console));
      assert!(!goes_out("POST", "/channels/1/messages", &console));
      assert!(goes_out("POST", "/auth/logout", &console), "ends it anyway");
      for real in [&*by_choice, &held, ""] {
         assert!(goes_out("GET", "/users/@me", real), "the real platform");
      }
   }

   #[test]
   fn a_second_factor_goes_on_as_the_sign_in_its_ticket_is_of() {
      let _wire = wire();
      // A sign-in as the platform asked for then, which gets a ticket.
      let ticket_of = |user| {
         let (_, login) = sign_in("/auth/login");
         // It is built like a token, and is none.
         let ticket = token_at(user, now());
         let body = format!(r#"{{"token":null,"mfa":true,"totp":true,"ticket":"{ticket}"}}"#);
         answer(login, 200, &body);
         assert_eq!(speaks(&ticket), None);
         ticket
      };
      let second_factor = |path: &str, ticket: &str| {
         sign_in_with(path, &format!(r#"{{"code":"123456","ticket":"{ticket}"}}"#))
      };
      let (console, mobile) = (
         Some("Xbox/Discord Embedded"),
         Some("Android/Discord Android"),
      );
      ask(920, platform("Xbox", "Discord Embedded"));
      let first = ticket_of(9201);
      assert_eq!(
         speaks(&token_at(9203, now() + 1)),
         None,
         "no token is made yet"
      );
      // Another sign-in gets as far before the first one goes on.
      ask(921, platform("Android", "Discord Android"));
      withdraw(920);
      let second = ticket_of(9202);

      let (presented, wrong_code) = second_factor("/auth/mfa/totp", &first);
      assert_eq!(presented.as_deref(), console);
      answer(wrong_code, 400, r#"{"code":60008}"#);
      let (presented, code) = second_factor("/auth/mfa/totp", &first);
      assert_eq!(presented.as_deref(), console);
      let (presented, other_code) = second_factor("/auth/mfa/sms", &second);
      assert_eq!(presented.as_deref(), mobile);
      let (one, two) = (token_at(9201, now() + 2), token_at(9202, now() + 2));
      answer(other_code, 200, &format!(r#"{{"token":"{two}"}}"#));
      answer(code, 200, &format!(r#"{{"token":"{one}"}}"#));
      assert_eq!(speaks(&one).as_deref(), console);
      assert_eq!(speaks(&two).as_deref(), mobile);

      // A new password asks for the second factor at its own path, and a
      // ticket never heard of is a sign-in like any other.
      ask(922, platform("Playstation", "Discord Embedded"));
      let (presented, reset) = second_factor("/auth/reset", &first);
      assert_eq!(presented.as_deref(), console);
      answer(reset, 500, "");
      for (path, ticket) in [("/auth/mfa/totp", "unheard-of"), ("/auth/login", "")] {
         let (presented, next) = second_factor(path, ticket);
         assert_eq!(presented.as_deref(), Some("Playstation/Discord Embedded"));
         answer(next, 500, "");
      }
      withdraw(921);
      withdraw(922);
   }

   #[test]
   fn two_sign_ins_at_once_keep_their_own_platforms() {
      let _wire = wire();
      let native = properties("Linux", "Discord Client");
      let url = "https://discord.com/api/v9/auth/login";
      let (presented, wait_presented) = std::sync::mpsc::channel();
      let (go_on, wait_go_on) = std::sync::mpsc::channel();
      ask(930, platform("Xbox", "Discord Embedded"));
      let (first, second) = std::thread::scope(|scope| {
         let first = scope.spawn(move || {
            assert!(request("POST", "/auth/login", None, &native).is_some());
            presented.send(()).unwrap();
            wait_go_on.recv().unwrap();
            watch_response("POST", url).unwrap()
         });
         wait_presented.recv().unwrap();
         ask(931, platform("Android", "Discord Android"));
         // Presented and watched while the first one is between the two.
         let (_, second) = sign_in("/auth/login");
         go_on.send(()).unwrap();
         (first.join().unwrap(), second)
      });
      let (one, two) = (token_at(9301, now()), token_at(9302, now()));
      answer(second, 200, &format!(r#"{{"token":"{two}"}}"#));
      answer(first, 200, &format!(r#"{{"token":"{one}"}}"#));
      assert_eq!(speaks(&one).as_deref(), Some("Xbox/Discord Embedded"));
      assert_eq!(speaks(&two).as_deref(), Some("Android/Discord Android"));
      withdraw(930);
      withdraw(931);
   }

   #[test]
   fn a_sign_in_without_a_token_in_its_answer_goes_by_the_issue_time() {
      let console = platform("Xbox", "Discord Embedded");
      let now = 1_797_000_000;
      assert_eq!(issued_at(&token_at(1, now)), Some(now));
      assert_eq!(
         issued_at(&token_at(1, now - 1_293_840_000)),
         Some(now),
         "counted from 2011"
      );
      assert_eq!(
         issued_at("id.GX5Xdp.fixture"),
         Some(1_721_550_326),
         "with bits past the time, as Discord fills them"
      );
      assert_eq!(issued_at("id.GX5Xdp7.fixture"), Some(1_721_550_326));
      let mut state = State::new();
      state.signing_in = Some(SigningIn {
         platform: Some(console.clone()),
         at:       now,
      });
      let held = token_at(1, now - 86_400);
      assert_eq!(state.platform_of(&held), Some((None, true)));
      let unreadable = token(2, "?");
      assert_eq!(state.platform_of(&unreadable), Some((None, true)));
      let minted = token_at(3, now + 1);
      assert_eq!(state.platform_of(&minted), Some((Some(console), true)));
   }

   #[test]
   fn two_tokens_of_one_account_keep_their_platforms_after_many_sign_ins() {
      let console = platform("Xbox", "Discord Embedded");
      let mut state = State::new();
      let (native, other) = (token(1, "a"), token(1, "b"));
      assert_eq!(state.platform_of(&native), Some((None, true)));
      state.signing_in = Some(signing_in(Some(&console)));
      state.platform_of(&other);
      for user in 2..100 {
         state.platform_of(&token(user, "a"));
      }

      let mut next = State::new();
      next.sign_ins = decode_sign_ins(&encode_sign_ins(&state.sign_ins)).unwrap();
      // A forgotten native token would look like a replacement for the other.
      assert_eq!(next.platform_of(&other), Some((Some(console), false)));
      assert_eq!(next.platform_of(&native), Some((None, false)));
   }

   /// An empty folder of its own for the test `name`.
   fn folder(name: &str) -> PathBuf {
      let folder = std::env::temp_dir().join(format!("sunbird-{name}-{}", std::process::id()));
      let _ = std::fs::remove_dir_all(&folder);
      std::fs::create_dir_all(&folder).unwrap();
      folder
   }

   #[test]
   fn sign_ins_that_never_read_are_set_aside_once_and_not_written_over() {
      let folder = folder("unreadable-sign-ins");
      let (path, aside) = (
         folder.join("sign-ins.json"),
         folder.join("sign-ins.unreadable"),
      );
      for unreadable in [&br#"{"v":1,"sign_ins":[{"#[..], b"\xFF\xFE"] {
         std::fs::write(&path, unreadable).unwrap();
         // Something in the way keeps them from being set aside.
         std::fs::create_dir_all(aside.join("in-the-way")).unwrap();
         let mut state = State::new();
         state.load(&path);
         state.platform_of(&token(1, "a"));
         assert!(!state.save(Some(&path)));
         assert_eq!(std::fs::read(&path).unwrap(), unreadable);

         std::fs::remove_dir_all(&aside).unwrap();
         state.load(&path);
         assert!(state.save(Some(&path)), "saving goes on");
         assert_eq!(std::fs::read(&aside).unwrap(), unreadable);
         let mut next = State::new();
         next.load(&path);
         assert_eq!(next.platform_of(&token(1, "a")), Some((None, false)));
         std::fs::remove_file(&aside).unwrap();
      }
      std::fs::remove_dir_all(folder).unwrap();
   }

   #[test]
   fn a_file_that_can_not_be_read_right_now_is_waited_for() {
      let busy = || std::io::Error::from(ErrorKind::PermissionDenied);
      let read = |patience, mut results: Vec<std::io::Result<Vec<u8>>>| {
         let last = read_patiently(patience, || results.remove(0));
         (last.map_err(|err| err.kind()), results.len())
      };
      let long = Duration::from_secs(60);
      let saved = b"saved".to_vec();
      assert_eq!(
         read(long, vec![Err(busy()), Err(busy()), Ok(saved.clone())]),
         (Ok(saved.clone()), 0)
      );
      let missing = Err(ErrorKind::NotFound.into());
      assert_eq!(
         read(long, vec![missing, Ok(saved.clone())]),
         (Err(ErrorKind::NotFound), 1),
         "nothing to wait for"
      );
      assert_eq!(
         read(Duration::ZERO, vec![Err(busy()), Ok(saved)]),
         (Err(ErrorKind::PermissionDenied), 1),
         "out of patience"
      );
   }

   #[test]
   fn sign_ins_that_stay_unreadable_hold_requests_back_only_once() {
      let folder = folder("busy-sign-ins");
      let path = folder.join("sign-ins.json");
      let console = platform("Xbox", "Discord Embedded");
      let held = token(1, "a");
      // A folder in its place is there, and never reads.
      std::fs::create_dir(&path).unwrap();
      let mut state = State::new();
      assert_eq!(state.patience, READ_WAIT);
      state.patience = Duration::from_millis(100);
      let start = Instant::now();
      state.load(&path);
      assert!(start.elapsed() >= Duration::from_millis(100));
      assert_eq!(state.patience, Duration::ZERO, "the next one is not held");
      assert_eq!(state.platform_of(&held), Some((None, true)), "it goes out");
      assert!(!state.save(Some(&path)));

      std::fs::remove_dir(&path).unwrap();
      let saved = SignIn {
         token:    number(&held),
         platform: Some(console.clone()),
      };
      std::fs::write(&path, encode_sign_ins(&[saved])).unwrap();
      state.load(&path);
      assert_eq!(state.platform_of(&held), Some((Some(console), false)));
      std::fs::remove_dir_all(folder).unwrap();
   }

   #[test]
   fn a_sign_in_that_can_not_be_remembered_presents_the_real_platform() {
      let folder = folder("unsaved-sign-ins");
      std::fs::write(folder.join("file"), "").unwrap();
      let console = platform("Xbox", "Discord Embedded");
      let mut state = State::new();
      state.asked.push((1, console.clone()));
      let path = folder.join("sign-ins.json");
      assert_eq!(state.signs_in_as(None, Some(&path)), None, "not read yet");
      state.load(&path);
      assert_eq!(state.signs_in_as(None, Some(&path)), Some(console));
      let blocked = folder.join("file/sign-ins.json");
      assert_eq!(state.signs_in_as(None, Some(&blocked)), None);
      std::fs::remove_dir_all(folder).unwrap();
   }

   #[test]
   fn a_platform_assumed_before_the_sign_ins_were_read_gives_way_to_them() {
      let console = platform("Xbox", "Discord Embedded");
      let (held, fresh) = (token(1, "a"), token(2, "a"));
      let mut state = State::new();
      assert_eq!(state.platform_of(&held), Some((None, true)), "assumed");
      state.signing_in = Some(signing_in(None));
      assert_eq!(state.platform_of(&fresh), Some((None, true)), "presented");
      let saved = |token: &str| {
         SignIn {
            token:    number(token),
            platform: Some(console.clone()),
         }
      };
      state.loaded = true;
      state.remember(vec![saved(&held), saved(&fresh)]);
      assert_eq!(state.spoken(1), Some(&Some(console.clone())));
      assert_eq!(state.spoken(2), Some(&None));
      assert_eq!(state.platform_of(&held), Some((Some(console.clone()), false)));
      assert_eq!(state.platform_of(&fresh), Some((None, false)));
   }

   #[test]
   fn a_restored_token_does_not_answer_for_a_newer_one_of_its_account() {
      let console = platform("Xbox", "Discord Embedded");
      let (older, newer) = (token(1, "a"), token(1, "b"));
      let mut state = State::new();
      assert_eq!(state.platform_of(&older), Some((None, true)), "assumed");
      state.signing_in = Some(signing_in(None));
      assert_eq!(state.platform_of(&newer), Some((None, true)), "presented");
      state.remember(vec![SignIn {
         token:    number(&older),
         platform: Some(console.clone()),
      }]);
      assert_eq!(state.spoken(1), Some(&None));
      assert_eq!(state.platform_of(&newer), Some((None, false)));
      assert_eq!(state.platform_of(&older), Some((Some(console), false)));
   }

   #[test]
   fn only_platform_fields_change_even_with_adjacent_trailing_client_properties() {
      let json =
         r#"{"os":"Linux","browser":"Discord Client","design_id":0,"os_version_is_release":true}"#;
      let edited =
         with_platform(json, 0..json.len(), &platform("Android", "Discord Android")).unwrap();
      assert_eq!(
         edited,
         r#"{"os":"Android","browser":"Discord Android","design_id":0,"os_version_is_release":true}"#
      );
      let kept = Platform {
         os:      None,
         browser: "Discord Embedded".to_owned(),
      };
      assert_eq!(
         with_platform(json, 0..json.len(), &kept).unwrap(),
         r#"{"os":"Linux","browser":"Discord Embedded","design_id":0,"os_version_is_release":true}"#
      );
      assert_eq!(with_platform(r#"{"os":"Linux"}"#, 0..14, &kept), None);
   }

   #[test]
   fn reads_members_around_nested_values_and_spaces() {
      let json = r#" { "a" : [1, {"b":"}"}] , "c":"d\"e", "f": {"g": 2} } "#;
      let object = object_at(json, &[]).unwrap();
      let keys = members(json, object)
         .unwrap()
         .into_iter()
         .map(|(key, value)| (json[key].to_owned(), json[value].to_owned()))
         .collect::<Vec<_>>();
      assert_eq!(keys, [
         ("a".to_owned(), r#"[1, {"b":"}"}]"#.to_owned()),
         ("c".to_owned(), r#""d\"e""#.to_owned()),
         ("f".to_owned(), r#"{"g": 2}"#.to_owned()),
      ]);
      assert_eq!(&json[object_at(json, &["f"]).unwrap()], r#"{"g": 2}"#);
      assert_eq!(op(r#"{"d":{"op":9},"op": 2 }"#), Some(2));
   }
}
