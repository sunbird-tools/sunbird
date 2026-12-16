use phoenix_runtime::Decoration;
use plugin_harness::{
   App,
   User,
   scenario,
};

fn crowns(app: &App, user: User) -> usize {
   app.decorations(Decoration::MemberName, user.id()).len()
}

scenario!(crowns_the_owner_of_a_large_server, |app| {
   let owner = app.user();
   let server = app.server().owned_by(owner).large();
   server.member(owner);
   let _channel = server.channel().open();

   assert_eq!(crowns(app, owner), 1);
});

scenario!(leaves_everyone_else_alone, |app| {
   let (owner, other) = (app.user(), app.user());
   let server = app.server().owned_by(owner).large();
   server.member(owner);
   server.member(other);
   let _channel = server.channel().open();

   assert_eq!(crowns(app, other), 0);
});

scenario!(leaves_the_crown_to_discord_in_a_small_server, |app| {
   let owner = app.user();
   let server = app.server().owned_by(owner);
   server.member(owner);
   let _channel = server.channel().open();

   assert_eq!(crowns(app, owner), 0);
});

scenario!(crowns_the_owner_only_in_their_own_server, |app| {
   let owner = app.user();
   let theirs = app.server().owned_by(owner).large();
   theirs.member(owner);
   let other = app.server().large();
   other.member(owner);
   let _channel = other.channel().open();

   assert_eq!(crowns(app, owner), 0);
});
