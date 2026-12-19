use std::{
   cell::RefCell,
   collections::{
      BTreeMap,
      HashMap,
      HashSet,
   },
};

use exports::sunbird::plugin::ui_handler::Event as UiEvent;
use sunbird::plugin::{
   gateway::{
      self,
      Filter,
      GatewayError,
      Payload,
      Subscription,
   },
   host::{
      current_user,
      now,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   settings::{
      self,
      Choice as SettingChoice,
      Kind as SettingKind,
      Select as SettingSelect,
      Spec as SettingSpec,
      Value as SettingValue,
   },
   storage,
   stores::{
      Cell as SqlCell,
      sql,
   },
   types::{
      Icon,
      Place,
   },
   ui::{
      self,
      Action,
      Align,
      Button,
      ButtonStyle,
      Choice,
      Component,
      Dialog,
      DialogSize,
      DmList,
      DmListLayout,
      DmSection,
      DmSectionEvent,
      DmSectionOrder,
      Input,
      InputStyle,
      MenuAction,
      MenuTarget,
      Mounted,
      Node,
      Select,
      SelectEntry,
      Scroll,
      Slider,
      SliderMark,
      Space,
      Stack,
      Text,
      TextStyle,
      UiError,
   },
};
use sunbird_sdk::{
   Event as GatewayEvent,
   Slot,
};

const STATE_KEY: &str = "state";
const PIN_ORDER_KEY: &str = "pinOrder";
const COLLAPSE_DM_KEY: &str = "canCollapseDmSection";
const ADD_CATEGORY_KEY: &str = "addCategory";
const FRIENDS_SECTION_ID: &str = "__friends__";
const DEFAULT_COLOR: u32 = 0x99AAB5;
const SWATCHES: [(u32, &str); 21] = [
   (DEFAULT_COLOR, "Default"),
   (0x1ABC9C, "Teal"),
   (0x2ECC71, "Green"),
   (0x3498DB, "Blue"),
   (0x9B59B6, "Purple"),
   (0xE91E63, "Magenta"),
   (0xF1C40F, "Gold"),
   (0xE67E22, "Orange"),
   (0xE74C3C, "Red"),
   (0x95A5A6, "Slate"),
   (0x607D8B, "Blue Grey"),
   (0x11806A, "Dark Teal"),
   (0x1F8B4C, "Dark Green"),
   (0x206694, "Dark Blue"),
   (0x71368A, "Dark Purple"),
   (0xAD1457, "Dark Magenta"),
   (0xC27C0E, "Dark Gold"),
   (0xA84300, "Dark Orange"),
   (0x992D22, "Dark Red"),
   (0x979C9F, "Light Grey"),
   (0x546E7A, "Dark Grey"),
];

const PICKER_SWATCHES: [u32; 10] = [
   0x99AAB5, 0x1ABC9C, 0x2ECC71, 0x3498DB, 0x9B59B6, 0xE91E63, 0xF1C40F, 0xE67E22, 0xE74C3C,
   0x607D8B,
];

const EMOJI_CHOICES: [&str; 40] = [
   "😀", "😂", "🥰", "😎", "🤔", "😭", "😤", "🥺", "😈", "🤡",
   "💖", "❤️", "🧡", "💛", "💚", "💙", "💜", "🖤", "🤍", "🤎",
   "🔥", "✨", "🌟", "⭐", "🌸", "🍀", "🎮", "🎵", "📌", "🎉",
   "🐱", "🐶", "🦊", "🐻", "🐼", "🐸", "🐙", "🦄", "👻", "💀",
];

const CHANNELS_SQL: &str = "SELECT json_extract(CAST(v AS TEXT), '$.id'), json_extract(CAST(v AS \
                            TEXT), '$.type'), json_extract(CAST(v AS TEXT), '$.recipient_ids'), \
                            json_extract(CAST(v AS TEXT), '$.recipients') FROM channels WHERE \
                            json_extract(CAST(v AS TEXT), '$.type') IN (1, 3)";

#[derive(Clone, Default, sunbird_sdk::FromJson, sunbird_sdk::ToJson)]
struct Category {
   id:        String,
   name:      String,
   #[json(default)]
   emoji:     String,
   color:     u32,
   #[json(default)]
   channels:  Vec<String>,
   #[json(default)]
   collapsed: bool,
}

impl Category {
   fn display_name(&self) -> String {
      compose_name(&self.name, &self.emoji)
   }
}

#[derive(Default, sunbird_sdk::FromJson, sunbird_sdk::ToJson)]
struct SavedState {
   #[json(rename = "dmSectionCollapsed", default)]
   dm_section_collapsed: bool,
   #[json(rename = "restCollapsed", default)]
   rest_collapsed:       BTreeMap<String, bool>,
   #[json(default)]
   users:                BTreeMap<String, Vec<Category>>,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Ready,
   ChannelCreate,
   ChannelUpdate,
   ChannelDelete,
   MenuPin,
   MenuUnpin,
   MenuMoveUp,
   MenuMoveDown,
   DialogRoot,
   DialogName,
   DialogEmoji,
   DialogColorSelect,
   DialogColorHue,
   DialogColorSaturation,
   DialogColorValue,
   DialogColorHex,
   DialogSave,
   DialogCancel,
   HeaderNewCategory,
   EmojiPick0,
   EmojiPick1,
   EmojiPick2,
   EmojiPick3,
   EmojiPick4,
   EmojiPick5,
   EmojiPick6,
   EmojiPick7,
   EmojiPick8,
   EmojiPick9,
   EmojiPick10,
   EmojiPick11,
   EmojiPick12,
   EmojiPick13,
   EmojiPick14,
   EmojiPick15,
   EmojiPick16,
   EmojiPick17,
   EmojiPick18,
   EmojiPick19,
   EmojiPick20,
   EmojiPick21,
   EmojiPick22,
   EmojiPick23,
   EmojiPick24,
   EmojiPick25,
   EmojiPick26,
   EmojiPick27,
   EmojiPick28,
   EmojiPick29,
   EmojiPick30,
   EmojiPick31,
   EmojiPick32,
   EmojiPick33,
   EmojiPick34,
   EmojiPick35,
   EmojiPick36,
   EmojiPick37,
   EmojiPick38,
   EmojiPick39,
   ColorSwatch0,
   ColorSwatch1,
   ColorSwatch2,
   ColorSwatch3,
   ColorSwatch4,
   ColorSwatch5,
   ColorSwatch6,
   ColorSwatch7,
   ColorSwatch8,
   ColorSwatch9,
}

struct CategoryDialog {
   _mounted:        Mounted,
   account_key:     String,
   editing_id:      Option<String>,
   initial_channel: Option<u64>,
   name:            String,
   emoji:           String,
   color:           u32,
   hue:             f32,
   saturation:      f32,
   value:           f32,
   sent_hue:        f32,
   sent_saturation: f32,
   sent_value:      f32,
   hex_input:       String,
   emoji_node:      Node,
   color_select_node: Node,
   swatch_nodes:    Vec<Node>,
   hue_node:        Option<Node>,
   saturation_node: Option<Node>,
   value_node:      Option<Node>,
   hex_node:        Node,
   preview_node:    Node,
   error_node:      Node,
}

impl CategoryDialog {
   fn sync_color_nodes(&mut self, update_hex: bool, keep_hsv: bool, skip_slider: Option<u8>) {
      if !keep_hsv {
         let (hue, saturation, value) = rgb_to_hsv(self.color);
         self.hue = hue;
         self.saturation = saturation;
         self.value = value;
      }
      let entries = swatch_entries();
      let selected = entries
         .iter()
         .find(|entry| entry.value == swatch_value(self.color))
         .map(|entry| entry.value.clone());
      let _ = self.color_select_node.update_select(&Select { entries, selected });
      for (node, rgb) in self.swatch_nodes.iter().zip(PICKER_SWATCHES) {
         let selected = (rgb & 0x00FF_FFFF) == (self.color & 0x00FF_FFFF);
         let _ = node.update(&Component::Button(Button {
            label:    swatch_name(rgb).to_owned(),
            icon:     Some(Icon::Svg(swatch_svg(rgb, selected))),
            style:    ButtonStyle::Icon,
            active:   false,
            disabled: false,
         }));
      }
      if update_hex {
         self.hex_node.set_input(&format_hex(self.color));
      }
      if let Some(node) = &self.hue_node
         && skip_slider != Some(0)
      {
         update_slider(node, &mut self.sent_hue, self.hue, 360.0, "Hue");
      }
      if let Some(node) = &self.saturation_node
         && skip_slider != Some(1)
      {
         update_slider(node, &mut self.sent_saturation, self.saturation, 100.0, "Sat");
      }
      if let Some(node) = &self.value_node
         && skip_slider != Some(2)
      {
         update_slider(node, &mut self.sent_value, self.value, 100.0, "Bright");
      }
      self.set_preview();
   }

   fn set_preview(&self) {
      let _ = self.preview_node.update(&text_comp(
         preview_text(&self.name, &self.emoji),
         TextStyle::Heading,
         Some(self.color & 0x00FF_FFFF),
      ));
   }

   fn set_error(&self, msg: &str) {
      let color = (!msg.is_empty()).then_some(0x00FF_7B72);
      let _ = self
         .error_node
         .update(&text_comp(msg, TextStyle::Muted, color));
   }
}

struct HeaderButton {
   _node:    Node,
   _mounted: Mounted,
}

#[derive(Default)]
struct State {
   saved:                   SavedState,
   storage_corrupt:         bool,
   user_key:                String,
   account_gen:             u64,
   custom_order:            bool,
   can_collapse_dm_section: bool,
   user_to_dm:              HashMap<u64, u64>,
   dm_channels:             HashSet<u64>,
   group_dms:               HashSet<u64>,
   dm_list:                 Option<DmList>,
   _static_actions:         Vec<Action>,
   pin_actions:             Vec<Action>,
   _subs:                   Vec<Subscription>,
   dialog:                  Option<CategoryDialog>,
   header_button:           Option<HeaderButton>,
   next_seq:                u64,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
}

fn choice(label: impl Into<String>, danger: bool) -> Choice {
   Choice {
      label: label.into(),
      icon: None,
      danger,
   }
}

fn text_comp(value: impl Into<String>, style: TextStyle, color: Option<u32>) -> Component {
   Component::Text(Text {
      value: value.into(),
      style,
      color,
   })
}

struct ChannelMoveResult {
   changed:     bool,
   warn_recent: bool,
}

fn shifted(pos: usize, delta: isize, len: usize) -> Option<usize> {
   pos.checked_add_signed(delta).filter(|&next| next < len)
}

impl State {
   fn pin_order(&self) -> DmSectionOrder {
      if self.custom_order {
         DmSectionOrder::Custom
      } else {
         DmSectionOrder::Recent
      }
   }

   fn categories(&self) -> &[Category] {
      self
         .saved
         .users
         .get(&self.user_key)
         .map_or(&[], Vec::as_slice)
   }

   fn categories_mut(&mut self) -> &mut Vec<Category> {
      self.saved.users.entry(self.user_key.clone()).or_default()
   }

   fn find_channel(&self, channel_id: u64) -> Option<(usize, usize)> {
      let key = channel_id.to_string();
      self.categories().iter().enumerate().find_map(|(ci, cat)| {
         cat.channels
            .iter()
            .position(|ch| ch == &key)
            .map(|pi| (ci, pi))
      })
   }

   fn is_active_channel(&self, channel_id: u64) -> bool {
      self.dm_channels.contains(&channel_id) || self.group_dms.contains(&channel_id)
   }

   fn active_channel_positions(&self, category: usize) -> Vec<usize> {
      self.categories()[category]
         .channels
         .iter()
         .enumerate()
         .filter_map(|(position, id)| {
            id.parse::<u64>()
               .ok()
               .filter(|id| self.is_active_channel(*id))
               .map(|_| position)
         })
         .collect()
   }

   fn can_move_channel(&self, channel_id: u64, delta: isize) -> bool {
      let Some((category, position)) = self.find_channel(channel_id) else {
         return false;
      };
      let active = self.active_channel_positions(category);
      let Some(index) = active.iter().position(|&at| at == position) else {
         return false;
      };
      shifted(index, delta, active.len()).is_some()
   }

   fn can_move_category(&self, id: &str, delta: isize) -> bool {
      let cats = self.categories();
      cats
         .iter()
         .position(|c| c.id == id)
         .and_then(|p| shifted(p, delta, cats.len()))
         .is_some()
   }

   fn add_channel(&mut self, channel_id: u64, category_id: &str) -> bool {
      let key = channel_id.to_string();
      for cat in self.categories_mut() {
         cat.channels.retain(|ch| ch != &key);
      }
      let Some(target) = self
         .categories_mut()
         .iter_mut()
         .find(|c| c.id == category_id)
      else {
         return false;
      };
      target.channels.push(key);
      true
   }

   fn remove_channel(&mut self, channel_id: u64) -> bool {
      let key = channel_id.to_string();
      let mut removed = false;
      for cat in self.categories_mut() {
         let before = cat.channels.len();
         cat.channels.retain(|ch| ch != &key);
         removed |= cat.channels.len() != before;
      }
      removed
   }

   fn move_channel(&mut self, channel_id: u64, delta: isize) -> bool {
      let Some((category, position)) = self.find_channel(channel_id) else {
         return false;
      };
      let active = self.active_channel_positions(category);
      let Some(index) = active.iter().position(|&at| at == position) else {
         return false;
      };
      let Some(next) = shifted(index, delta, active.len()).map(|at| active[at]) else {
         return false;
      };
      self.categories_mut()[category]
         .channels
         .swap(position, next);
      true
   }

   fn move_category(&mut self, id: &str, delta: isize) -> bool {
      let cats = self.categories_mut();
      let Some(pos) = cats.iter().position(|c| c.id == id) else {
         return false;
      };
      let Some(next) = shifted(pos, delta, cats.len()) else {
         return false;
      };
      cats.swap(pos, next);
      true
   }

   fn move_section_to(&mut self, section_id: &str, target_id: &str, after: bool) -> bool {
      if section_id == FRIENDS_SECTION_ID || section_id == target_id {
         return false;
      }
      let cats = self.categories_mut();
      let Some(old_pos) = cats.iter().position(|c| c.id == section_id) else {
         return false;
      };
      if target_id != FRIENDS_SECTION_ID && !cats.iter().any(|c| c.id == target_id) {
         return false;
      }
      let moved = cats.remove(old_pos);
      let insert_at = if target_id == FRIENDS_SECTION_ID {
         cats.len()
      } else {
         let tgt_pos = cats
            .iter()
            .position(|c| c.id == target_id)
            .unwrap_or(cats.len());
         (tgt_pos + usize::from(after)).min(cats.len())
      };
      cats.insert(insert_at, moved);
      insert_at != old_pos
   }

   fn move_channel_to(
      &mut self,
      channel_id: u64,
      section: Option<&str>,
      target: Option<u64>,
      after: bool,
   ) -> ChannelMoveResult {
      let Some(sec_id) = section.filter(|id| *id != FRIENDS_SECTION_ID) else {
         return ChannelMoveResult {
            changed:     self.remove_channel(channel_id),
            warn_recent: false,
         };
      };
      if target == Some(channel_id) || !self.categories().iter().any(|c| c.id == sec_id) {
         return ChannelMoveResult {
            changed:     false,
            warn_recent: false,
         };
      }
      let prev = self
         .find_channel(channel_id)
         .map(|(ci, pi)| (self.categories()[ci].id.clone(), pi));
      let same_section = prev.as_ref().is_some_and(|(id, _)| id == sec_id);
      let prev_pos = prev.map(|(_, pos)| pos);

      let key = channel_id.to_string();
      for cat in self.categories_mut() {
         cat.channels.retain(|ch| ch != &key);
      }
      let Some(cat) = self.categories_mut().iter_mut().find(|c| c.id == sec_id) else {
         return ChannelMoveResult {
            changed:     false,
            warn_recent: false,
         };
      };
      let insert_at = target
         .map_or(0, |tgt_id| {
            let tgt_key = tgt_id.to_string();
            cat.channels
               .iter()
               .position(|ch| ch == &tgt_key)
               .map_or(cat.channels.len(), |pos| pos + usize::from(after))
         })
         .min(cat.channels.len());
      cat.channels.insert(insert_at, key);

      ChannelMoveResult {
         changed:     !same_section || prev_pos != Some(insert_at),
         warn_recent: same_section && target.is_some() && !self.custom_order,
      }
   }

   fn resolve_target(&self, target: MenuTarget, id: u64) -> Option<u64> {
      match target {
         MenuTarget::User => self.user_to_dm.get(&id).copied(),
         MenuTarget::Channel => self.group_dms.contains(&id).then_some(id),
         MenuTarget::Guild => None,
      }
   }

   fn friends_collapsed(&self) -> bool {
      self
         .saved
         .rest_collapsed
         .get(&self.user_key)
         .copied()
         .unwrap_or(false)
   }

   fn unclaimed_channels(&self) -> Vec<u64> {
      let claimed: HashSet<u64> = self
         .categories()
         .iter()
         .flat_map(|cat| cat.channels.iter().filter_map(|ch| ch.parse().ok()))
         .collect();
      let mut ids: Vec<u64> = self
         .dm_channels
         .iter()
         .chain(self.group_dms.iter())
         .copied()
         .filter(|id| !claimed.contains(id))
         .collect();
      ids.sort_unstable();
      ids.dedup();
      ids
   }

   fn layout(&self) -> DmListLayout {
      let order = self.pin_order();
      let mut sections: Vec<DmSection> = self
         .categories()
         .iter()
         .map(|cat| {
            DmSection {
               id:        cat.id.clone(),
               name:      cat.display_name(),
               color:     Some(cat.color & 0x00FF_FFFF),
               channels:  cat
                  .channels
                  .iter()
                  .filter_map(|ch| ch.parse().ok())
                  .collect(),
               collapsed: cat.collapsed,
               order,
            }
         })
         .collect();
      sections.push(DmSection {
         id:        FRIENDS_SECTION_ID.to_owned(),
         name:      "Friends".to_owned(),
         color:     None,
         channels:  self.unclaimed_channels(),
         collapsed: self.friends_collapsed(),
         order:     DmSectionOrder::Recent,
      });
      DmListLayout {
         sections,
         dm_section_collapsible: self.can_collapse_dm_section,
         dm_section_collapsed:   self.saved.dm_section_collapsed,
      }
   }

   fn sync_layout(&self) {
      if let Some(handle) = &self.dm_list {
         handle.update(&self.layout());
      }
   }

   fn save_and_sync(&self) -> Result<(), String> {
      let result = if self.storage_corrupt {
         write(
            Level::Warn,
            "pin-dms: refusing to overwrite unparseable saved state on disk",
         );
         ui::toast(
            "Pin DMs saved state is unreadable; changes are not saved until the stored data is \
             repaired or removed",
         );
         Err("corrupt saved state".to_owned())
      } else if let Err(err) = storage::set(STATE_KEY, &self.saved.to_json()) {
         let msg = err.name().to_owned();
         write(Level::Warn, &format!("pin-dms: failed saving state: {msg}"));
         ui::toast("Pin DMs could not save changes; reload the plugin once storage is accessible");
         Err(msg)
      } else {
         Ok(())
      };
      self.sync_layout();
      result
   }

   fn pin_menu_children(&self) -> Vec<Choice> {
      std::iter::once(choice("Add Category", false))
         .chain(
            self
               .categories()
               .iter()
               .map(|c| choice(c.display_name(), false)),
         )
         .collect()
   }

   fn rebuild_pin_menus(&mut self) {
      self.pin_actions.clear();
      let children = self.pin_menu_children();
      for target in [MenuTarget::User, MenuTarget::Channel] {
         let pin = MenuAction {
            row:         Choice {
               label:  "Pin DMs".to_owned(),
               icon:   Some(Icon::Mana("Pin".to_owned())),
               danger: false,
            },
            priority:    0,
            conditional: true,
            children:    children.clone(),
         };
         register_menu(&mut self.pin_actions, Hook::MenuPin, target, &pin);
      }
   }

   fn reset_account(&mut self, new_key: String) {
      self.user_key = new_key;
      self.account_gen = self.account_gen.wrapping_add(1);
      self.user_to_dm.clear();
      self.dm_channels.clear();
      self.group_dms.clear();
      self.dialog = None;
      self.rebuild_pin_menus();
   }

   fn allocate_id(&mut self) -> String {
      self.next_seq = self.next_seq.wrapping_add(1);
      format!("{}-{}", now(), self.next_seq)
   }
}

fn account_key(user: Option<u64>) -> String {
   user.map_or_else(|| "default".to_owned(), |id| id.to_string())
}

fn define_settings() {
   settings::define(&[
      SettingSpec {
         key:         PIN_ORDER_KEY.to_owned(),
         title:       "Pin order".to_owned(),
         description: Some("Which order should pinned DMs be displayed in?".to_owned()),
         kind:        SettingKind::Select(SettingSelect {
            options: vec![
               SettingChoice {
                  value: "recent".to_owned(),
                  label: "Most recent message".to_owned(),
               },
               SettingChoice {
                  value: "custom".to_owned(),
                  label: "Custom (drag or right click channels to reorder)".to_owned(),
               },
            ],
            default: "recent".to_owned(),
         }),
      },
      SettingSpec {
         key:         COLLAPSE_DM_KEY.to_owned(),
         title:       "Collapse Direct Messages".to_owned(),
         description: Some(
            "Fold every category and the Friends section from the Direct Messages header"
               .to_owned(),
         ),
         kind:        SettingKind::Switch(settings::SwitchSpec {
            default: true,
            holds:   None,
         }),
      },
      SettingSpec {
         key:         ADD_CATEGORY_KEY.to_owned(),
         title:       "New Category".to_owned(),
         description: Some("Create a pinned DM category".to_owned()),
         kind:        SettingKind::Button(None),
      },
   ]);
}

fn is_custom_order(value: &SettingValue) -> bool {
   matches!(value, SettingValue::Text(t) if t == "custom")
}

fn load_saved() -> (SavedState, bool) {
   let Some(raw) = storage::get(STATE_KEY) else {
      return (SavedState::default(), false);
   };
   <SavedState as FromJson>::parse(&raw).map_or_else(
      || {
         write(
            Level::Warn,
            "pin-dms: saved state could not be parsed; using defaults without overwriting disk",
         );
         (SavedState::default(), true)
      },
      |saved| (saved, false),
   )
}

fn parse_cell_u64(cell: &SqlCell) -> Option<u64> {
   match cell {
      SqlCell::Text(s) => s.parse().ok(),
      SqlCell::Integer(n) => u64::try_from(*n).ok(),
      SqlCell::Blob(b) => std::str::from_utf8(b).ok()?.parse().ok(),
      SqlCell::Real(_) | SqlCell::Null => None,
   }
}

fn parse_value_id(val: &Value) -> Option<u64> {
   val.unsigned()
      .or_else(|| val.text().and_then(|s| s.parse().ok()))
}

fn record_dm_recipients(state: &mut State, ch_id: u64, arr: &Value, me: Option<u64>) -> bool {
   let mut recorded = false;
   for item in arr.items() {
      let uid = parse_value_id(&item).or_else(|| item.get("id").and_then(|v| parse_value_id(&v)));
      if let Some(uid) = uid
         && Some(uid) != me
      {
         state.user_to_dm.insert(uid, ch_id);
         recorded = true;
      }
   }
   recorded
}

async fn load_cached_channels() {
   let generation = STATE.with_borrow(|s| s.account_gen);
   let rows = sql(CHANNELS_SQL.to_owned(), Vec::new()).await;
   let me = current_user();
   STATE.with_borrow_mut(|state| {
      let rows = match rows {
         Ok(rows) => rows,
         Err(err) => {
            write(
               Level::Warn,
               &format!("pin-dms: sql cache query failed: {err}"),
            );
            return;
         },
      };
      if state.account_gen != generation {
         return;
      }
      for row in &rows.rows {
         let (Some(ch_id), Some(kind)) = (
            row.first().and_then(parse_cell_u64),
            row.get(1).and_then(parse_cell_u64),
         ) else {
            continue;
         };
         if kind == 3 {
            state.group_dms.insert(ch_id);
         } else if kind == 1 {
            state.dm_channels.insert(ch_id);
            for cell in row.iter().skip(2).take(2) {
               let text = match cell {
                  SqlCell::Text(s) => Some(s.as_str()),
                  SqlCell::Blob(b) => std::str::from_utf8(b).ok(),
                  _ => None,
               };
               if let Some(arr) = text.and_then(Value::parse) {
                  record_dm_recipients(state, ch_id, &arr, me);
               }
            }
         }
      }
   });
   STATE.with_borrow(State::sync_layout);
}

fn ingest_channel_json(state: &mut State, obj: &Value, me: Option<u64>) {
   let (Some(ch_id), Some(kind)) = (
      obj.get("id").and_then(|v| parse_value_id(&v)),
      obj.get("type").and_then(|v| v.unsigned()),
   ) else {
      return;
   };
   if kind == 3 {
      state.group_dms.insert(ch_id);
   } else if kind == 1 {
      state.dm_channels.insert(ch_id);
      let recorded = obj
         .get("recipient_ids")
         .is_some_and(|a| record_dm_recipients(state, ch_id, &a, me));
      if !recorded && let Some(recips) = obj.get("recipients") {
         record_dm_recipients(state, ch_id, &recips, me);
      }
   }
}

fn format_hex(rgb: u32) -> String {
   format!("#{:06X}", rgb & 0x00FF_FFFF)
}

fn parse_hex_color(input: &str) -> Option<u32> {
   let hex = input.trim().strip_prefix('#').unwrap_or(input.trim());
   (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
      .then(|| u32::from_str_radix(hex, 16).ok())
      .flatten()
}

fn swatch_value(rgb: u32) -> String {
   format!("{:06x}", rgb & 0x00FF_FFFF)
}

fn swatch_entries() -> Vec<SelectEntry> {
   SWATCHES
      .iter()
      .map(|&(rgb, name)| {
         SelectEntry {
            value: swatch_value(rgb),
            label: format!("{name} ({})", format_hex(rgb)),
         }
      })
      .collect()
}

fn swatch_name(rgb: u32) -> &'static str {
   SWATCHES
      .iter()
      .find(|&&(color, _)| (color & 0x00FF_FFFF) == (rgb & 0x00FF_FFFF))
      .map_or("Color", |&(_, name)| name)
}

fn swatch_svg(rgb: u32, selected: bool) -> String {
   let hex = format!("{:06X}", rgb & 0x00FF_FFFF);
   if selected {
      format!(
         r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#{hex}" fill-rule="evenodd" d="M12 2a10 10 0 1 0 0 20a10 10 0 1 0 0-20zm0 2a8 8 0 1 0 0 16a8 8 0 1 0 0-16z"/><circle cx="12" cy="12" r="3.5"/></svg>"##
      )
   } else {
      format!(
         r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="9" fill="#{hex}"/></svg>"##
      )
   }
}

fn slider_marks(max: f32, label: &str) -> Vec<SliderMark> {
   vec![
      SliderMark {
         value: 0.0,
         label: Some(label.to_owned()),
      },
      SliderMark {
         value: max,
         label: Some(format!("{max:.0}")),
      },
   ]
}

fn update_slider(node: &Node, last: &mut f32, value: f32, max: f32, label: &str) {
   let mut send = value.clamp(0.0, max);
   if (send - *last).abs() < 0.0005 {
      send = if send < max {
         (send + 0.001).min(max)
      } else {
         (send - 0.001).max(0.0)
      };
   }
   let _ = node.update_slider(&Slider {
      min:   0.0,
      max,
      step:  1.0,
      value: send,
      marks: slider_marks(max, label),
   });
   *last = send;
}

fn rgb_to_hsv(rgb: u32) -> (f32, f32, f32) {
   let r = ((rgb >> 16) & 0xFF) as f32 / 255.0;
   let g = ((rgb >> 8) & 0xFF) as f32 / 255.0;
   let b = (rgb & 0xFF) as f32 / 255.0;
   let max = r.max(g).max(b);
   let min = r.min(g).min(b);
   let delta = max - min;
   let hue = if delta == 0.0 {
      0.0
   } else if max == r {
      60.0 * (((g - b) / delta) % 6.0)
   } else if max == g {
      60.0 * (((b - r) / delta) + 2.0)
   } else {
      60.0 * (((r - g) / delta) + 4.0)
   };
   let hue = if hue < 0.0 { hue + 360.0 } else { hue };
   let saturation = if max == 0.0 { 0.0 } else { delta / max * 100.0 };
   (hue.rem_euclid(360.0), saturation, max * 100.0)
}

fn hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> u32 {
   let h = hue.rem_euclid(360.0) / 60.0;
   let s = (saturation / 100.0).clamp(0.0, 1.0);
   let v = (value / 100.0).clamp(0.0, 1.0);
   let c = v * s;
   let x = c * (1.0 - (h % 2.0 - 1.0).abs());
   let m = v - c;
   let (r, g, b) = match h.floor() as i32 {
      0 => (c, x, 0.0),
      1 => (x, c, 0.0),
      2 => (0.0, c, x),
      3 => (0.0, x, c),
      4 => (x, 0.0, c),
      _ => (c, 0.0, x),
   };
   let byte = |channel: f32| ((channel + m) * 255.0).round().clamp(0.0, 255.0) as u32;
   (byte(r) << 16) | (byte(g) << 8) | byte(b)
}

fn emoji_hook(index: usize) -> Hook {
   let tag = u32::from(Hook::EmojiPick0) + index as u32;
   Hook::try_from(tag).unwrap_or(Hook::DialogCancel)
}

fn emoji_for_hook(tag: Hook) -> Option<&'static str> {
   let index = u32::from(tag).checked_sub(u32::from(Hook::EmojiPick0))? as usize;
   EMOJI_CHOICES.get(index).copied()
}

