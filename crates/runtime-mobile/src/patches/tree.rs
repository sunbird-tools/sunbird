//! Wasm plugins' pages: their node trees as views on a plugin full-screen
//! page, swapped in place when the tree changes.

use std::{
   collections::HashMap,
   sync::{
      LazyLock,
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicU32,
         Ordering,
      },
   },
};

use phoenix_runtime::{
   Align,
   ButtonStyle,
   IconSpec,
   Justify,
   NodeLayout,
   PageEvent,
   PageKind,
   PageNode,
   PageSpec,
   PickEntry,
   Surface,
   TextStyle,
   Width,
};
use phoenix_ui_mobile::{
   Prop,
   ViewKind,
   get_prop,
   prop,
   templates,
};
use phoenix_wire::Value;

use crate::patches::{
   ContributionId,
   Draft,
   Handler,
   Outcome,
   Place,
   wasm::uri,
   worker::{
      Job,
      queue,
   },
};

const TEXT: i64 = 0xFFF6_F6F7;
const MUTED: i64 = 0xFF94_9BA4;
const ACCENT: i64 = 0xFF58_65F2;
const DANGER: i64 = 0xFFDA_373C;
const FILL: i64 = 0xFF4E_5058;
const LINE: i64 = 0x33F6_F6F7;

/// Phone page ids for wasm pages, clear of the ones JS pages count up from.
const FIRST_PAGE: u32 = 1 << 31;

/// The wasm host's page behind a phone page id.
struct Shown {
   id:  u64,
   /// The profile tab and profile a tab's page is drawn on.
   tab: Option<(ContributionId, Place)>,
}

static PAGES: LazyLock<Mutex<HashMap<u32, Shown>>> = LazyLock::new(Mutex::default);

fn pages() -> MutexGuard<'static, HashMap<u32, Shown>> {
   PAGES.lock().unwrap_or_else(PoisonError::into_inner)
}

fn phone_page(id: u64) -> Option<(u32, Option<(ContributionId, Place)>)> {
   pages()
      .iter()
      .find(|(_, shown)| shown.id == id)
      .map(|(page, shown)| (*page, shown.tab.clone()))
}

fn next_page() -> u32 {
   static NEXT: AtomicU32 = AtomicU32::new(FIRST_PAGE);

   NEXT.fetch_add(1, Ordering::Relaxed)
}

pub fn open(id: u64, page: &PageSpec) {
   let phone = next_page();
   pages().insert(phone, Shown { id, tab: None });
   queue(Job::OpenTree {
      id:    phone,
      title: page.title.clone(),
      root:  body(phone, page),
   });
}

/// Draws wasm page `id` as profile tab `tab`'s page on `user`'s profile.
pub fn show_tab(tab: ContributionId, user: u64, id: u64, page: &PageSpec) {
   let phone = next_page();
   let place = Place::User(Some(user.to_string()));
   pages().insert(phone, Shown {
      id,
      tab: Some((tab, place.clone())),
   });
   queue(Job::Evaluated(tab, place, Outcome::Tree {
      page: phone,
      root: page.root.clone(),
   }));
}

pub fn update(id: u64, page: &PageSpec) {
   match phone_page(id) {
      Some((phone, Some((tab, place)))) => {
         queue(Job::Evaluated(tab, place, Outcome::Tree {
            page: phone,
            root: page.root.clone(),
         }));
      },
      Some((phone, None)) => {
         queue(Job::ReplaceTree {
            id:   phone,
            root: body(phone, page),
         });
      },
      None => {},
   }
}

pub fn close(id: u64) {
   let Some((phone, tab)) = phone_page(id) else {
      return;
   };
   let mut pages = pages();
   pages.remove(&phone);
   match tab {
      Some(shown) if pages.values().any(|other| other.tab.as_ref() == Some(&shown)) => {},
      Some((tab, place)) => queue(Job::Evaluated(tab, place, Outcome::Page(Vec::new()))),
      None => queue(Job::ClosePage(phone)),
   }
}

