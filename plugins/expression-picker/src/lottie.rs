//! One frame of a Lottie animation as an SVG picture: the shapes, groups,
//! parents, nested compositions, masks and mattes Discord's own stickers are
//! made of. What a sticker doesn't use, like effects, is left out.

use std::{
   collections::HashMap,
   fmt::Write as _,
};

/// JSON as it is read here: an animation holds tens of thousands of values,
/// too many to ask the host for one by one.
#[derive(Debug, Default)]
enum Json {
   #[default]
   Null,
   Number(f64),
   Text(String),
   List(Vec<Self>),
   Object(Vec<(String, Self)>),
}

static NULL: Json = Json::Null;

impl Json {
   fn read(text: &str) -> Option<Self> {
      let mut at = 0;
      Self::value(text.as_bytes(), &mut at, 0)
   }

   fn value(text: &[u8], at: &mut usize, depth: usize) -> Option<Self> {
      /// Deeper than any sticker nests.
      const DEEPEST: usize = 200;

      if depth > DEEPEST {
         return None;
      }
      blank(text, at);
      match text.get(*at)? {
         b'{' => {
            *at += 1;
            let mut fields = Vec::new();
            loop {
               blank(text, at);
               match text.get(*at)? {
                  b'}' => break,
                  b',' => *at += 1,
                  _ => {
                     let key = string(text, at)?;
                     blank(text, at);
                     if *text.get(*at)? != b':' {
                        return None;
                     }
                     *at += 1;
                     fields.push((key, Self::value(text, at, depth + 1)?));
                  },
               }
            }
            *at += 1;
            Some(Self::Object(fields))
         },
         b'[' => {
            *at += 1;
            let mut items = Vec::new();
            loop {
               blank(text, at);
               match text.get(*at)? {
                  b']' => break,
                  b',' => *at += 1,
                  _ => items.push(Self::value(text, at, depth + 1)?),
               }
            }
            *at += 1;
            Some(Self::List(items))
         },
         b'"' => string(text, at).map(Self::Text),
         _ => {
            let from = *at;
            while text
               .get(*at)
               .is_some_and(|c| !matches!(c, b',' | b']' | b'}') && !c.is_ascii_whitespace())
            {
               *at += 1;
            }
            let word = std::str::from_utf8(&text[from..*at]).ok()?;
            Some(match word {
               "true" => Self::Number(1.0),
               "false" => Self::Number(0.0),
               "null" => Self::Null,
               word => Self::Number(word.parse().ok()?),
            })
         },
      }
   }

   fn get(&self, key: &str) -> &Self {
      match self {
         Self::Object(fields) => {
            fields
               .iter()
               .find(|(name, _)| name == key)
               .map_or(&NULL, |(_, value)| value)
         },
         _ => &NULL,
      }
   }

   fn items(&self) -> &[Self] {
      match self {
         Self::List(items) => items,
         _ => &[],
      }
   }

   const fn number(&self) -> Option<f64> {
      match self {
         Self::Number(number) => Some(*number),
         _ => None,
      }
   }

   fn text(&self) -> &str {
      match self {
         Self::Text(text) => text,
         _ => "",
      }
   }

   fn on(&self) -> bool {
      self.number().is_some_and(|number| number != 0.0)
   }

   /// A number, or a list of them.
   fn numbers(&self) -> Vec<f64> {
      match self {
         Self::Number(number) => vec![*number],
         list => list.items().iter().filter_map(Self::number).collect(),
      }
   }
}

fn blank(text: &[u8], at: &mut usize) {
   while text.get(*at).is_some_and(u8::is_ascii_whitespace) {
      *at += 1;
   }
}

fn string(text: &[u8], at: &mut usize) -> Option<String> {
   if *text.get(*at)? != b'"' {
      return None;
   }
   *at += 1;
   let from = *at;
   while *text.get(*at)? != b'"' {
      // Escapes only occur in names, which nothing here reads.
      *at += if text[*at] == b'\\' { 2 } else { 1 };
   }
   let read = String::from_utf8_lossy(text.get(from..*at)?).into_owned();
   *at += 1;
   Some(read)
}

