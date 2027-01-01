use crate::plugin::Plugin;

mod admin;
mod afk;
mod ai;
mod antispam;
mod archive;
pub mod autodel;
mod backup;
mod botpm;
mod captcha;
mod clips;
pub mod content;
pub mod core;
pub mod deps;
mod feeds;
pub mod files;
mod filters;
mod globals;
mod greetings;
mod guard;
mod internet;
mod misc;
mod nightmode;
mod notes;
mod ocr;
mod pdf;
mod pictures;
mod pmpermit;
mod profile;
mod reminders;
mod schedule;
pub mod scripts;
mod shell;
mod snips;
mod speedtest;
mod status;
mod stickers;
mod sysinfo;
mod taglog;
mod tts;
pub mod update;
mod warns;
pub mod whisper;
mod ytdlp;

/// Order matters for `on_message`: pmpermit comes first so that it can stop strangers' messages
/// from triggering anything else.
pub fn all() -> Vec<Box<dyn Plugin>> {
    vec![
        Box::new(pmpermit::PmPermit::default()),
        // Before notes, which hides the messages it answers.
        Box::new(afk::Afk::default()),
        // Rules come before everything that would react to a message they remove.
        Box::new(globals::Globals),
        Box::new(antispam::AntiSpam::default()),
        Box::new(guard::Guard::default()),
        // Before greetings, which wait for it.
        Box::new(captcha::Captcha::default()),
        Box::new(greetings::Greetings::default()),
        Box::new(nightmode::NightMode),
        Box::new(taglog::TagLog),
        Box::new(reminders::Reminders),
        Box::new(schedule::Schedule),
        Box::new(profile::Profile),
        Box::new(snips::Snips),
        Box::new(whisper::Whispers),
        Box::new(core::Core),
        Box::new(autodel::AutoDel),
        Box::new(admin::Admin),
        Box::new(warns::Warns),
        Box::new(notes::Notes),
        Box::new(filters::Filters::default()),
        Box::new(stickers::Stickers),
        Box::new(files::Files),
        Box::new(clips::Clips),
        Box::new(pictures::Pictures),
        Box::new(ocr::Ocr),
        Box::new(pdf::Pdf),
        Box::new(tts::Tts),
        Box::new(archive::Archives),
        Box::new(botpm::BotPm),
        Box::new(misc::Misc),
        Box::new(internet::Internet),
        Box::new(ytdlp::YtDlp),
        Box::new(feeds::Feeds::default()),
        Box::new(ai::Ai),
        Box::new(scripts::ScriptPlugin),
        Box::new(shell::Shell),
        Box::new(status::Status),
        Box::new(sysinfo::SysInfo),
        Box::new(speedtest::SpeedTest),
        Box::new(update::Updates::default()),
        Box::new(deps::Deps::default()),
        Box::new(backup::Backup::default()),
    ]
}