fn swatch_hook(index: usize) -> Hook {
   let tag = u32::from(Hook::ColorSwatch0) + index as u32;
   Hook::try_from(tag).unwrap_or(Hook::DialogCancel)
}

fn swatch_for_hook(tag: Hook) -> Option<u32> {
   let index = u32::from(tag).checked_sub(u32::from(Hook::ColorSwatch0))? as usize;
   PICKER_SWATCHES.get(index).copied()
}

fn compose_name(name: &str, emoji: &str) -> String {
   match (name.trim(), emoji.trim()) {
      ("", "") => String::new(),
      (name, "") => name.to_owned(),
      ("", emoji) => emoji.to_owned(),
      (name, emoji) => format!("{emoji} {name}"),
   }
}

fn valid_emoji(emoji: &str) -> bool {
   if emoji.is_empty() {
      return true;
   }
   let chars: Vec<char> = emoji.chars().collect();
   if chars.len() > 16
      || chars
         .iter()
         .any(|&c| c.is_whitespace() || c.is_control())
   {
      return false;
   }
   if chars.last() == Some(&'\u{20E3}') && matches!(chars[0], '0'..='9' | '#' | '*') {
      let mut index = 1;
      if index + 1 < chars.len() && chars[index] == '\u{FE0F}' {
         index += 1;
      }
      return index + 1 == chars.len();
   }
   if chars.len() == 2 && chars.iter().all(|&c| is_regional_indicator(c)) {
      return true;
   }
   if !is_emoji_base(chars[0]) {
      return false;
   }
   let mut index = 1;
   while index < chars.len() {
      let c = chars[index];
      if is_emoji_modifier(c) {
         index += 1;
      } else if c == '\u{200D}'
         && chars
            .get(index + 1)
            .is_some_and(|&next| is_emoji_base(next))
      {
         index += 2;
      } else {
         return false;
      }
   }
   true
}