/// How far along a keyframe's easing curve `x` is: the `y` of the cubic from
/// (0, 0) to (1, 1) with these handles, where its `x` is that.
fn ease(out: (f64, f64), into: (f64, f64), x: f64) -> f64 {
   let cubic = |a: f64, b: f64, t: f64| {
      let left = 1.0 - t;
      3.0 * left * left * t * a + 3.0 * left * t * t * b + t * t * t
   };
   let (mut low, mut high) = (0.0, 1.0);
   for _ in 0..24 {
      let middle = f64::midpoint(low, high);
      if cubic(out.0, into.0, middle) < x {
         low = middle;
      } else {
         high = middle;
      }
   }
   cubic(out.1, into.1, low)
}

/// The keyframes around `frame` of an animated `property`, and how far the
/// value is between their two.
fn between(property: &Json, frame: f64) -> Option<(&Json, &Json, f64)> {
   let keys = property.get("k").items();
   let time = |key: &Json| key.get("t").number().unwrap_or(0.0);
   let at = keys.iter().rposition(|key| time(key) <= frame).unwrap_or(0);
   let key = keys.get(at)?;
   let next = keys.get(at + 1);
   let from = key.get("s");
   // Older files keep the end in the keyframe, newer ones start the next at it.
   let to = match key.get("e") {
      Json::Null => next.map_or(from, |next| next.get("s")),
      end => end,
   };
   let from = if matches!(from, Json::Null) && at > 0 {
      keys[at - 1].get("e")
   } else {
      from
   };
   let Some(next) = next.filter(|_| frame > time(key) && !key.get("h").on()) else {
      return Some((from, from, 0.0));
   };
   let span = time(next) - time(key);
   let x = if span > 0.0 {
      ((frame - time(key)) / span).clamp(0.0, 1.0)
   } else {
      0.0
   };
   let handle = |name: &str| {
      let handle = key.get(name);
      let first = |axis: &str| handle.get(axis).numbers().first().copied();
      Some((first("x")?, first("y")?))
   };
   let share = match (handle("o"), handle("i")) {
      (Some(out), Some(into)) => ease(out, into, x),
      _ => x,
   };
   Some((from, to, share))
}

/// Whether `property` changes over time.
fn moves(property: &Json) -> bool {
   property.get("k").items().first().is_some_and(
      |key| matches!(key, Json::Object(fields) if fields.iter().any(|(name, _)| name == "t")),
   )
}

/// `property`'s numbers at `frame`.
fn numbers(property: &Json, frame: f64) -> Vec<f64> {
   if !moves(property) {
      return property.get("k").numbers();
   }
   let Some((from, to, share)) = between(property, frame) else {
      return Vec::new();
   };
   from
      .numbers()
      .iter()
      .zip(to.numbers())
      .map(|(from, to)| (to - from).mul_add(share, *from))
      .collect()
}

fn number(property: &Json, frame: f64, without: f64) -> f64 {
   numbers(property, frame).first().copied().unwrap_or(without)
}

fn point(property: &Json, frame: f64, without: f64) -> (f64, f64) {
   if property.get("s").on() {
      // Split into its axes.
      return (
         number(property.get("x"), frame, without),
         number(property.get("y"), frame, without),
      );
   }
   let at = numbers(property, frame);
   (
      at.first().copied().unwrap_or(without),
      at.get(1).copied().unwrap_or(without),
   )
}

/// An affine map as SVG's `matrix` lists it.
type Matrix = [f64; 6];

const STILL: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// First `inner`, then `outer`.
fn both(outer: &Matrix, inner: &Matrix) -> Matrix {
   let [a, b, c, d, e, f] = *outer;
   let [p, q, r, s, t, u] = *inner;
   [
      a.mul_add(p, c * q),
      b.mul_add(p, d * q),
      a.mul_add(r, c * s),
      b.mul_add(r, d * s),
      a.mul_add(t, c * u) + e,
      b.mul_add(t, d * u) + f,
   ]
}