/// Whether phone page `page` belongs to a wasm plugin, telling it the user
/// closed the page when it does.
pub fn closed(page: u32) -> bool {
   if page < FIRST_PAGE {
      return false;
   }
   let shown = pages().remove(&page);
   if let Some(shown) = shown {
      phoenix_runtime::wasm_page_event(shown.id, PageEvent::Dismissed);
   }
   true
}

/// Sends a press, a toggle or typing on phone page `page` to its plugin.
pub fn event(page: u32, event: PageEvent) {
   let id = pages().get(&page).map(|shown| shown.id);
   if let Some(id) = id {
      phoenix_runtime::wasm_page_event(id, event);
   }
}

fn str(text: &str) -> Value {
   Value::Str(text.to_owned())
}

const fn view(kind: ViewKind, props: Vec<(Prop, Value)>, kids: Vec<Draft>) -> Draft {
   Draft {
      kind,
      props,
      kids,
      press: None,
      src: None,
   }
}

const fn align(align: Align) -> &'static str {
   match align {
      Align::Start => "start",
      Align::Center => "center",
      Align::End => "end",
      Align::Stretch => "stretch",
   }
}

fn label(text: &str, size: f64, weight: i32, color: i64) -> Draft {
   view(
      ViewKind::Text,
      vec![
         (Prop::TEXT, str(text)),
         (Prop::COLOR, Value::I64(color)),
         (Prop::FONT_SIZE, Value::F64(size)),
         (prop!("fontWeight"), Value::I32(weight)),
         (Prop::LINE_HEIGHT, Value::F64(size + 6.0)),
         (Prop::SELECTABLE, Value::Bool(true)),
      ],
      Vec::new(),
   )
}

/// A label inside something pressable, which a selectable text would take
/// the press from.
fn caption(text: &str, size: f64, weight: i32, color: i64) -> Draft {
   let mut caption = label(text, size, weight, color);
   caption.set(Prop::SELECTABLE, None);
   caption
}

fn pressable(mut draft: Draft, label: &str, press: Handler) -> Draft {
   draft.set(Prop::ROLE, Some(str("button")));
   draft.set(Prop::ACCESSIBILITY_LABEL, Some(str(label)));
   draft.set(Prop::ON, Some(Value::Arr(vec![str("press")])));
   draft.press = Some(press);
   draft
}

/// Room under a dialog's footer for the system navigation bar, which the page
/// scrolls under.
const UNDER_FOOTER: f32 = 48.0;

/// What phone page `phone` shows: the page's tree, under a dialog's subtitle
/// and over its footer.
fn body(phone: u32, page: &PageSpec) -> Draft {
   let root = draft(phone, &page.root);
   let Some(dialog) = &page.dialog else {
      return root;
   };
   let mut kids = Vec::new();
   if let Some(subtitle) = &dialog.subtitle {
      kids.push(styled(subtitle, TextStyle::Muted, None));
   }
   kids.push(root);
   if let Some(footer) = &dialog.footer {
      kids.push(view(
         ViewKind::View,
         vec![
            (prop!("direction"), str("row")),
            (prop!("width"), str("fill")),
            (prop!("justify"), str("end")),
            (prop!("gap"), Value::F64(8.0)),
         ],
         vec![draft(phone, footer)],
      ));
   }
   view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("column")),
         (prop!("width"), str("fill")),
         (prop!("gap"), Value::F64(16.0)),
         (Prop::PADDING, Value::Rect([0.0, 0.0, 0.0, UNDER_FOOTER])),
      ],
      kids,
   )
}

/// `node` as views on phone page `page`, laid out as its plugin set.
pub fn draft(page: u32, node: &PageNode) -> Draft {
   let drawn = drawn(page, node);
   match &node.layout {
      Some(layout) => laid_out(drawn, layout),
      None => drawn,
   }
}

