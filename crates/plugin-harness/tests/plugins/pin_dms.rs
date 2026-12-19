use phoenix_runtime::MountSlot;
use plugin_harness::{
   Change,
   DmChannelMove,
   DmSectionEvent,
   DmSectionMove,
   DmSectionOrder,
   Host,
   scenario,
};

const FRIENDS_ID: &str = "__friends__";

fn category_sections(app: &plugin_harness::App) -> Vec<phoenix_runtime::DmSectionSpec> {
   app
      .dm_list()
      .unwrap()
      .sections
      .into_iter()
      .filter(|section| section.id != FRIENDS_ID)
      .collect()
}

fn friends_section(app: &plugin_harness::App) -> phoenix_runtime::DmSectionSpec {
   app
      .dm_list()
      .unwrap()
      .sections
      .into_iter()
      .find(|section| section.id == FRIENDS_ID)
      .expect("friends catch-all section")
}

fn user_action<'a>(app: &'a plugin_harness::App, label: &str) -> plugin_harness::UserAction<'a> {
   app.user_actions()
      .into_iter()
      .find(|a| a.label() == label)
      .unwrap_or_else(|| panic!("missing user menu action {label:?}"))
}

fn channel_action<'a>(
   app: &'a plugin_harness::App,
   label: &str,
) -> plugin_harness::ChannelAction<'a> {
   app.channel_actions()
      .into_iter()
      .find(|a| a.label() == label)
      .unwrap_or_else(|| panic!("missing channel menu action {label:?}"))
}

fn create_cat(
   app: &plugin_harness::App,
   user: plugin_harness::User,
   name: &str,
   hex: Option<&str>,
) {
   user_action(app, "Pin DMs").press_row(0, user);
   let dialog = app.page();
   assert_eq!(dialog.title(), "New Category");
   dialog.type_text(0, name);
   if let Some(color) = hex {
      dialog.type_text(2, color);
   }
   press_submit(&dialog);
}

fn section_names(app: &plugin_harness::App) -> Vec<String> {
   category_sections(app).into_iter().map(|s| s.name).collect()
}

fn press_submit(dialog: &plugin_harness::Page<'_>) {
   let at = dialog
      .buttons()
      .iter()
      .rposition(|label| *label == "Create" || *label == "Save")
      .expect("dialog submit button");
   dialog.press(at);
}

fn move_section(app: &plugin_harness::App, section: &str, target: &str, after: bool) {
   app.dm_section(DmSectionEvent::MoveSection(DmSectionMove {
      section: section.to_owned(),
      target: target.to_owned(),
      after,
   }));
}

fn move_channel(
   app: &plugin_harness::App,
   channel: u64,
   section: Option<&str>,
   target: Option<u64>,
   after: bool,
) {
   app.dm_section(DmSectionEvent::MoveChannel(DmChannelMove {
      channel,
      section: section.map(str::to_owned),
      target,
      after,
   }));
}

scenario!(pins_and_unpins_dms_and_group_dms, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let (alice, stranger) = (app.user(), app.user());
   let dm = app.dm_with(alice);
   let gdm = app.group_dm(&[alice, stranger]);
   let guild_ch = app.server().channel();
   app.change(Change::SignedIn);

   let (pin, unpin) = (user_action(app, "Pin DMs"), user_action(app, "Unpin DM"));
   assert!(pin.shown_on(alice) && !pin.shown_on(stranger) && !unpin.shown_on(alice));
   assert_eq!(pin.children(alice), ["Add Category"]);

   create_cat(app, alice, "Best Friends", Some("#E74C3C"));
   let layout = app.dm_list().unwrap();
   assert_eq!(layout.sections.len(), 2);
   assert_eq!(layout.sections[0].name, "Best Friends");
   assert_eq!(layout.sections[0].color, Some(0x00E7_4C3C));
   assert_eq!(layout.sections[0].channels, [dm.id()]);
   assert!(!layout.sections[0].collapsed && layout.sections[0].order == DmSectionOrder::Recent);

   assert!(!user_action(app, "Pin DMs").shown_on(alice) && unpin.shown_on(alice));
   unpin.press(alice);
   assert_eq!(app.dm_list().unwrap().sections[0].channels, [0u64; 0]);

   let pin = user_action(app, "Pin DMs");
   assert!(pin.shown_on(alice) && pin.children(alice) == ["Add Category", "Best Friends"]);
   pin.press_row(1, alice);
   assert_eq!(app.dm_list().unwrap().sections[0].channels, [dm.id()]);

   let (pin, unpin) = (
      channel_action(app, "Pin DMs"),
      channel_action(app, "Unpin DM"),
   );
   assert!(pin.shown_on(gdm) && !pin.shown_on(guild_ch) && !unpin.shown_on(gdm));
   pin.press_row(0, gdm);
   let dialog = app.page();
   dialog.type_text(0, "Squad");
   press_submit(&dialog);
   let layout = app.dm_list().unwrap();
   assert_eq!(layout.sections[1].name, "Squad");
   assert_eq!(layout.sections[1].channels, [gdm.id()]);
   assert!(unpin.shown_on(gdm));
   unpin.press(gdm);
   assert_eq!(app.dm_list().unwrap().sections[1].channels, [0u64; 0]);
});