/// A layer's or a group's transform.
fn matrix(transform: &Json, frame: f64) -> Matrix {
   let anchor = point(transform.get("a"), frame, 0.0);
   let place = point(transform.get("p"), frame, 0.0);
   let scale = point(transform.get("s"), frame, 100.0);
   let turn = number(transform.get("r"), frame, 0.0).to_radians();
   let skew = number(transform.get("sk"), frame, 0.0).to_radians();
   let axis = number(transform.get("sa"), frame, 0.0).to_radians();
   let rotation = |angle: f64| {
      let (sin, cos) = angle.sin_cos();
      [cos, sin, -sin, cos, 0.0, 0.0]
   };
   let mut map = both(&[1.0, 0.0, 0.0, 1.0, place.0, place.1], &rotation(turn));
   if skew != 0.0 {
      map = both(&map, &rotation(-axis));
      map = both(&map, &[1.0, 0.0, (-skew).tan(), 1.0, 0.0, 0.0]);
      map = both(&map, &rotation(axis));
   }
   map = both(&map, &[
      scale.0 / 100.0,
      0.0,
      0.0,
      scale.1 / 100.0,
      0.0,
      0.0,
   ]);
   both(&map, &[1.0, 0.0, 0.0, 1.0, -anchor.0, -anchor.1])
}

/// Cubic curves: where they start, then two handles and an end each.
#[derive(Clone, Debug, Default)]
struct Curve {
   start:  (f64, f64),
   curves: Vec<[(f64, f64); 3]>,
   closed: bool,
}

fn pairs(list: &Json) -> Vec<(f64, f64)> {
   list
      .items()
      .iter()
      .map(|pair| {
         let pair = pair.numbers();
         (
            pair.first().copied().unwrap_or(0.0),
            pair.get(1).copied().unwrap_or(0.0),
         )
      })
      .collect()
}

/// The path `property` is at `frame`.
fn bezier(property: &Json, frame: f64) -> Option<Curve> {
   // In a keyframe the path is the one item of a list.
   let shape = |value: &Json| shape_of(value.items().first().unwrap_or(value));
   let (from, to, share) = if moves(property) {
      let (from, to, share) = between(property, frame)?;
      (shape(from)?, shape(to)?, share)
   } else {
      let still = shape(property.get("k"))?;
      (still.clone(), still, 0.0)
   };
   let mix = |from: &[(f64, f64)], to: &[(f64, f64)]| {
      from
         .iter()
         .zip(to)
         .map(|(from, to)| {
            (
               (to.0 - from.0).mul_add(share, from.0),
               (to.1 - from.1).mul_add(share, from.1),
            )
         })
         .collect::<Vec<_>>()
   };
   let vertices = mix(&from.0, &to.0);
   let into = mix(&from.1, &to.1);
   let out = mix(&from.2, &to.2);
   let closed = from.3;
   let start = *vertices.first()?;
   let count = vertices.len();
   let add = |a: (f64, f64), b: (f64, f64)| (a.0 + b.0, a.1 + b.1);
   let last = if closed { count } else { count - 1 };
   let curves = (0..last)
      .map(|at| {
         let next = (at + 1) % count;
         [
            add(vertices[at], *out.get(at).unwrap_or(&(0.0, 0.0))),
            add(vertices[next], *into.get(next).unwrap_or(&(0.0, 0.0))),
            vertices[next],
         ]
      })
      .collect();
   Some(Curve {
      start,
      curves,
      closed,
   })
}

type Shape = (Vec<(f64, f64)>, Vec<(f64, f64)>, Vec<(f64, f64)>, bool);

fn shape_of(value: &Json) -> Option<Shape> {
   let vertices = pairs(value.get("v"));
   (!vertices.is_empty()).then(|| {
      (
         vertices,
         pairs(value.get("i")),
         pairs(value.get("o")),
         value.get("c").on(),
      )
   })
}

/// How far a circle's handles are from its points, for a radius of 1.
const ROUND: f64 = 0.552_284_749_8;

fn ellipse(item: &Json, frame: f64) -> Curve {
   let (x, y) = point(item.get("p"), frame, 0.0);
   let (w, h) = point(item.get("s"), frame, 0.0);
   let (rx, ry) = (w / 2.0, h / 2.0);
   let (hx, hy) = (rx * ROUND, ry * ROUND);
   Curve {
      start:  (x, y - ry),
      curves: vec![
         [(x + hx, y - ry), (x + rx, y - hy), (x + rx, y)],
         [(x + rx, y + hy), (x + hx, y + ry), (x, y + ry)],
         [(x - hx, y + ry), (x - rx, y + hy), (x - rx, y)],
         [(x - rx, y - hy), (x - hx, y - ry), (x, y - ry)],
      ],
      closed: true,
   }
}

