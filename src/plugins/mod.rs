use crate::plugin::Plugin;

mod admin;
mod afk;
mod backup;
mod content;
pub mod core;
mod files;
mod filters;
mod misc;
mod warns;
mod notes;
mod pmpermit;
pub mod scripts;
mod shell;
mod stickers;

/// Order matters for `on_message`: pmpermit comes first so that it can stop strangers' messages
/// from triggering anything else.
pub fn all() -> Vec<Box<dyn Plugin>> {
    vec![
        Box::new(pmpermit::PmPermit::default()),
        // Before notes, which hides the messages it answers.
        Box::new(afk::Afk::default()),
        Box::new(core::Core),
        Box::new(admin::Admin),
        Box::new(warns::Warns),
        Box::new(notes::Notes),
        Box::new(filters::Filters::default()),
        Box::new(stickers::Stickers),
        Box::new(files::Files),
        Box::new(misc::Misc),
        Box::new(scripts::ScriptPlugin),
        Box::new(shell::Shell),
        Box::new(backup::Backup),
    ]
}