fn is_regional_indicator(c: char) -> bool {
   ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

fn is_emoji_modifier(c: char) -> bool {
   matches!(c, '\u{FE0E}' | '\u{FE0F}' | '\u{20E3}')
      || ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
      || ('\u{E0020}'..='\u{E007F}').contains(&c)
}

fn is_emoji_base(c: char) -> bool {
   let code = u32::from(c);
   matches!(
      code,
      0x00A9
         | 0x00AE
         | 0x203C
         | 0x2049
         | 0x2122
         | 0x2139
         | 0x2194..=0x2199
         | 0x21A9..=0x21AA
         | 0x231A..=0x231B
         | 0x2328
         | 0x23CF
         | 0x23E9..=0x23F3
         | 0x23F8..=0x23FA
         | 0x24C2
         | 0x25AA..=0x25AB
         | 0x25B6
         | 0x25C0
         | 0x25FB..=0x25FE
         | 0x2600..=0x27BF
         | 0x2934..=0x2935
         | 0x2B05..=0x2B07
         | 0x2B1B..=0x2B1C
         | 0x2B50
         | 0x2B55
         | 0x3030
         | 0x303D
         | 0x3297
         | 0x3299
         | 0x1F000..=0x1FAFF
   ) && !is_regional_indicator(c)
      && !('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
}

fn preview_text(name: &str, emoji: &str) -> String {
   let composed = compose_name(name, emoji);
   let label = if composed.is_empty() {
      "PREVIEW".to_owned()
   } else {
      composed.to_uppercase()
   };
   format!("▾  {}", label)
}

fn open_category_dialog(editing_id: Option<String>, initial_channel: Option<u64>) {
   if let Err(err) = try_open_category_dialog(editing_id, initial_channel) {
      write(
         Level::Warn,
         &format!("pin-dms: failed opening category dialog: {}", err.name()),
      );
      ui::toast("Could not open category dialog");
   }
}

fn try_open_category_dialog(
   editing_id: Option<String>,
   initial_channel: Option<u64>,
) -> Result<(), UiError> {
   STATE.with_borrow_mut(|s| s.dialog = None);

   let (initial_name, initial_emoji, initial_color, is_edit) = STATE.with_borrow(|s| {
      editing_id
         .as_deref()
         .and_then(|id| s.categories().iter().find(|c| c.id == id))
         .map_or_else(
            || (String::new(), String::new(), DEFAULT_COLOR, false),
            |c| (c.name.clone(), c.emoji.clone(), c.color, true),
         )
   });

   let root = Node::create(
      Hook::DialogRoot.into(),
      &Component::Column(Stack {
         gap:   Space::Xs,
         align: Align::Stretch,
         wrap:  false,
      }),
   )?;
   let plain_input = |tag: Hook, initial: String, placeholder: &str| {
      Node::create(
         tag.into(),
         &Component::Input(Input {
            initial,
            placeholder: placeholder.to_owned(),
            style: InputStyle::Plain,
            multiline: false,
         }),
      )
   };
   let entries = swatch_entries();
   let selected = entries
      .iter()
      .find(|e| e.value == swatch_value(initial_color))
      .map(|e| e.value.clone());
   let (hue, saturation, value) = rgb_to_hsv(initial_color);
   let make_slider = |tag: Hook, value: f32, max: f32, label: &str| {
      Node::create_slider(
         tag.into(),
         &Slider {
            min:   0.0,
            max,
            step:  1.0,
            value,
            marks: slider_marks(max, label),
         },
      )
      .ok()
   };

   let name_label = Node::create(
      Hook::DialogRoot.into(),
      &text_comp("Category Name", TextStyle::Label, None),
   )?;
   let name_node = plain_input(
      Hook::DialogName,
      initial_name.clone(),
      "Enter a category name",
   )?;
   let emoji_label = Node::create(
      Hook::DialogRoot.into(),
      &text_comp("Emoji (optional)", TextStyle::Label, None),
   )?;
   let emoji_node = plain_input(
      Hook::DialogEmoji,
      initial_emoji.clone(),
      "Optional, e.g. 💖",
   )?;
   let emoji_grid = Node::create(
      Hook::DialogRoot.into(),
      &Component::Scroll(Scroll {
         max_height: Some(70),
         columns:    8,
      }),
   )?;
   for (index, emoji) in EMOJI_CHOICES.iter().enumerate() {
      let button = Node::create(
         emoji_hook(index).into(),
         &Component::Button(Button {
            label:    (*emoji).to_owned(),
            icon:     None,
            style:    ButtonStyle::Pill,
            active:   false,
            disabled: false,
         }),
      )?;
      emoji_grid.insert(&button, None);
   }
   let preview_node = Node::create(
      Hook::DialogRoot.into(),
      &text_comp(
         preview_text(&initial_name, &initial_emoji),
         TextStyle::Heading,
         Some(initial_color & 0x00FF_FFFF),
      ),
   )?;
   let color_label = Node::create(
      Hook::DialogRoot.into(),
      &text_comp("Category Color", TextStyle::Label, None),
   )?;
   let select_node = Node::create_select(Hook::DialogColorSelect.into(), &Select {
      entries,
      selected,
   })?;
   let swatch_row = Node::create(
      Hook::DialogRoot.into(),
      &Component::Row(Stack {
         gap:   Space::Xs,
         align: Align::Center,
         wrap:  true,
      }),
   )?;
   let mut swatch_nodes = Vec::with_capacity(PICKER_SWATCHES.len());
   for (index, &rgb) in PICKER_SWATCHES.iter().enumerate() {
      let button = Node::create(
         swatch_hook(index).into(),
         &Component::Button(Button {
            label:    swatch_name(rgb).to_owned(),
            icon:     Some(Icon::Svg(swatch_svg(
               rgb,
               (rgb & 0x00FF_FFFF) == (initial_color & 0x00FF_FFFF),
            ))),
            style:    ButtonStyle::Icon,
            active:   false,
            disabled: false,
         }),
      )?;
      swatch_row.insert(&button, None);
      swatch_nodes.push(button);
   }
   let hue_node = make_slider(Hook::DialogColorHue, hue, 360.0, "Hue");
   let saturation_node =
      make_slider(Hook::DialogColorSaturation, saturation, 100.0, "Sat");
   let value_node = make_slider(Hook::DialogColorValue, value, 100.0, "Bright");
   let hex_input = format_hex(initial_color);
   let hex_node = plain_input(Hook::DialogColorHex, hex_input.clone(), "#99AAB5")?;
   let error_node = Node::create(
      Hook::DialogRoot.into(),
      &text_comp("", TextStyle::Muted, Some(0x00FF_7B72)),
   )?;
   for node in [
      &name_label,
      &name_node,
      &emoji_label,
      &emoji_node,
      &emoji_grid,
      &preview_node,
      &error_node,
      &color_label,
      &select_node,
      &swatch_row,
   ] {
      root.insert(node, None);
   }
   for node in [&hue_node, &saturation_node, &value_node]
      .into_iter()
      .flatten()
   {
      root.insert(node, None);
   }
   root.insert(&hex_node, None);

   let footer = Node::create(
      Hook::DialogRoot.into(),
      &Component::Row(Stack {
         gap:   Space::Sm,
         align: Align::Center,
         wrap:  false,
      }),
   )?;
   let btn = |tag: Hook, label: &str, style: ButtonStyle| {
      Node::create(
         tag.into(),
         &Component::Button(Button {
            label: label.to_owned(),
            icon: None,
            style,
            active: false,
            disabled: false,
         }),
      )
   };
   footer.insert(
      &btn(Hook::DialogCancel, "Cancel", ButtonStyle::Secondary)?,
      None,
   );
   footer.insert(
      &btn(
         Hook::DialogSave,
         if is_edit { "Save" } else { "Create" },
         ButtonStyle::Primary,
      )?,
      None,
   );

   let mounted = ui::open_dialog(
      &Dialog {
         title:    if is_edit {
            "Edit Category"
         } else {
            "New Category"
         }
         .to_owned(),
         subtitle: None,
         size:     DialogSize::Medium,
      },
      &root,
      Some(&footer),
   )?;

   STATE.with_borrow_mut(|state| {
      let account_key = state.user_key.clone();
      state.dialog = Some(CategoryDialog {
         _mounted: mounted,
         account_key,
         editing_id,
         initial_channel,
         name: initial_name,
         emoji: initial_emoji,
         color: initial_color,
         hue,
         saturation,
         value,
         sent_hue: hue,
         sent_saturation: saturation,
         sent_value: value,
         hex_input,
         emoji_node,
         color_select_node: select_node,
         swatch_nodes,
         hue_node,
         saturation_node,
         value_node,
         hex_node,
         preview_node,
         error_node,
      });
   });
   Ok(())
}

fn save_dialog_if_valid() {
   STATE.with_borrow_mut(|state| {
      let current_account = state.user_key.clone();
      let Some(dialog) = state.dialog.as_mut() else {
         return;
      };
      if dialog.account_key != current_account {
         state.dialog = None;
         return;
      }
      let name = dialog.name.trim().to_owned();
      if name.is_empty() {
         dialog.set_error("Category name cannot be empty");
         return;
      }
      let emoji = dialog.emoji.trim().to_owned();
      if !valid_emoji(&emoji) {
         dialog.set_error("Emoji must be one emoji, like 💖");
         return;
      }
      let Some(color) = parse_hex_color(&dialog.hex_input) else {
         dialog.set_error("Color must be a valid 6-digit hex code (e.g. #3498DB)");
         return;
      };
      let (editing_id, initial_channel) = (dialog.editing_id.clone(), dialog.initial_channel);
      state.dialog = None;

      if let Some(id) = editing_id {
         if let Some(cat) = state.categories_mut().iter_mut().find(|c| c.id == id) {
            cat.name = name;
            cat.emoji = emoji;
            cat.color = color;
         }
      } else {
         let id = state.allocate_id();
         state.categories_mut().push(Category {
            id: id.clone(),
            name,
            emoji,
            color,
            channels: Vec::new(),
            collapsed: false,
         });
         if let Some(ch) = initial_channel {
            state.add_channel(ch, &id);
         }
      }
      let _ = state.save_and_sync();
      state.rebuild_pin_menus();
   });
}

fn register_menu(actions: &mut Vec<Action>, tag: Hook, target: MenuTarget, menu: &MenuAction) {
   match ui::add_menu_action(tag.into(), target, menu) {
      Ok(action) => actions.push(action),
      Err(err) => {
         write(
            Level::Warn,
            &format!(
               "pin-dms: failed registering menu {:?}: {}",
               menu.row.label,
               err.name()
            ),
         )
      },
   }
}

fn register_static_menus(actions: &mut Vec<Action>) {
   let specs = [
      (Hook::MenuUnpin, "Unpin DM", 0, true),
      (Hook::MenuMoveUp, "Move Pin Up", 1, false),
      (Hook::MenuMoveDown, "Move Pin Down", 2, false),
   ];
   for target in [MenuTarget::User, MenuTarget::Channel] {
      for (tag, label, priority, danger) in specs {
         let menu = MenuAction {
            row: choice(label, danger),
            priority,
            conditional: true,
            children: Vec::new(),
         };
         register_menu(actions, tag, target, &menu);
      }
   }
}

enum CategoryMenuOp {
   Edit,
   Move(isize),
   Delete,
}

struct PinDms;

#[sunbird_sdk::plugin(
   tags: Hook,
   grants: [gateway],
   platform: "desktop",
   description: "Pin private channels and group DMs into collapsible colored categories",
   version: "0.2.0",
   author: "Based on Vencord's PinDMs by Ven and Aria",
)]
impl Plugin for PinDms {
   async fn init() -> Result<(), String> {
      define_settings();
      let custom_order = is_custom_order(&settings::get(PIN_ORDER_KEY));
      let can_collapse = matches!(settings::get(COLLAPSE_DM_KEY), SettingValue::Switch(true));
      let (saved, storage_corrupt) = load_saved();
      let user_key = account_key(current_user());

      let mut subs = Vec::new();
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      for (tag, ev) in [
         (Hook::Ready, GatewayEvent::Ready),
         (Hook::ChannelCreate, GatewayEvent::ChannelCreate),
         (Hook::ChannelUpdate, GatewayEvent::ChannelUpdate),
         (Hook::ChannelDelete, GatewayEvent::ChannelDelete),
      ] {
         let name = ev.name();
         match gateway::subscribe(tag.into(), name, all) {
            Ok(sub) => subs.push(sub),
            Err(GatewayError::NotInThisBuild) => {
               write(
                  Level::Warn,
                  &format!("pin-dms: no {name} event in this build"),
               )
            },
            Err(err) => {
               write(
                  Level::Warn,
                  &format!("pin-dms: failed subscribing to {name}: {}", err.name()),
               )
            },
         }
      }

      let mut actions = Vec::new();
      register_static_menus(&mut actions);

      let layout = STATE.with_borrow_mut(|state| {
         state.saved = saved;
         state.storage_corrupt = storage_corrupt;
         state.user_key = user_key;
         state.account_gen = state.account_gen.wrapping_add(1);
         state.custom_order = custom_order;
         state.can_collapse_dm_section = can_collapse;
         state._subs = subs;
         state._static_actions = actions;
         state.rebuild_pin_menus();
         state.layout()
      });

      match ui::set_dm_list(&layout) {
         Ok(handle) => STATE.with_borrow_mut(|s| s.dm_list = Some(handle)),
         Err(UiError::Refused) => {
            return Err("another plugin already manages the DM list".to_owned());
         },
         Err(err) => return Err(err.name().to_owned()),
      }
      match Node::create(
         Hook::HeaderNewCategory.into(),
         &Component::Button(Button {
            label:    "New category".to_owned(),
            icon:     Some(Icon::Mana("FolderPlus".to_owned())),
            style:    ButtonStyle::Icon,
            active:   false,
            disabled: false,
         }),
      ) {
         Ok(node) => {
            match ui::mount(Slot::DmHeaderActions.name(), &node) {
               Ok(mounted) => {
                  STATE.with_borrow_mut(|s| {
                     s.header_button = Some(HeaderButton {
                        _node:    node,
                        _mounted: mounted,
                     });
                  });
               },
               Err(err) => {
                  write(
                     Level::Info,
                     &format!("pin-dms: no DM header button: {}", err.name()),
                  )
               },
            }
         },
         Err(err) => {
            write(
               Level::Warn,
               &format!(
                  "pin-dms: could not build the DM header button: {}",
                  err.name()
               ),
            )
         },
      }

      load_cached_channels().await;
      Ok(())
   }