fn rectangle(item: &Json, frame: f64) -> Curve {
   let (x, y) = point(item.get("p"), frame, 0.0);
   let (w, h) = point(item.get("s"), frame, 0.0);
   let r = number(item.get("r"), frame, 0.0)
      .min(w / 2.0)
      .min(h / 2.0)
      .max(0.0);
   let (left, right, top, bottom) = (x - w / 2.0, x + w / 2.0, y - h / 2.0, y + h / 2.0);
   let k = r * (1.0 - ROUND);
   let line = |from: (f64, f64), to: (f64, f64)| [from, to, to];
   Curve {
      start:  (right, top + r),
      curves: vec![
         line((right, top + r), (right, bottom - r)),
         [
            (right, bottom - k),
            (right - k, bottom),
            (right - r, bottom),
         ],
         line((right - r, bottom), (left + r, bottom)),
         [(left + k, bottom), (left, bottom - k), (left, bottom - r)],
         line((left, bottom - r), (left, top + r)),
         [(left, top + k), (left + k, top), (left + r, top)],
         line((left + r, top), (right - r, top)),
         [(right - k, top), (right, top + k), (right, top + r)],
      ],
      closed: true,
   }
}

fn mix(a: (f64, f64), b: (f64, f64), t: f64) -> (f64, f64) {
   ((b.0 - a.0).mul_add(t, a.0), (b.1 - a.1).mul_add(t, a.1))
}

/// Two handles and the end of a cubic curve.
type Piece = [(f64, f64); 3];

/// The two halves of a curve cut at `t`.
fn cut(from: (f64, f64), curve: Piece, t: f64) -> (Piece, Piece) {
   let [a, b, end] = curve;
   let (p, q, r) = (mix(from, a, t), mix(a, b, t), mix(b, end, t));
   let (s, u) = (mix(p, q, t), mix(q, r, t));
   let middle = mix(s, u, t);
   ([p, s, middle], [u, r, end])
}

fn length(from: (f64, f64), curve: [(f64, f64); 3]) -> f64 {
   const STEPS: u32 = 12;

   let [a, b, end] = curve;
   let mut last = from;
   let mut all = 0.0;
   for step in 1..=STEPS {
      let t = f64::from(step) / f64::from(STEPS);
      let (p, q, r) = (mix(from, a, t), mix(a, b, t), mix(b, end, t));
      let at = mix(mix(p, q, t), mix(q, r, t), t);
      all += (at.0 - last.0).hypot(at.1 - last.1);
      last = at;
   }
   all
}

/// The part of `curve` from `from` to `to`, shares of its length.
fn part(curve: &Curve, from: f64, to: f64) -> Option<Curve> {
   let mut start = curve.start;
   let lengths = curve
      .curves
      .iter()
      .map(|piece| {
         let long = length(start, *piece);
         start = piece[2];
         long
      })
      .collect::<Vec<_>>();
   let all = lengths.iter().sum::<f64>();
   let (from, to) = (from * all, to * all);
   let mut out: Option<Curve> = None;
   let mut done = 0.0;
   let mut start = curve.start;
   for (piece, long) in curve.curves.iter().zip(lengths) {
      let (begin, end) = (done, done + long);
      let at = start;
      start = piece[2];
      done = end;
      if long <= 0.0 || end <= from || begin >= to {
         continue;
      }
      let (low, high) = (
         ((from - begin) / long).max(0.0),
         ((to - begin) / long).min(1.0),
      );
      let (mut first, mut kept) = (at, *piece);
      if low > 0.0 {
         let (before, after) = cut(at, *piece, low);
         (first, kept) = (before[2], after);
      }
      if high < 1.0 {
         kept = cut(first, kept, (high - low) / (1.0 - low)).0;
      }
      out.get_or_insert_with(|| {
         Curve {
            start: first,
            ..Curve::default()
         }
      })
      .curves
      .push(kept);
   }
   out
}

/// `curves` after a trim path: each cut on its own, or all as one line.
fn trimmed(curves: Vec<(Curve, Matrix)>, trim: &Json, frame: f64) -> Vec<(Curve, Matrix)> {
   let start = number(trim.get("s"), frame, 0.0) / 100.0;
   let end = number(trim.get("e"), frame, 100.0) / 100.0;
   let offset = number(trim.get("o"), frame, 0.0) / 360.0;
   let (low, high) = (
      start.min(end).clamp(0.0, 1.0),
      start.max(end).clamp(0.0, 1.0),
   );
   if high - low >= 1.0 {
      return curves;
   }
   if high <= low {
      return Vec::new();
   }
   let from = (low + offset).rem_euclid(1.0);
   let to = from + high - low;
   curves
      .into_iter()
      .flat_map(|(curve, map)| {
         let whole = [
            part(&curve, from, to.min(1.0)),
            (to > 1.0).then(|| part(&curve, 0.0, to - 1.0)).flatten(),
         ];
         whole.into_iter().flatten().map(move |curve| (curve, map))
      })
      .collect()
}