fn laid_out(mut draft: Draft, layout: &NodeLayout) -> Draft {
   match layout.justify {
      Justify::Start => draft.set(prop!("justify"), Some(str("start"))),
      Justify::Center => draft.set(prop!("justify"), Some(str("center"))),
      Justify::End => draft.set(prop!("justify"), Some(str("end"))),
      // Spacers that share the room left, between each two children. A child
      // that grows already takes that room, and would share it with them.
      Justify::Between
         if !draft
            .kids
            .iter()
            .any(|kid| get_prop(&kid.props, prop!("flex")).is_some()) =>
      {
         let kids = std::mem::take(&mut draft.kids);
         let count = kids.len();
         for (at, kid) in kids.into_iter().enumerate() {
            draft.kids.push(kid);
            if at + 1 < count {
               draft.kids.push(view(
                  ViewKind::View,
                  vec![(prop!("flex"), Value::F64(1.0))],
                  Vec::new(),
               ));
            }
         }
      },
      Justify::Between => {},
   }
   if layout.grow {
      draft.set(prop!("flex"), Some(Value::F64(1.0)));
   }
   match layout.width {
      Width::Fit if !layout.grow => draft.set(prop!("width"), None),
      Width::Fit => {},
      Width::Fill => draft.set(prop!("width"), Some(str("fill"))),
      Width::Px(px) => draft.set(prop!("width"), Some(Value::F64(f64::from(px)))),
   }
   let padding = layout.padding.px();
   if padding > 0.0 {
      draft.set(Prop::PADDING, Some(Value::Rect([padding; 4])));
   }
   match layout.surface {
      Surface::None => {},
      Surface::Card => {
         draft.set(prop!("borderWidth"), Some(Value::F64(1.0)));
         draft.set(prop!("borderColor"), Some(Value::I64(LINE)));
         draft.set(prop!("radius"), Some(Value::F64(8.0)));
      },
      Surface::Inset => {
         draft.set(prop!("background"), Some(Value::I64(INSET)));
         draft.set(prop!("radius"), Some(Value::F64(8.0)));
      },
   }
   draft
}

fn drawn(page: u32, node: &PageNode) -> Draft {
   let kids = || node.children.iter().map(|child| draft(page, child)).collect();
   match &node.kind {
      PageKind::Row { gap, align: at, wrap } => {
         let kind = if *wrap {
            ViewKind::Flow
         } else {
            ViewKind::View
         };
         view(
            kind,
            vec![
               (prop!("direction"), str("row")),
               (prop!("gap"), Value::F64(f64::from(gap.px()))),
               (prop!("align"), str(align(*at))),
            ],
            kids(),
         )
      },
      PageKind::Column { gap, align: at } => {
         view(
            ViewKind::View,
            vec![
               (prop!("direction"), str("column")),
               (prop!("width"), str("fill")),
               (prop!("gap"), Value::F64(f64::from(gap.px()))),
               (prop!("align"), str(align(*at))),
            ],
            kids(),
         )
      },
      PageKind::Scroll {
         max_height,
         columns,
      } => scroll(page, node, *max_height, *columns),
      PageKind::Text { text, style, color } => styled(text, *style, *color),
      PageKind::Button {
         label: text,
         icon,
         style,
         active,
         disabled,
      } => button(page, node.key, text, icon.as_ref(), *style, *active, *disabled),
      PageKind::Input {
         text,
         placeholder,
         multiline,
         ..
      } => input(page, node.key, text, placeholder, *multiline),
      PageKind::Image { url, width, height } => {
         view(
            ViewKind::Image,
            vec![
               (prop!("uri"), str(url)),
               (prop!("width"), Value::F64(f64::from(*width))),
               (prop!("height"), Value::F64(f64::from(*height))),
            ],
            Vec::new(),
         )
      },
      PageKind::Icon(icon) => {
         icon_view(icon, 20.0, MUTED)
            .unwrap_or_else(|| view(ViewKind::View, Vec::new(), Vec::new()))
      },
      PageKind::Toggle { label: text, on } => toggle(page, node.key, text, *on),
      PageKind::Divider => {
         view(
            ViewKind::View,
            vec![
               (prop!("width"), str("fill")),
               (prop!("height"), Value::F64(1.0)),
               (prop!("background"), Value::I64(LINE)),
            ],
            Vec::new(),
         )
      },
      // Phones show a select's entries as a radio list.
      PageKind::Radio { entries, selected }
      | PageKind::Select {
         entries, selected, ..
      } => radio(page, node.key, entries, selected.as_deref()),
      PageKind::Segmented { entries, selected } => {
         segmented(page, node.key, entries, selected.as_deref())
      },
      PageKind::Checkbox {
         label: text,
         description,
         checked,
         disabled,
      } => {
         checkbox(
            page,
            node.key,
            text,
            description.as_deref(),
            *checked,
            *disabled,
         )
      },
      PageKind::Progress(value) => progress(*value),
      PageKind::Badge { text, color } => badge(text, *color),
   }
}