   async fn setting_changed(key: String, value: SettingValue) {
      STATE.with_borrow_mut(|state| {
         match key.as_str() {
            PIN_ORDER_KEY => state.custom_order = is_custom_order(&value),
            COLLAPSE_DM_KEY => {
               if let SettingValue::Switch(on) = value {
                  state.can_collapse_dm_section = on;
               }
            },
            _ => return,
         }
         state.sync_layout();
      });
   }

   async fn setting_pressed(key: String) {
      if key == ADD_CATEGORY_KEY {
         open_category_dialog(None, None);
      }
   }

   async fn account_switched(user: u64) {
      STATE.with_borrow_mut(|state| {
         state.reset_account(account_key(Some(user)));
         state.sync_layout();
      });
      load_cached_channels().await;
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let json = payload.json();
      let me = current_user();
      STATE.with_borrow_mut(|state| {
         match tag {
            Hook::Ready => {
               let new_key = account_key(me);
               if state.user_key != new_key {
                  state.reset_account(new_key);
               }
               if let Some(list) = json.get("private_channels") {
                  for ch in list.items() {
                     ingest_channel_json(state, &ch, me);
                  }
               }
               state.sync_layout();
            },
            Hook::ChannelCreate | Hook::ChannelUpdate => {
               ingest_channel_json(state, &json, me);
               state.sync_layout();
            },
            Hook::ChannelDelete => {
               if let Some(ch_id) = json.get("id").and_then(|v| parse_value_id(&v)) {
                  state.user_to_dm.retain(|_, known| *known != ch_id);
                  state.dm_channels.remove(&ch_id);
                  let group = state.group_dms.remove(&ch_id)
                     || json.get("type").and_then(|v| v.unsigned()) == Some(3);
                  if group && state.remove_channel(ch_id) {
                     let _ = state.save_and_sync();
                  }
               }
               state.sync_layout();
            },
            _ => {},
         }
      });
      if tag == Hook::Ready {
         load_cached_channels().await;
      }
   }