scenario!(
   collapse_survives_a_restart_and_the_layout_leaves_with_the_plugin,
   |app| {
      if matches!(app.host(), Host::Android | Host::Ios) {
         return;
      }
      let coworker = app.user();
      let dm = app.dm_with(coworker);
      app.change(Change::SignedIn);
      let layout = app.dm_list().expect("dm list registered on start");
      assert!(layout.dm_section_collapsible && !layout.dm_section_collapsed);
      assert_eq!(layout.sections.len(), 1);
      assert_eq!(layout.sections[0].id, FRIENDS_ID);
      assert_eq!(layout.sections[0].channels, [dm.id()]);
      create_cat(app, coworker, "Work", None);

      let cat_id = app.dm_list().unwrap().sections[0].id.clone();
      app.dm_section(DmSectionEvent::Toggle(cat_id));
      assert!(app.dm_list().unwrap().sections[0].collapsed);

      app.setting("canCollapseDmSection").switch(false);
      assert!(!app.dm_list().unwrap().dm_section_collapsible);
      app.setting("canCollapseDmSection").switch(true);
      app.dm_section(DmSectionEvent::ToggleDmSection);
      let collapsed = app.dm_list().unwrap();
      assert!(collapsed.dm_section_collapsible && collapsed.dm_section_collapsed);

      app.turn(false);
      assert!(app.dm_list().is_none());
      app.turn(true);
      let restored = app.dm_list().unwrap();
      assert!(restored.dm_section_collapsible && restored.dm_section_collapsed);
      assert_eq!(restored.sections[0].name, "Work");
      assert!(restored.sections[0].collapsed && restored.sections[0].channels == [dm.id()]);
   }
);

scenario!(
   custom_order_reorders_channels_and_context_menu_manages_categories,
   |app| {
      if matches!(app.host(), Host::Android | Host::Ios) {
         return;
      }
      let (u1, u2, u3) = (app.user(), app.user(), app.user());
      let (dm1, dm2, dm3) = (app.dm_with(u1), app.dm_with(u2), app.dm_with(u3));
      app.change(Change::SignedIn);
      app.setting("pinOrder").pick("custom");

      create_cat(app, u1, "First", None);
      user_action(app, "Pin DMs").press_row(1, u2);
      create_cat(app, u3, "Second", None);

      let layout = app.dm_list().unwrap();
      let (first_id, second_id) = (layout.sections[0].id.clone(), layout.sections[1].id.clone());
      assert_eq!(layout.sections[0].channels, [dm1.id(), dm2.id()]);
      assert_eq!(layout.sections[1].channels, [dm3.id()]);
      assert_eq!(layout.sections[0].order, DmSectionOrder::Custom);

      let (move_up, move_down) = (
         user_action(app, "Move Pin Up"),
         user_action(app, "Move Pin Down"),
      );
      assert!(
         !move_up.shown_on(u1)
            && move_down.shown_on(u1)
            && move_up.shown_on(u2)
            && !move_down.shown_on(u2)
      );
      move_up.press(u2);
      assert_eq!(app.dm_list().unwrap().sections[0].channels, [
         dm2.id(),
         dm1.id()
      ]);
      move_down.press(u2);
      assert_eq!(app.dm_list().unwrap().sections[0].channels, [
         dm1.id(),
         dm2.id()
      ]);

      // Move Down, Move Up, then move Second up via context menu.
      for (id, expected) in [
         (&first_id, [&second_id, &first_id]),
         (&first_id, [&first_id, &second_id]),
         (&second_id, [&second_id, &first_id]),
      ] {
         app.pick(1);
         app.dm_section(DmSectionEvent::ContextMenu(id.clone()));
         let secs = app.dm_list().unwrap().sections;
         assert_eq!([&secs[0].id, &secs[1].id], expected);
      }

      app.pick(0);
      app.dm_section(DmSectionEvent::ContextMenu(first_id));
      let edit = app.page();
      assert_eq!(edit.title(), "Edit Category");
      edit.type_text(0, "VIP");
      edit.type_text(2, "#2ECC71");
      press_submit(&edit);
      let edited = app.dm_list().unwrap();
      assert_eq!(edited.sections[1].name, "VIP");
      assert_eq!(edited.sections[1].color, Some(0x002E_CC71));

      app.pick(2);
      app.dm_section(DmSectionEvent::ContextMenu(second_id));
      assert_eq!(section_names(app), ["VIP"]);
      assert!(app.toasts().iter().any(|t| t == "Category deleted"));
   }
);