fn short(out: &mut String, value: f64) {
   let tenth = (value * 10.0).round() / 10.0;
   if out.ends_with(|c: char| c.is_ascii_digit()) && tenth >= 0.0 {
      out.push(' ');
   }
   let _ = write!(out, "{}", if tenth == 0.0 { 0.0 } else { tenth });
}

/// `curves` as an SVG path.
fn path(curves: &[(Curve, Matrix)]) -> String {
   let mut out = String::new();
   for (curve, map) in curves {
      let place = |out: &mut String, (x, y): (f64, f64)| {
         short(out, map[0].mul_add(x, map[2] * y) + map[4]);
         short(out, map[1].mul_add(x, map[3] * y) + map[5]);
      };
      out.push('M');
      place(&mut out, curve.start);
      let mut from = curve.start;
      for [a, b, end] in &curve.curves {
         let near = |p: (f64, f64), q: (f64, f64)| (p.0 - q.0).abs() + (p.1 - q.1).abs() < 0.01;
         if near(from, *a) && near(*b, *end) {
            out.push('L');
         } else {
            out.push('C');
            place(&mut out, *a);
            place(&mut out, *b);
         }
         place(&mut out, *end);
         from = *end;
      }
      if curve.closed {
         out.push('Z');
      }
   }
   out
}

fn color(value: &[f64]) -> String {
   // Some files count to 255.
   let most = if value.iter().take(3).any(|part| *part > 1.0) {
      1.0
   } else {
      255.0
   };
   let mut out = String::from("#");
   for at in 0..3 {
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_sign_loss,
         reason = "clamped"
      )]
      let part = (value.get(at).copied().unwrap_or(0.0) * most)
         .round()
         .clamp(0.0, 255.0) as u8;
      let _ = write!(out, "{part:02x}");
   }
   out
}

/// The picture while it is written.
struct Svg<'a> {
   assets: HashMap<&'a str, &'a Json>,
   defs:   String,
   out:    String,
   ids:    usize,
}

impl<'a> Svg<'a> {
   fn id(&mut self) -> usize {
      self.ids += 1;
      self.ids
   }

   fn matrix(&mut self, map: &Matrix) {
      if *map == STILL {
         return;
      }
      self.out.push_str(" transform=\"matrix(");
      for (at, value) in map.iter().enumerate() {
         if at > 0 {
            self.out.push(' ');
         }
         // The first four scale: they need more digits than places do.
         let digits = if at < 4 { 10_000.0 } else { 100.0 };
         let _ = write!(self.out, "{}", (value * digits).round() / digits);
      }
      self.out.push_str(")\"");
   }

   /// `layers`, the first on top.
   fn layers(&mut self, layers: &'a [Json], frame: f64, depth: usize) {
      /// Deeper than any sticker nests, and an end to one that holds itself.
      const DEEPEST: usize = 12;

      if depth > DEEPEST {
         return;
      }
      for at in (0..layers.len()).rev() {
         if !layers[at].get("td").on() {
            self.layer(layers, at, frame, depth);
         }
      }
   }

   /// The map from layer `at` to the composition, through its parents.
   fn map(layers: &Json, all: &[Json], frame: f64) -> Matrix {
      let mut map = matrix(layers.get("ks"), frame);
      let mut above = layers.get("parent").number();
      for _ in 0..all.len() {
         let Some(index) = above else {
            break;
         };
         let Some(parent) = all
            .iter()
            .find(|layer| layer.get("ind").number() == Some(index))
         else {
            break;
         };
         map = both(&matrix(parent.get("ks"), frame), &map);
         above = parent.get("parent").number();
      }
      map
   }