   fn menu_action_visible(tag: Hook, target: MenuTarget, id: u64) -> bool {
      STATE.with_borrow(|state| {
         let Some(ch) = state.resolve_target(target, id) else {
            return false;
         };
         match tag {
            Hook::MenuPin => state.find_channel(ch).is_none(),
            Hook::MenuUnpin => state.find_channel(ch).is_some(),
            Hook::MenuMoveUp => state.custom_order && state.can_move_channel(ch, -1),
            Hook::MenuMoveDown => state.custom_order && state.can_move_channel(ch, 1),
            _ => false,
         }
      })
   }

   fn menu_children(tag: Hook, _target: MenuTarget, _id: u64) -> Vec<Choice> {
      if tag == Hook::MenuPin {
         STATE.with_borrow(State::pin_menu_children)
      } else {
         Vec::new()
      }
   }

   async fn menu_action(tag: Hook, child: Option<u32>, target: MenuTarget, id: u64) {
      let Some(ch) = STATE.with_borrow(|s| s.resolve_target(target, id)) else {
         return;
      };
      match tag {
         Hook::MenuPin => {
            match child {
               None | Some(0) => open_category_dialog(None, Some(ch)),
               Some(idx) => {
                  STATE.with_borrow_mut(|state| {
                     if let Some(cat_id) = state
                        .categories()
                        .get((idx - 1) as usize)
                        .map(|c| c.id.clone())
                        && state.add_channel(ch, &cat_id)
                     {
                        let _ = state.save_and_sync();
                     }
                  })
               },
            }
         },
         Hook::MenuUnpin => {
            STATE.with_borrow_mut(|s| {
               if s.remove_channel(ch) {
                  let _ = s.save_and_sync();
               }
            })
         },
         Hook::MenuMoveUp | Hook::MenuMoveDown => {
            let delta = if tag == Hook::MenuMoveUp { -1 } else { 1 };
            STATE.with_borrow_mut(|s| {
               if s.move_channel(ch, delta) {
                  let _ = s.save_and_sync();
               }
            });
         },
         _ => {},
      }
   }