scenario!(
   drag_and_drop_reorders_categories_and_moves_channels,
   |app| {
      if matches!(app.host(), Host::Android | Host::Ios) {
         return;
      }
      let (u1, u2, u3, u4) = (app.user(), app.user(), app.user(), app.user());
      let (dm1, dm2, dm3, dm4) = (
         app.dm_with(u1),
         app.dm_with(u2),
         app.dm_with(u3),
         app.dm_with(u4),
      );
      app.change(Change::SignedIn);

      create_cat(app, u1, "Alpha", None);
      create_cat(app, u2, "Beta", None);
      create_cat(app, u3, "Gamma", None);
      let secs = app.dm_list().unwrap().sections;
      let (alpha, beta, gamma) = (secs[0].id.clone(), secs[1].id.clone(), secs[2].id.clone());

      move_section(app, &alpha, &gamma, true);
      assert_eq!(section_names(app), ["Beta", "Gamma", "Alpha"]);
      assert_eq!(user_action(app, "Pin DMs").children(u4), [
         "Add Category",
         "Beta",
         "Gamma",
         "Alpha"
      ]);

      move_channel(app, dm3.id(), Some(&gamma), Some(dm3.id()), false);
      move_channel(app, dm4.id(), Some(&gamma), None, false);
      move_channel(app, dm2.id(), Some(&gamma), Some(dm4.id()), true);
      move_channel(app, dm2.id(), Some(&gamma), Some(dm4.id()), false);
      assert!(app.toasts().iter().any(|t| t.contains("Custom")));

      app.setting("pinOrder").pick("custom");
      assert_eq!(app.dm_list().unwrap().sections[1].channels, [
         dm2.id(),
         dm4.id(),
         dm3.id()
      ]);

      move_channel(app, dm1.id(), Some(&gamma), Some(dm4.id()), false);
      let updated = app.dm_list().unwrap();
      assert_eq!(updated.sections[2].channels, [0u64; 0]);
      assert_eq!(updated.sections[1].channels, [
         dm2.id(),
         dm1.id(),
         dm4.id(),
         dm3.id()
      ]);

      move_section(app, &beta, &alpha, false);
      move_channel(app, dm1.id(), None, None, false);
      assert_eq!(section_names(app), ["Gamma", "Beta", "Alpha"]);
      assert_eq!(app.dm_list().unwrap().sections[0].channels, [
         dm2.id(),
         dm4.id(),
         dm3.id()
      ]);
      assert!(!user_action(app, "Unpin DM").shown_on(u1));

      app.restart();
      let reloaded = app.dm_list().unwrap();
      assert_eq!(section_names(app), ["Gamma", "Beta", "Alpha"]);
      assert_eq!(reloaded.sections[0].id, gamma);
      assert_eq!(reloaded.sections[0].channels, [
         dm2.id(),
         dm4.id(),
         dm3.id()
      ]);
   }
);