const INSET: i64 = 0xFF14_1518;

fn pick(page: u32, key: u32, entry: &PickEntry) -> Handler {
   Handler::TreePick {
      page,
      key,
      value: entry.value.clone(),
   }
}

/// The tick in a checked box.
const CHECK: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path \
                     fill=\"#fff\" d=\"M9 16.2 4.8 12l-1.4 1.4L9 19 21 7l-1.4-1.4z\"/></svg>";

/// `icon` at `size`, tinted `color` unless it is a picture.
fn icon_view(icon: &IconSpec, size: f64, color: i64) -> Option<Draft> {
   let uri = uri(Some(icon))?;
   let mut image = view(
      ViewKind::Image,
      vec![
         (prop!("uri"), str(&uri)),
         (prop!("width"), Value::F64(size)),
         (prop!("height"), Value::F64(size)),
      ],
      Vec::new(),
   );
   if !matches!(icon, IconSpec::Url(_)) {
      image.set(Prop::TINT, Some(Value::I64(color)));
   }
   Some(image)
}

/// A ring, accent and dotted when `on`, or a box, filled and ticked.
fn ring(on: bool, rounded: f64) -> Draft {
   let mut kids = Vec::new();
   if on && rounded <= 4.0 {
      kids.extend(icon_view(&IconSpec::Svg(CHECK.to_owned()), 16.0, TEXT));
   } else if on {
      kids.push(view(
         ViewKind::View,
         vec![
            (prop!("width"), Value::F64(8.0)),
            (prop!("height"), Value::F64(8.0)),
            (prop!("radius"), Value::F64(rounded / 2.0)),
            (prop!("background"), Value::I64(ACCENT)),
         ],
         Vec::new(),
      ));
   }
   let mut props = vec![
      (prop!("width"), Value::F64(20.0)),
      (prop!("height"), Value::F64(20.0)),
      (prop!("radius"), Value::F64(rounded)),
      (prop!("borderWidth"), Value::F64(2.0)),
      (
         prop!("borderColor"),
         Value::I64(if on { ACCENT } else { MUTED }),
      ),
      (prop!("align"), str("center")),
      (prop!("justify"), str("center")),
   ];
   if on && rounded <= 4.0 {
      props.push((prop!("background"), Value::I64(ACCENT)));
   }
   view(ViewKind::View, props, kids)
}

/// A label with a muted line under it, taking the room its row has left.
fn label_block(text: &str, description: Option<&str>, disabled: bool) -> Draft {
   let mut kids = vec![caption(
      text,
      15.0,
      500,
      if disabled { MUTED } else { TEXT },
   )];
   if let Some(description) = description.filter(|text| !text.is_empty()) {
      kids.push(caption(description, 13.0, 400, MUTED));
   }
   view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("column")),
         (prop!("flex"), Value::F64(1.0)),
         (prop!("gap"), Value::F64(2.0)),
      ],
      kids,
   )
}