   async fn dm_section(event: DmSectionEvent) {
      match event {
         DmSectionEvent::Toggle(id) => {
            STATE.with_borrow_mut(|s| {
               if id == FRIENDS_SECTION_ID {
                  let collapsed = !s.friends_collapsed();
                  s.saved.rest_collapsed.insert(s.user_key.clone(), collapsed);
                  let _ = s.save_and_sync();
               } else if let Some(cat) = s.categories_mut().iter_mut().find(|c| c.id == id) {
                  cat.collapsed = !cat.collapsed;
                  let _ = s.save_and_sync();
               }
            })
         },
         DmSectionEvent::ToggleDmSection => {
            STATE.with_borrow_mut(|s| {
               if s.can_collapse_dm_section {
                  s.saved.dm_section_collapsed = !s.saved.dm_section_collapsed;
                  let _ = s.save_and_sync();
               }
            })
         },
         DmSectionEvent::ContextMenu(id) => {
            let (title, options, ops) = STATE.with_borrow(|state| {
               let Some(cat) = state.categories().iter().find(|c| c.id == id) else {
                  return (String::new(), Vec::new(), Vec::new());
               };
               let mut options = vec![choice("Edit Category", false)];
               let mut ops = vec![CategoryMenuOp::Edit];
               for (delta, label) in [(-1, "Move Up"), (1, "Move Down")] {
                  if state.can_move_category(&id, delta) {
                     options.push(choice(label, false));
                     ops.push(CategoryMenuOp::Move(delta));
                  }
               }
               options.push(choice("Delete Category", true));
               ops.push(CategoryMenuOp::Delete);
               (cat.display_name(), options, ops)
            });
            if ops.is_empty() {
               return;
            }
            let Some(picked) = ui::choose(Some(title), None, options).await else {
               return;
            };
            let Some(op) = ops.get(picked as usize) else {
               return;
            };
            match op {
               CategoryMenuOp::Edit => open_category_dialog(Some(id), None),
               &CategoryMenuOp::Move(delta) => {
                  STATE.with_borrow_mut(|s| {
                     if s.move_category(&id, delta) {
                        let _ = s.save_and_sync();
                        s.rebuild_pin_menus();
                     }
                  })
               },
               CategoryMenuOp::Delete => {
                  let deleted = STATE.with_borrow_mut(|s| {
                     let before = s.categories().len();
                     s.categories_mut().retain(|c| c.id != id);
                     (s.categories().len() != before).then(|| {
                        let res = s.save_and_sync();
                        s.rebuild_pin_menus();
                        res
                     })
                  });
                  match deleted {
                     Some(Ok(())) => ui::toast("Category deleted"),
                     Some(Err(_)) => ui::toast("Category deleted, but changes could not be saved"),
                     None => {},
                  }
               },
            }
         },
         DmSectionEvent::MoveSection(mv) => {
            STATE.with_borrow_mut(|s| {
               if s.move_section_to(&mv.section, &mv.target, mv.after) {
                  let _ = s.save_and_sync();
                  s.rebuild_pin_menus();
               }
            })
         },
         DmSectionEvent::MoveChannel(mv) => {
            let res = STATE.with_borrow_mut(|s| {
               let res = s.move_channel_to(mv.channel, mv.section.as_deref(), mv.target, mv.after);
               if res.changed {
                  let _ = s.save_and_sync();
               }
               res
            });
            if res.warn_recent {
               ui::toast(
                  "Set Pin Order to Custom in Pin DMs settings to reorder DMs within a category",
               );
            }
         },
      }
   }