scenario!(
   settings_new_category_button_color_select_and_hex_validation,
   |app| {
      if matches!(app.host(), Host::Android | Host::Ios) {
         return;
      }
      app.change(Change::SignedIn);
      app.setting("addCategory").press();
      let dialog = app.page();
      assert_eq!(dialog.title(), "New Category");
      dialog.type_text(0, "Palette");
      dialog.type_text(2, "not-a-hex");
      press_submit(&dialog);
      assert!(category_sections(app).is_empty());

      dialog.pick(0, "1abc9c");
      press_submit(&dialog);
      let layout = app.dm_list().unwrap();
      assert_eq!(layout.sections[0].name, "Palette");
      assert_eq!(layout.sections[0].color, Some(0x001A_BC9C));
   }
);

scenario!(
   header_button_creates_categories_with_emoji_and_edits_them,
   |app| {
      if matches!(app.host(), Host::Android | Host::Ios) {
         return;
      }
      app.change(Change::SignedIn);
      app.button(MountSlot::DmHeaderActions).press();
      let dialog = app.page();
      assert_eq!(dialog.title(), "New Category");
      dialog.type_text(0, "Besties");
      dialog.type_text(1, "💖");
      dialog.pick(0, "2ecc71");
      press_submit(&dialog);
      let layout = app.dm_list().unwrap();
      assert_eq!(layout.sections[0].name, "💖 Besties");
      assert_eq!(layout.sections[0].color, Some(0x002E_CC71));

      app.restart();
      assert_eq!(section_names(app), ["💖 Besties"]);
      let id = layout.sections[0].id.clone();
      app.pick(0);
      app.dm_section(DmSectionEvent::ContextMenu(id.clone()));
      let edit = app.page();
      assert_eq!(edit.title(), "Edit Category");
      for bad in ["abc", "café", "💖🎮", "\u{200B}"] {
         edit.type_text(1, bad);
         press_submit(&edit);
         assert_eq!(app.dm_list().unwrap().sections[0].name, "💖 Besties");
      }
      edit.type_text(1, "👍🏽");
      press_submit(&edit);
      assert_eq!(app.dm_list().unwrap().sections[0].name, "👍🏽 Besties");
      app.pick(0);
      app.dm_section(DmSectionEvent::ContextMenu(id));
      let edit = app.page();
      edit.type_text(1, "");
      edit.type_text(0, "Close Friends");
      press_submit(&edit);
      assert_eq!(app.dm_list().unwrap().sections[0].name, "Close Friends");

      app.restart();
      assert_eq!(section_names(app), ["Close Friends"]);
      assert!(app.dm_list().unwrap().sections[0].channels.is_empty());
   }
);

scenario!(
   group_dms_drag_into_empty_collapsed_and_between_categories,
   |app| {
      if matches!(app.host(), Host::Android | Host::Ios) {
         return;
      }
      let alice = app.user();
      let bob = app.user();
      let gdm = app.group_dm(&[alice, bob]);
      app.change(Change::SignedIn);
      app.button(MountSlot::DmHeaderActions).press();
      let dialog = app.page();
      dialog.type_text(0, "Alpha");
      press_submit(&dialog);
      app.button(MountSlot::DmHeaderActions).press();
      let dialog = app.page();
      dialog.type_text(0, "Beta");
      press_submit(&dialog);
      let secs = app.dm_list().unwrap().sections;
      let (alpha, beta) = (secs[0].id.clone(), secs[1].id.clone());

      move_channel(app, gdm.id(), Some(&alpha), None, false);
      assert_eq!(app.dm_list().unwrap().sections[0].channels, [gdm.id()]);
      app.dm_section(DmSectionEvent::Toggle(alpha.clone()));
      assert!(app.dm_list().unwrap().sections[0].collapsed);
      assert_eq!(app.dm_list().unwrap().sections[0].channels, [gdm.id()]);
      app.dm_section(DmSectionEvent::Toggle(alpha));
      assert!(!app.dm_list().unwrap().sections[0].collapsed);

      app.dm_section(DmSectionEvent::Toggle(beta.clone()));
      assert!(app.dm_list().unwrap().sections[1].collapsed);
      move_channel(app, gdm.id(), Some(&beta), None, false);
      let moved = app.dm_list().unwrap();
      assert_eq!(moved.sections[0].channels, [0u64; 0]);
      assert!(moved.sections[1].collapsed);
      assert_eq!(moved.sections[1].channels, [gdm.id()]);
      app.dm_section(DmSectionEvent::Toggle(beta));
      assert!(!app.dm_list().unwrap().sections[1].collapsed);

      move_channel(app, gdm.id(), None, None, false);
      assert_eq!(app.dm_list().unwrap().sections[1].channels, [0u64; 0]);
   }
);