   fn layer(&mut self, layers: &'a [Json], at: usize, frame: f64, depth: usize) {
      let layer = &layers[at];
      let time = |key: &str, without: f64| layer.get(key).number().unwrap_or(without);
      if layer.get("hd").on() || frame < time("ip", f64::MIN) || frame >= time("op", f64::MAX) {
         return;
      }
      let opacity = number(layer.get("ks").get("o"), frame, 100.0) / 100.0;
      if opacity <= 0.0 {
         return;
      }
      let kind = layer.get("ty").number().unwrap_or(-1.0);
      if kind != 0.0 && kind != 4.0 {
         return;
      }
      let map = Self::map(layer, layers, frame);
      let matte = layer
         .get("tt")
         .number()
         .filter(|kind| *kind > 0.0)
         .map(|kind| {
            // The layer above, or the one named.
            let from = layer.get("tp").number();
            let over = from
               .and_then(|index| {
                  layers
                     .iter()
                     .position(|layer| layer.get("ind").number() == Some(index))
               })
               .or_else(|| at.checked_sub(1));
            (kind, over)
         });
      let matte = matte.map(|(kind, over)| {
         let id = self.id();
         let before = std::mem::take(&mut self.out);
         if let Some(over) = over {
            self.layer(layers, over, frame, depth);
         }
         let inside = std::mem::replace(&mut self.out, before);
         // 1 and 2 go by how solid the matte is, 3 and 4 by how light.
         let by = if kind <= 2.0 {
            " mask-type=\"alpha\""
         } else {
            ""
         };
         if kind % 2.0 == 0.0 {
            // What the matte does not cover: white less the matte in black.
            let _ = write!(
               self.defs,
               "<mask id=\"m{id}\" maskUnits=\"userSpaceOnUse\" x=\"-999\" y=\"-999\" \
                width=\"2999\" height=\"2999\"><path fill=\"#fff\" \
                d=\"M-999-999H2000V2000H-999Z\"/><g filter=\"url(#black)\">{inside}</g></mask>"
            );
         } else {
            let _ = write!(
               self.defs,
               "<mask id=\"m{id}\"{by} maskUnits=\"userSpaceOnUse\" x=\"-999\" y=\"-999\" \
                width=\"2999\" height=\"2999\">{inside}</mask>"
            );
         }
         id
      });
      let masks = self.masks(layer, frame);
      if let Some(id) = matte {
         let _ = write!(self.out, "<g mask=\"url(#m{id})\">");
      }
      self.out.push_str("<g");
      self.matrix(&map);
      if opacity < 1.0 {
         let _ = write!(self.out, " opacity=\"{:.3}\"", opacity);
      }
      if let Some(id) = masks {
         let _ = write!(self.out, " mask=\"url(#m{id})\"");
      }
      self.out.push('>');
      if kind == 4.0 {
         self.shapes(layer.get("shapes").items(), &[], frame);
      } else if let Some(asset) = self.assets.get(layer.get("refId").text()).copied() {
         let stretch = time("sr", 1.0);
         let mut inside = (frame - time("st", 0.0)) / if stretch == 0.0 { 1.0 } else { stretch };
         if !matches!(layer.get("tm"), Json::Null) {
            // Its own clock, in seconds.
            inside = number(layer.get("tm"), frame, 0.0) * self.rate();
         }
         let id = self.id();
         let _ = write!(
            self.defs,
            "<clipPath id=\"c{id}\"><path d=\"M0 0H{}V{}H0Z\"/></clipPath>",
            time("w", 0.0),
            time("h", 0.0)
         );
         let _ = write!(self.out, "<g clip-path=\"url(#c{id})\">");
         self.layers(asset.get("layers").items(), inside, depth + 1);
         self.out.push_str("</g>");
      }
      self.out.push_str("</g>");
      if matte.is_some() {
         self.out.push_str("</g>");
      }
   }

   fn rate(&self) -> f64 {
      self
         .assets
         .get("")
         .and_then(|rate| rate.number())
         .unwrap_or(60.0)
   }