   async fn ui_event(tag: Hook, event: UiEvent, _place: Place) {
      if let Some(emoji) = emoji_for_hook(tag) {
         if matches!(event, UiEvent::Press) {
            STATE.with_borrow_mut(|s| {
               if let Some(d) = s.dialog.as_mut() {
                  d.emoji = emoji.to_owned();
                  d.emoji_node.set_input(emoji);
                  d.set_preview();
                  d.set_error("");
               }
            });
         }
         return;
      }
      if let Some(color) = swatch_for_hook(tag) {
         if matches!(event, UiEvent::Press) {
            STATE.with_borrow_mut(|s| {
               if let Some(d) = s.dialog.as_mut() {
                  d.color = color & 0x00FF_FFFF;
                  d.hex_input = format_hex(d.color);
                  d.sync_color_nodes(true, false, None);
                  d.set_error("");
               }
            });
         }
         return;
      }
      match (tag, event) {
         (Hook::DialogName, UiEvent::Input(text)) => {
            STATE.with_borrow_mut(|s| {
               if let Some(d) = s.dialog.as_mut() {
                  d.name = text;
                  d.set_preview();
                  d.set_error("");
               }
            })
         },
         (Hook::DialogEmoji, UiEvent::Input(text)) => {
            STATE.with_borrow_mut(|s| {
               if let Some(d) = s.dialog.as_mut() {
                  d.emoji = text;
                  d.set_preview();
                  d.set_error("");
               }
            })
         },
         (Hook::DialogColorSelect, UiEvent::Input(hex)) => {
            if let Some(color) = parse_hex_color(&hex) {
               let formatted = format_hex(color);
               STATE.with_borrow_mut(|s| {
                  if let Some(d) = s.dialog.as_mut() {
                     d.color = color;
                     d.hex_input = formatted.clone();
                     d.sync_color_nodes(true, false, None);
                     d.set_error("");
                  }
               });
            }
         },
         (
            Hook::DialogColorHue | Hook::DialogColorSaturation | Hook::DialogColorValue,
            UiEvent::Input(text),
         ) => {
            let Ok(value) = text.parse::<f32>() else {
               return;
            };
            STATE.with_borrow_mut(|s| {
               if let Some(d) = s.dialog.as_mut() {
                  let (channel, max) = match tag {
                     Hook::DialogColorHue => (0, 360.0),
                     Hook::DialogColorSaturation => (1, 100.0),
                     _ => (2, 100.0),
                  };
                  let value = value.clamp(0.0, max);
                  match channel {
                     0 => d.hue = value,
                     1 => d.saturation = value,
                     _ => d.value = value,
                  }
                  d.color = hsv_to_rgb(d.hue, d.saturation, d.value);
                  d.hex_input = format_hex(d.color);
                  d.sync_color_nodes(true, true, Some(channel));
                  d.set_error("");
               }
            });
         },
         (Hook::DialogColorHex, UiEvent::Input(text)) => {
            STATE.with_borrow_mut(|s| {
               if let Some(d) = s.dialog.as_mut() {
                  d.hex_input = text.clone();
                  if let Some(color) = parse_hex_color(&text) {
                     d.color = color;
                     d.sync_color_nodes(false, false, None);
                     d.set_error("");
                  }
               }
            })
         },
         (Hook::DialogName | Hook::DialogEmoji | Hook::DialogColorHex, UiEvent::Submit(_))
         | (Hook::DialogSave, UiEvent::Press) => save_dialog_if_valid(),
         (Hook::DialogCancel, UiEvent::Press) | (Hook::DialogRoot, UiEvent::Dismissed) => {
            STATE.with_borrow_mut(|s| s.dialog = None);
         },
         (Hook::HeaderNewCategory, UiEvent::Press) => open_category_dialog(None, None),
         _ => {},
      }
   }
}