scenario!(
   color_and_emoji_pickers_update_the_dialog,
   |app| {
      if matches!(app.host(), Host::Android | Host::Ios) {
         return;
      }
      app.change(Change::SignedIn);
      app.button(MountSlot::DmHeaderActions).press();
      let dialog = app.page();
      dialog.type_text(0, "Picked");
      let emoji = dialog
         .buttons()
         .iter()
         .position(|label| *label == "🔥")
         .expect("emoji picker button");
      dialog.press(emoji);
      let swatch = dialog
         .buttons()
         .iter()
         .position(|label| *label == "Magenta")
         .expect("color swatch button");
      dialog.press(swatch);
      press_submit(&app.page());

      let layout = app.dm_list().unwrap();
      assert_eq!(layout.sections[0].name, "🔥 Picked");
      assert_eq!(layout.sections[0].color, Some(0x00E9_1E63));

      let id = layout.sections[0].id.clone();
      app.pick(0);
      app.dm_section(DmSectionEvent::ContextMenu(id));
      let edit = app.page();
      let emoji = edit
         .buttons()
         .iter()
         .position(|label| *label == "👻")
         .expect("emoji picker button");
      edit.press(emoji);
      let swatch = edit
         .buttons()
         .iter()
         .position(|label| *label == "Teal")
         .expect("color swatch button");
      edit.press(swatch);
      press_submit(&app.page());

      let updated = app.dm_list().unwrap();
      assert_eq!(updated.sections[0].name, "👻 Picked");
      assert_eq!(updated.sections[0].color, Some(0x001A_BC9C));
   }
);

scenario!(
   color_sliders_pick_an_hsv_color,
   |app| {
      if matches!(app.host(), Host::Android | Host::Ios) {
         return;
      }
      app.change(Change::SignedIn);
      app.button(MountSlot::DmHeaderActions).press();
      let dialog = app.page();
      dialog.type_text(0, "Sliders");
      dialog.slide(0, "120");
      dialog.slide(1, "100");
      dialog.slide(2, "100");
      press_submit(&app.page());
      assert_eq!(app.dm_list().unwrap().sections[0].color, Some(0x0000_FF00));
   }
);

scenario!(
   closed_dms_stay_pinned_and_deleted_group_dms_leave_categories,
   |app| {
      if matches!(app.host(), Host::Android | Host::Ios) {
         return;
      }
      let alice = app.user();
      let bob = app.user();
      let gdm = app.group_dm(&[alice, bob]);
      let (created_dm_id, updated_dm_id) = (9_100_000_001_u64, 9_100_000_002_u64);
      app.change(Change::SignedIn);
      app.setting("pinOrder").pick("custom");
      assert!(
         !user_action(app, "Pin DMs").shown_on(alice) && !user_action(app, "Pin DMs").shown_on(bob)
      );

      app.change(Change::DmCreated {
         channel:   created_dm_id,
         recipient: alice.id(),
      });
      app.change(Change::DmUpdated {
         channel:   updated_dm_id,
         recipient: bob.id(),
      });
      assert!(
         user_action(app, "Pin DMs").shown_on(alice) && user_action(app, "Pin DMs").shown_on(bob)
      );

      create_cat(app, alice, "Live", None);
      user_action(app, "Pin DMs").press_row(1, bob);
      channel_action(app, "Pin DMs").press_row(1, gdm);
      assert_eq!(app.dm_list().unwrap().sections[0].channels, [
         created_dm_id,
         updated_dm_id,
         gdm.id()
      ]);

      app.change(Change::ChannelDeleted {
         channel: updated_dm_id,
      });
      assert_eq!(app.dm_list().unwrap().sections[0].channels, [
         created_dm_id,
         updated_dm_id,
         gdm.id()
      ]);
      assert!(
         !user_action(app, "Pin DMs").shown_on(bob)
            && !user_action(app, "Unpin DM").shown_on(bob)
      );
      let move_up = channel_action(app, "Move Pin Up");
      assert!(move_up.shown_on(gdm));
      move_up.press(gdm);
      assert_eq!(app.dm_list().unwrap().sections[0].channels, [
         gdm.id(),
         updated_dm_id,
         created_dm_id
      ]);
      assert!(!channel_action(app, "Move Pin Up").shown_on(gdm));
      channel_action(app, "Move Pin Down").press(gdm);
      assert_eq!(app.dm_list().unwrap().sections[0].channels, [
         created_dm_id,
         updated_dm_id,
         gdm.id()
      ]);
      app.change(Change::DmCreated {
         channel:   updated_dm_id,
         recipient: bob.id(),
      });
      assert!(user_action(app, "Unpin DM").shown_on(bob));

      app.change(Change::ChannelDeleted { channel: gdm.id() });
      assert_eq!(app.dm_list().unwrap().sections[0].channels, [
         created_dm_id,
         updated_dm_id
      ]);
   }
);