fn radio(page: u32, key: u32, entries: &[PickEntry], selected: Option<&str>) -> Draft {
   let rows = entries
      .iter()
      .enumerate()
      .map(|(at, entry)| {
         let on = selected == Some(entry.value.as_str());
         let mut kids = vec![ring(on, 10.0)];
         kids.extend(
            entry
               .icon
               .as_ref()
               .and_then(|icon| icon_view(icon, 20.0, MUTED)),
         );
         kids.push(label_block(
            &entry.label,
            entry.description.as_deref(),
            entry.disabled,
         ));
         if let Some(detail) = &entry.detail {
            kids.push(caption(detail, 14.0, 400, MUTED));
         }
         let mut props = vec![
            (prop!("direction"), str("row")),
            (prop!("width"), str("fill")),
            (prop!("align"), str("center")),
            (prop!("gap"), Value::F64(12.0)),
            (Prop::PADDING, Value::Rect([12.0, 10.0, 12.0, 10.0])),
         ];
         if at > 0 {
            props.push((prop!("borderColor"), Value::I64(LINE)));
            props.push((prop!("borderWidth"), Value::F64(0.5)));
         }
         let row = view(ViewKind::View, props, kids);
         let mut row = if entry.disabled || on {
            row
         } else {
            pressable(row, &entry.label, pick(page, key, entry))
         };
         row.set(prop!("accessibilitySelected"), Some(Value::Bool(on)));
         row
      })
      .collect();
   view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("column")),
         (prop!("width"), str("fill")),
         (prop!("borderWidth"), Value::F64(1.0)),
         (prop!("borderColor"), Value::I64(LINE)),
         (prop!("radius"), Value::F64(8.0)),
         (prop!("clip"), Value::Bool(true)),
      ],
      rows,
   )
}

/// What a segment's share of its row grows with: its label's length, and a
/// little for its padding, so a long label gets the room it needs instead of
/// wrapping in an equal share.
fn segment_share(label: &str) -> f64 {
   f64::from(u32::try_from(label.chars().count()).unwrap_or(u32::MAX)) + 4.0
}

fn segmented(page: u32, key: u32, entries: &[PickEntry], selected: Option<&str>) -> Draft {
   let segments = entries
      .iter()
      .map(|entry| {
         let on = selected == Some(entry.value.as_str());
         let mut props = vec![
            (prop!("flex"), Value::F64(segment_share(&entry.label))),
            (prop!("align"), str("center")),
            (Prop::PADDING, Value::Rect([10.0, 6.0, 10.0, 6.0])),
            (prop!("radius"), Value::F64(6.0)),
         ];
         if on {
            props.push((prop!("background"), Value::I64(ACCENT)));
         }
         if entry.disabled {
            props.push((prop!("opacity"), Value::F64(0.5)));
         }
         let color = if on { TEXT } else { MUTED };
         let icon = entry
            .icon
            .as_ref()
            .and_then(|icon| icon_view(icon, 16.0, color));
         if icon.is_some() {
            props.extend([
               (prop!("direction"), str("row")),
               (prop!("justify"), str("center")),
               (prop!("gap"), Value::F64(6.0)),
            ]);
         }
         let mut kids = icon.into_iter().collect::<Vec<_>>();
         if !entry.label.is_empty() {
            let mut label = caption(&entry.label, 14.0, 600, color);
            label.set(prop!("maxLines"), Some(Value::I32(1)));
            kids.push(label);
         }
         let segment = view(ViewKind::View, props, kids);
         let mut segment = if entry.disabled || on {
            segment
         } else {
            pressable(segment, &entry.label, pick(page, key, entry))
         };
         segment.set(prop!("accessibilitySelected"), Some(Value::Bool(on)));
         segment
      })
      .collect();
   view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("row")),
         (prop!("width"), str("fill")),
         (prop!("gap"), Value::F64(4.0)),
         (Prop::PADDING, Value::Rect([3.0; 4])),
         (prop!("radius"), Value::F64(8.0)),
         (prop!("background"), Value::I64(INSET)),
      ],
      segments,
   )
}

fn checkbox(
   page: u32,
   key: u32,
   text: &str,
   description: Option<&str>,
   checked: bool,
   disabled: bool,
) -> Draft {
   let mut row = view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("row")),
         (prop!("width"), str("fill")),
         (prop!("align"), str("center")),
         (prop!("gap"), Value::F64(12.0)),
         (Prop::PADDING, Value::Rect([0.0, 6.0, 0.0, 6.0])),
      ],
      vec![ring(checked, 4.0), label_block(text, description, disabled)],
   );
   if disabled {
      row.set(prop!("opacity"), Some(Value::F64(0.5)));
   } else {
      row = pressable(row, text, Handler::Tree {
         page,
         key,
         toggle: Some(!checked),
      });
   }
   row.set(prop!("accessibilityChecked"), Some(Value::Bool(checked)));
   row
}

