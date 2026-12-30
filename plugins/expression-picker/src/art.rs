//! The first frames of Discord's animated stickers, drawn once and kept in the
//! plugin's database, since each animation is a hundred kilobytes and more.

use std::{
   cell::RefCell,
   collections::{
      HashMap,
      HashSet,
   },
   future::Future,
   pin::Pin,
   rc::Rc,
   task::Poll,
};

use crate::{
   lottie,
   sunbird::plugin::{
      database::{
         self,
         Value,
      },
      http::{
         Method,
         Request,
         fetch,
      },
      log::{
         Level,
         write,
      },
   },
};

/// How many are fetched at once.
pub const BATCH: usize = 8;
/// How large a picture is drawn, more than a tile shows.
const SIDE: u32 = 240;

thread_local! {
   static ART: RefCell<HashMap<u64, Rc<str>>> = RefCell::default();
   /// The ones that could not be drawn, which are not asked for again.
   static BROKEN: RefCell<HashSet<u64>> = RefCell::default();
}

/// Makes the place the drawings are kept in.
pub async fn prepare() {
   let made = database::execute(
      "CREATE TABLE IF NOT EXISTS art (id TEXT PRIMARY KEY, svg TEXT NOT NULL)".to_owned(),
      Vec::new(),
   )
   .await;
   if let Err(err) = made {
      write(
         Level::Warn,
         &format!("the drawn stickers are not kept: {err}"),
      );
   }
}

/// The picture of drawn sticker `id`, once there is one.
pub fn of(id: u64) -> Option<String> {
   ART.with_borrow(|art| Some(format!("data:image/svg+xml,{}", art.get(&id)?)))
}

pub fn missing(id: u64) -> bool {
   ART.with_borrow(|art| !art.contains_key(&id))
      && BROKEN.with_borrow(|broken| !broken.contains(&id))
}

/// Gets `ids`, from the database or else drawn anew from Discord's files.
pub async fn get(ids: &[u64]) {
   let marks = vec!["?"; ids.len()].join(",");
   let kept = database::query(
      format!("SELECT id, svg FROM art WHERE id IN ({marks})"),
      ids.iter().map(|id| Value::Text(id.to_string())).collect(),
   )
   .await;
   for row in kept.map(|kept| kept.rows).unwrap_or_default() {
      if let [Value::Text(id), Value::Text(svg)] = row.as_slice()
         && let Ok(id) = id.parse()
      {
         ART.with_borrow_mut(|art| art.insert(id, Rc::from(svg.as_str())));
      }
   }
   let left = ids
      .iter()
      .copied()
      .filter(|id| missing(*id))
      .collect::<Vec<_>>();
   let drawn = all(left.iter().map(|&id| Box::pin(draw(id)) as Work).collect()).await;
   for (id, svg) in left.into_iter().zip(drawn) {
      let svg = match svg {
         Ok(svg) => svg,
         Err(err) => {
            write(Level::Warn, &format!("a sticker was not drawn: {err}"));
            BROKEN.with_borrow_mut(|broken| broken.insert(id));
            continue;
         },
      };
      ART.with_borrow_mut(|art| art.insert(id, Rc::from(svg.as_str())));
      let _ = database::execute(
         "INSERT OR REPLACE INTO art (id, svg) VALUES (?, ?)".to_owned(),
         vec![Value::Text(id.to_string()), Value::Text(svg)],
      )
      .await;
   }
}

async fn draw(id: u64) -> Result<String, String> {
   let response = fetch(Request {
      method:  Method::Get,
      url:     format!("https://cdn.discordapp.com/stickers/{id}.json"),
      headers: Vec::new(),
      body:    None,
   })
   .await
   .map_err(|err| format!("{err:?}"))?;
   if response.status != 200 {
      return Err(format!("status {}", response.status));
   }
   let text = String::from_utf8(response.body).map_err(|err| err.to_string())?;
   // The first frame, which Discord shows of a sticker at rest.
   lottie::picture(&text, 0.0, SIDE).ok_or_else(|| "not an animation".to_owned())
}

type Work = Pin<Box<dyn Future<Output = Result<String, String>>>>;

/// Runs `works` at the same time and gives their results in order.
async fn all(mut works: Vec<Work>) -> Vec<Result<String, String>> {
   let mut done = works.iter().map(|_| None).collect::<Vec<_>>();
   std::future::poll_fn(move |cx| {
      for (work, done) in works.iter_mut().zip(&mut done) {
         if done.is_none()
            && let Poll::Ready(result) = work.as_mut().poll(cx)
         {
            *done = Some(result);
         }
      }
      if done.iter().all(Option::is_some) {
         Poll::Ready(std::mem::take(&mut done).into_iter().flatten().collect())
      } else {
         Poll::Pending
      }
   })
   .await
}