scenario!(
   friends_catchall_and_direct_messages_header_fold_everything,
   |app| {
      if matches!(app.host(), Host::Android | Host::Ios) {
         return;
      }
      let (alice, bob) = (app.user(), app.user());
      let dm = app.dm_with(alice);
      let gdm = app.group_dm(&[alice, bob]);
      app.change(Change::SignedIn);

      let layout = app.dm_list().unwrap();
      assert_eq!(layout.sections.len(), 1);
      let friends = &layout.sections[0];
      assert_eq!(friends.id, FRIENDS_ID);
      assert_eq!(friends.name, "Friends");
      assert_eq!(friends.color, None);
      assert_eq!(friends.order, DmSectionOrder::Recent);
      assert_eq!(friends.channels, [dm.id(), gdm.id()]);

      create_cat(app, alice, "Besties", None);
      let cat_id = category_sections(app)[0].id.clone();
      assert_eq!(category_sections(app)[0].channels, [dm.id()]);
      assert_eq!(friends_section(app).channels, [gdm.id()]);

      // Dropping a pinned DM on the catch-all (or the parent header) unpins it.
      move_channel(app, dm.id(), Some(FRIENDS_ID), None, false);
      assert!(category_sections(app)[0].channels.is_empty());
      assert_eq!(friends_section(app).channels, [dm.id(), gdm.id()]);
      move_channel(app, dm.id(), Some(&cat_id), None, false);
      assert_eq!(category_sections(app)[0].channels, [dm.id()]);
      assert_eq!(friends_section(app).channels, [gdm.id()]);
      move_channel(app, dm.id(), Some(FRIENDS_ID), Some(gdm.id()), true);
      assert!(category_sections(app)[0].channels.is_empty());

      // Categories can move before the catch-all, while Friends stays last.
      move_section(app, &cat_id, FRIENDS_ID, false);
      assert_eq!(app.dm_list().unwrap().sections.last().unwrap().id, FRIENDS_ID);
      move_section(app, FRIENDS_ID, &cat_id, false);
      assert_eq!(app.dm_list().unwrap().sections.last().unwrap().id, FRIENDS_ID);

      // The catch-all folds itself and remembers it across restarts.
      app.dm_section(DmSectionEvent::Toggle(FRIENDS_ID.to_owned()));
      assert!(friends_section(app).collapsed);
      app.restart();
      assert!(friends_section(app).collapsed);

      // The Direct Messages header folds all sections and the catch-all.
      app.dm_section(DmSectionEvent::ToggleDmSection);
      let folded = app.dm_list().unwrap();
      assert!(folded.dm_section_collapsible && folded.dm_section_collapsed);
      app.restart();
      assert!(app.dm_list().unwrap().dm_section_collapsed);
      app.turn(false);
      assert!(app.dm_list().is_none());
      app.turn(true);
      assert!(app.dm_list().unwrap().dm_section_collapsed);

      // Right-clicking Friends does nothing.
      app.dm_section(DmSectionEvent::ContextMenu(FRIENDS_ID.to_owned()));
   }
);