   /// A layer's own masks as one, where it has any.
   fn masks(&mut self, layer: &Json, frame: f64) -> Option<usize> {
      let masks = layer
         .get("masksProperties")
         .items()
         .iter()
         .filter(|mask| mask.get("mode").text() != "n")
         .collect::<Vec<_>>();
      let first = masks.first()?;
      let mut inside = String::new();
      if first.get("mode").text() == "s" || first.get("inv").on() {
         inside.push_str("<path fill=\"#fff\" d=\"M-999-999H2000V2000H-999Z\"/>");
      }
      for mask in masks {
         let Some(curve) = bezier(mask.get("pt"), frame) else {
            continue;
         };
         let takes = (mask.get("mode").text() == "s") != mask.get("inv").on();
         let _ = write!(
            inside,
            "<path fill=\"{}\" fill-opacity=\"{:.3}\" d=\"{}\"/>",
            if takes { "#000" } else { "#fff" },
            number(mask.get("o"), frame, 100.0) / 100.0,
            path(&[(curve, STILL)])
         );
      }
      let id = self.id();
      let _ = write!(
         self.defs,
         "<mask id=\"m{id}\" maskUnits=\"userSpaceOnUse\" x=\"-999\" y=\"-999\" width=\"2999\" \
          height=\"2999\">{inside}</mask>"
      );
      Some(id)
   }

   /// A group's items: the last is drawn first. A paint covers the paths
   /// before it, also those in groups, and `over` are the trims of the groups
   /// around this one.
   fn shapes(&mut self, items: &'a [Json], over: &[&'a Json], frame: f64) {
      for (at, item) in items.iter().enumerate().rev() {
         if item.get("hd").on() {
            continue;
         }
         match item.get("ty").text() {
            "gr" => {
               let inner = item.get("it").items();
               let transform = inner.iter().find(|item| item.get("ty").text() == "tr");
               let opacity = transform.map_or(1.0, |transform| {
                  number(transform.get("o"), frame, 100.0) / 100.0
               });
               if opacity <= 0.0 {
                  continue;
               }
               let trims = items[at..]
                  .iter()
                  .filter(|item| item.get("ty").text() == "tm" && !item.get("hd").on())
                  .chain(over.iter().copied())
                  .collect::<Vec<_>>();
               self.out.push_str("<g");
               if let Some(transform) = transform {
                  self.matrix(&matrix(transform, frame));
               }
               if opacity < 1.0 {
                  let _ = write!(self.out, " opacity=\"{opacity:.3}\"");
               }
               self.out.push('>');
               let empty = self.out.len();
               self.shapes(inner, &trims, frame);
               if self.out.len() == empty {
                  // Nothing in it: its tag goes too.
                  let tag = self.out.rfind("<g").unwrap_or(empty);
                  self.out.truncate(tag);
               } else {
                  self.out.push_str("</g>");
               }
            },
            "fl" | "gf" | "st" | "gs" => {
               let mut curves = Vec::new();
               gather(&items[..at], &STILL, frame, &mut curves);
               for trim in items[at..]
                  .iter()
                  .filter(|item| item.get("ty").text() == "tm" && !item.get("hd").on())
                  .chain(over.iter().copied())
               {
                  curves = trimmed(curves, trim, frame);
               }
               if !curves.is_empty() {
                  self.paint(item, &curves, frame);
               }
            },
            _ => {},
         }
      }
   }

   fn paint(&mut self, item: &Json, curves: &[(Curve, Matrix)], frame: f64) {
      let kind = item.get("ty").text();
      let opacity = number(item.get("o"), frame, 100.0) / 100.0;
      if opacity <= 0.0 {
         return;
      }
      let ink = if matches!(kind, "gf" | "gs") {
         format!("url(#g{})", self.gradient(item, frame))
      } else {
         color(&numbers(item.get("c"), frame))
      };
      let line = path(curves);
      if matches!(kind, "st" | "gs") {
         let wide = number(item.get("w"), frame, 1.0);
         if wide <= 0.0 {
            return;
         }
         let cap = match item.get("lc").number() {
            Some(1.0) => "butt",
            Some(3.0) => "square",
            _ => "round",
         };
         let join = match item.get("lj").number() {
            Some(1.0) => "miter",
            Some(3.0) => "bevel",
            _ => "round",
         };
         let _ = write!(
            self.out,
            "<path fill=\"none\" stroke=\"{ink}\" stroke-width=\"{:.2}\" stroke-linecap=\"{cap}\" \
             stroke-linejoin=\"{join}\"",
            wide
         );
         if opacity < 1.0 {
            let _ = write!(self.out, " stroke-opacity=\"{opacity:.3}\"");
         }
      } else {
         let _ = write!(self.out, "<path fill=\"{ink}\"");
         if item.get("r").number() == Some(2.0) {
            self.out.push_str(" fill-rule=\"evenodd\"");
         }
         if opacity < 1.0 {
            let _ = write!(self.out, " fill-opacity=\"{opacity:.3}\"");
         }
      }
      let _ = write!(self.out, " d=\"{line}\"/>");
   }

   fn gradient(&mut self, item: &Json, frame: f64) -> usize {
      let id = self.id();
      let start = point(item.get("s"), frame, 0.0);
      let end = point(item.get("e"), frame, 0.0);
      let colors = item.get("g");
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_sign_loss,
         reason = "a few stops"
      )]
      let count = colors.get("p").number().unwrap_or(0.0).max(0.0) as usize;
      let values = numbers(colors.get("k"), frame);
      let round = item.get("t").number() == Some(2.0);
      let tag = if round {
         "radialGradient"
      } else {
         "linearGradient"
      };
      let _ = write!(
         self.defs,
         "<{tag} id=\"g{id}\" gradientUnits=\"userSpaceOnUse\""
      );
      if round {
         let radius = (end.0 - start.0).hypot(end.1 - start.1);
         let _ = write!(
            self.defs,
            " cx=\"{:.2}\" cy=\"{:.2}\" r=\"{radius:.2}\"",
            start.0, start.1
         );
      } else {
         let _ = write!(
            self.defs,
            " x1=\"{:.2}\" y1=\"{:.2}\" x2=\"{:.2}\" y2=\"{:.2}\"",
            start.0, start.1, end.0, end.1
         );
      }
      self.defs.push('>');
      // After the colors come pairs of a place and how solid it is there.
      let solid = values
         .get(count * 4..)
         .unwrap_or_default()
         .chunks(2)
         .filter(|pair| pair.len() == 2)
         .collect::<Vec<_>>();
      for stop in values.chunks(4).take(count).filter(|stop| stop.len() == 4) {
         let near = solid
            .iter()
            .min_by(|a, b| (a[0] - stop[0]).abs().total_cmp(&(b[0] - stop[0]).abs()));
         let _ = write!(
            self.defs,
            "<stop offset=\"{:.3}\" stop-color=\"{}\"",
            stop[0],
            color(&stop[1..])
         );
         if let Some(near) = near.filter(|near| near[1] < 1.0) {
            let _ = write!(self.defs, " stop-opacity=\"{:.3}\"", near[1]);
         }
         self.defs.push_str("/>");
      }
      let _ = write!(self.defs, "</{tag}>");
      id
   }
}