/// A track filled `value` of the way, the fill and the rest sharing it.
fn progress(value: f32) -> Draft {
   let value = f64::from(value.clamp(0.0, 1.0));
   let part = |share: f64, color: i64| {
      view(
         ViewKind::View,
         vec![
            (prop!("flex"), Value::F64(share)),
            (prop!("height"), Value::F64(6.0)),
            (prop!("background"), Value::I64(color)),
         ],
         Vec::new(),
      )
   };
   view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("row")),
         (prop!("width"), str("fill")),
         (prop!("height"), Value::F64(6.0)),
         (prop!("radius"), Value::F64(3.0)),
         (prop!("clip"), Value::Bool(true)),
         (prop!("background"), Value::I64(INSET)),
      ],
      vec![part(value, ACCENT), part(1.0 - value, INSET)],
   )
}

fn badge(text: &str, color: Option<u32>) -> Draft {
   if text.is_empty() {
      return view(ViewKind::View, Vec::new(), Vec::new());
   }
   let ink = match color {
      Some(rgb) if PageKind::dark_badge_text(rgb) => 0xFF06_0607,
      Some(_) => 0xFFFF_FFFF,
      None => TEXT,
   };
   view(
      ViewKind::View,
      vec![
         (Prop::PADDING, Value::Rect([8.0, 2.0, 8.0, 2.0])),
         (prop!("radius"), Value::F64(10.0)),
         (
            prop!("background"),
            Value::I64(color.map_or(ACCENT, |rgb| 0xFF00_0000 | i64::from(rgb))),
         ),
      ],
      vec![caption(text, 12.0, 700, ink)],
   )
}

fn styled(text: &str, style: TextStyle, color: Option<u32>) -> Draft {
   let color = color.map(|rgb| 0xFF00_0000 | i64::from(rgb));
   match style {
      TextStyle::Heading => label(text, 18.0, 700, color.unwrap_or(TEXT)),
      TextStyle::Label => label(text, 12.0, 600, color.unwrap_or(MUTED)),
      TextStyle::Muted => label(text, 14.0, 400, color.unwrap_or(MUTED)),
      TextStyle::Body => label(text, 14.0, 400, color.unwrap_or(TEXT)),
      TextStyle::Code { highlight } => {
         let mut code = label(text, 12.0, 400, color.unwrap_or(TEXT));
         code.set(Prop::FONT_FAMILY, Some(str("monospace")));
         if highlight {
            super::pages::highlight_code(&mut code, text);
         }
         view(
            ViewKind::View,
            vec![
               (prop!("width"), str("fill")),
               (prop!("background"), Value::I64(0xFF14_1518)),
               (Prop::PADDING, Value::Rect([12.0, 10.0, 12.0, 10.0])),
               (prop!("radius"), Value::F64(8.0)),
            ],
            vec![code],
         )
      },
   }
}

fn scroll(page: u32, node: &PageNode, max_height: Option<u32>, columns: u8) -> Draft {
   let rows = if columns <= 1 {
      node.children.iter().map(|child| draft(page, child)).collect()
   } else {
      node
         .children
         .chunks(usize::from(columns))
         .map(|chunk| {
            view(
               ViewKind::View,
               vec![
                  (prop!("direction"), str("row")),
                  (prop!("gap"), Value::F64(8.0)),
               ],
               chunk.iter().map(|child| draft(page, child)).collect(),
            )
         })
         .collect()
   };
   let content = view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("column")),
         (prop!("width"), str("fill")),
         (prop!("gap"), Value::F64(8.0)),
      ],
      rows,
   );
   let mut props = vec![(prop!("width"), str("fill"))];
   if let Some(height) = max_height {
      props.push((prop!("maxHeight"), Value::F64(f64::from(height))));
   }
   view(ViewKind::Scroll, props, vec![content])
}

