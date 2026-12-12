use sunbird_sdk::prelude::*;

#[plugin(
    id = "secret-notes",
    name = "Secret Notes",
    description = "A plugin to save and view quick notes locally."
)]
pub struct SecretNotes;

#[async_trait]
impl Plugin for SecretNotes {
    async fn start(&mut self, _ctx: &mut Context) -> Result<()> {
        // Plugin logic goes here
        Ok(())
    }
}