/// The paths of `items` and of the groups in it, each with its map out.
fn gather(items: &[Json], map: &Matrix, frame: f64, curves: &mut Vec<(Curve, Matrix)>) {
   for item in items {
      if item.get("hd").on() {
         continue;
      }
      match item.get("ty").text() {
         "sh" => curves.extend(bezier(item.get("ks"), frame).map(|curve| (curve, *map))),
         "el" => curves.push((ellipse(item, frame), *map)),
         "rc" => curves.push((rectangle(item, frame), *map)),
         "gr" => {
            let inner = item.get("it").items();
            let transform = inner.iter().find(|item| item.get("ty").text() == "tr");
            let map = transform.map_or(*map, |transform| both(map, &matrix(transform, frame)));
            gather(inner, &map, frame, curves);
         },
         _ => {},
      }
   }
}

/// The animation `text` as it looks `share` of the way through, `side` pixels
/// wide and tall.
pub fn picture(text: &str, share: f64, side: u32) -> Option<String> {
   let file = Json::read(text)?;
   let size = |key: &str| file.get(key).number();
   let (from, to) = (size("ip")?, size("op")?);
   let frame = (to - from).mul_add(share, from).floor();
   let mut assets = file
      .get("assets")
      .items()
      .iter()
      .map(|asset| (asset.get("id").text(), asset))
      .collect::<HashMap<_, _>>();
   // The frame rate, under a name no asset has.
   assets.insert("", file.get("fr"));
   let mut svg = Svg {
      assets,
      defs: String::new(),
      out: String::new(),
      ids: 0,
   };
   svg.layers(file.get("layers").items(), frame, 0);
   Some(format!(
      "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{side}\" height=\"{side}\" viewBox=\"0 0 \
       {} {}\"><defs><filter id=\"black\"><feColorMatrix values=\"0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 \
       0 0 1 0\"/></filter>{}</defs>{}</svg>",
      size("w")?,
      size("h")?,
      svg.defs,
      svg.out
   ))
}