fn button(
   page: u32,
   key: u32,
   text: &str,
   icon: Option<&IconSpec>,
   style: ButtonStyle,
   active: bool,
   disabled: bool,
) -> Draft {
   let (fill, color) = match style {
      ButtonStyle::Primary => (ACCENT, TEXT),
      ButtonStyle::Danger => (DANGER, TEXT),
      ButtonStyle::Ghost | ButtonStyle::Icon => (0, if active { ACCENT } else { TEXT }),
      ButtonStyle::Secondary | ButtonStyle::Pill => (if active { ACCENT } else { FILL }, TEXT),
   };
   let mut kids = Vec::new();
   if let Some(uri) = uri(icon) {
      let mut image = view(
         ViewKind::Image,
         vec![
            (prop!("uri"), str(&uri)),
            (prop!("width"), Value::F64(18.0)),
            (prop!("height"), Value::F64(18.0)),
         ],
         Vec::new(),
      );
      image.set(Prop::TINT, Some(Value::I64(color)));
      kids.push(image);
   }
   if style != ButtonStyle::Icon || kids.is_empty() {
      kids.push(caption(text, 14.0, 600, color));
   }
   let radius = if style == ButtonStyle::Pill { 18.0 } else { 8.0 };
   let mut props = vec![
      (prop!("direction"), str("row")),
      (prop!("align"), str("center")),
      (prop!("justify"), str("center")),
      (prop!("gap"), Value::F64(6.0)),
      (Prop::PADDING, Value::Rect([14.0, 8.0, 14.0, 8.0])),
      (prop!("radius"), Value::F64(radius)),
   ];
   if fill != 0 {
      props.push((prop!("background"), Value::I64(fill)));
   }
   if disabled {
      props.push((prop!("opacity"), Value::F64(0.5)));
   }
   let button = view(ViewKind::View, props, kids);
   if disabled {
      return button;
   }
   pressable(button, text, Handler::Tree {
      page,
      key,
      toggle: None,
   })
}

fn toggle(page: u32, key: u32, text: &str, on: bool) -> Draft {
   let knob = view(
      ViewKind::View,
      vec![
         (prop!("width"), Value::F64(20.0)),
         (prop!("height"), Value::F64(20.0)),
         (prop!("radius"), Value::F64(10.0)),
         (prop!("background"), Value::I64(TEXT)),
      ],
      Vec::new(),
   );
   let track = view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("row")),
         (prop!("justify"), str(if on { "end" } else { "start" })),
         (Prop::PADDING, Value::Rect([2.0, 2.0, 2.0, 2.0])),
         (prop!("width"), Value::F64(44.0)),
         (prop!("radius"), Value::F64(12.0)),
         (prop!("background"), Value::I64(if on { ACCENT } else { FILL })),
      ],
      vec![knob],
   );
   let mut name = caption(text, 15.0, 500, TEXT);
   name.set(prop!("flex"), Some(Value::F64(1.0)));
   let row = view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("row")),
         (prop!("width"), str("fill")),
         (prop!("align"), str("center")),
         (prop!("gap"), Value::F64(12.0)),
         (Prop::PADDING, Value::Rect([0.0, 6.0, 0.0, 6.0])),
      ],
      vec![name, track],
   );
   let mut row = pressable(row, text, Handler::Tree {
      page,
      key,
      toggle: Some(!on),
   });
   row.set(prop!("accessibilityChecked"), Some(Value::Bool(on)));
   row
}

/// Phoenix's search box without its icon, `root > frame > row > input`.
fn input(page: u32, key: u32, text: &str, placeholder: &str, multiline: bool) -> Draft {
   let mut root = Draft::from_node(&templates().input);
   let Some(row) = root
      .kids
      .first_mut()
      .and_then(|frame| frame.kids.first_mut())
   else {
      return root;
   };
   if row.kids.len() > 1 {
      row.kids.remove(0);
   }
   if let Some(input) = row.kids.first_mut() {
      input.set(Prop::MARGIN, None);
      input.set(Prop::PLACEHOLDER, Some(str(placeholder)));
      input.set(Prop::VALUE, Some(str(text)));
      input.set(Prop::COLOR, Some(Value::I64(TEXT)));
      input.set(prop!("placeholderColor"), Some(Value::I64(MUTED)));
      input.set(Prop::ROLE, None);
      input.set(Prop::ACCESSIBILITY_ID, None);
      input.set(prop!("multiline"), multiline.then_some(Value::Bool(true)));
      input.set(Prop::ON, Some(Value::Arr(vec![str("changeText")])));
      input.press = Some(Handler::TreeInput { page, key });
   }
   root
}
