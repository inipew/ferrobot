mod app;
mod assistant;
mod botchat;
mod config;
mod ctx;
mod dispatch;
#[cfg(test)]
mod dispatch_tests;
mod draw;
#[cfg(test)]
mod e2e_tests;
mod github;
mod groups;
mod imaging;
#[cfg(unix)]
mod install;
mod limits;
mod link;
mod login;
mod logs;
mod plugin;
mod plugins;
mod process;
mod script;
mod session;
mod setup;
mod store;
mod tasks;
#[cfg(test)]
mod testserver;
mod ui;
mod update;
mod util;
mod web;
mod when;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use grammers_client::Client;
use grammers_client::message::InputMessage;
use grammers_mtsender::{ConnectionParams, SenderPool};
use grammers_session::types::PeerRef;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tracing::{error, info, warn};

use crate::app::{App, Control, Me};
use crate::config::Config;
use crate::session::FileSession;

const USAGE: &str = "\
ferrobot: userbot Telegram, Rust murni di atas MTProto

  ferrobot [run]    jalankan (login dulu kalau belum)
  ferrobot login    login saja, lalu keluar
  ferrobot logout   akhiri sesi di server Telegram dan hapus file session

  sudo ferrobot install     pasang ke sistem: menyala sendiri saat boot (Linux dengan systemd).
                            Jalankan lagi untuk mengganti versinya
  sudo ferrobot uninstall   hapus dari sistem; login dan data tetap ada

  --config <file>   bawaan: config.toml
  --version         versi program
";

#[derive(PartialEq, Clone, Copy)]
enum Mode {
    Run,
    Login,
    Logout,
    Install,
    Uninstall,
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Option<(Mode, PathBuf)>> {
    let (mut mode, mut config) = (Mode::Run, PathBuf::from("config.toml"));
    let mut args = args;
    while let Some(a) = args.next() {
        match a.as_str() {
            "run" => mode = Mode::Run,
            "login" => mode = Mode::Login,
            "logout" => mode = Mode::Logout,
            "install" => mode = Mode::Install,
            "uninstall" => mode = Mode::Uninstall,
            "--config" => config = args.next().context("--config butuh nama file")?.into(),
            "-h" | "--help" => return Ok(None),
            other => bail!("argumen tidak dikenal: {other}\n\n{USAGE}"),
        }
    }
    Ok(Some((mode, config)))
}

fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("ferrobot {}", update::VERSION);
        return Ok(());
    }
    let Some((mode, path)) = parse_args(std::env::args().skip(1))? else {
        print!("{USAGE}");
        return Ok(());
    };
    logs::init();
    // Remembers where the program is before anything can move it.
    let _ = update::exe();
    match mode {
        Mode::Run => update::begin(),
        #[cfg(unix)]
        Mode::Install => {
            let login = || start(Mode::Login, std::path::Path::new("config.toml")).map(drop);
            return install::install(&path, login);
        }
        #[cfg(unix)]
        Mode::Uninstall => return install::uninstall(),
        #[cfg(not(unix))]
        Mode::Install | Mode::Uninstall => bail!("hanya untuk Linux dengan systemd"),
        Mode::Login | Mode::Logout => {}
    }
    let outcome = std::panic::catch_unwind(|| start(mode, &path))
        .unwrap_or_else(|_| Err(anyhow!("program berhenti karena kesalahan internal")));
    match outcome {
        Ok(Control::Restart) => {
            std::thread::sleep(link::PAUSE);
            update::restart()
        }
        Ok(Control::Shutdown) => Ok(()),
        Err(e) => {
            // Does not return if this is a new version and the old one takes over.
            update::go_back(&e);
            Err(e)
        }
    }
}

fn start(mode: Mode, path: &std::path::Path) -> Result<Control> {
    if matches!(mode, Mode::Run | Mode::Login) {
        let c = setup::read(path)?;
        if c.new {
            util::write_private(path, c.text.as_bytes())?;
            println!("Disimpan di {}.", path.display());
        }
    }
    let config = Config::load(path)?;
    std::fs::create_dir_all(&config.data_dir)
        .with_context(|| format!("cannot create {}", config.data_dir.display()))?;
    plugins::files::sweep(&config);
    // SAFETY: the only other thread by now is the one of `update::begin`, which sleeps.
    unsafe { plugins::deps::add_to_path(&config.data_dir) };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        // Debug builds of the larger commands come close to the default of 2 MiB.
        .thread_stack_size(4 * 1024 * 1024)
        .enable_all()
        .build()?;
    let outcome = runtime.block_on(run(mode, config));
    runtime.shutdown_timeout(Duration::from_secs(2));
    outcome
}

fn connection(config: &Config) -> ConnectionParams {
    ConnectionParams {
        proxy_url: config.proxy.clone(),
        retry_policy: Box::new(limits::Noticing::default()),
        updates_channel_capacity: link::CAPACITY,
        app_version: env!("CARGO_PKG_VERSION").into(),
        ..Default::default()
    }
}

async fn run(mode: Mode, config: Config) -> Result<Control> {
    let session = Arc::new(FileSession::open(config.session_file())?);
    let params = connection(&config);
    let SenderPool { runner, updates, handle } =
        SenderPool::with_configuration(Arc::clone(&session), config.api_id, params);
    let client = Client::new(handle.clone());
    let pool = tokio::spawn(runner.run());

    let source = link::Source {
        client: client.clone(),
        handle: handle.thin.clone(),
        session: session.clone(),
        updates,
    };
    let result = connected(mode, config, &client, &session, source).await;

    handle.quit();
    let _ = pool.await;
    // After logout the file is gone on purpose; do not write it back.
    if !(mode == Mode::Logout && result.is_ok()) {
        session.flush()?;
    }
    result
}

async fn connected(
    mode: Mode,
    config: Config,
    client: &Client,
    session: &Arc<FileSession>,
    source: link::Source,
) -> Result<Control> {
    const OFFLINE: &str = "tidak bisa terhubung ke Telegram";
    info!("Menghubungi Telegram…");
    let authorized = match mode {
        // The network may come up later than the bot, as when a phone starts.
        Mode::Run => link::patiently(OFFLINE, || client.is_authorized()).await,
        _ => client.is_authorized().await,
    };
    let authorized = authorized.context(OFFLINE)?;

    if mode == Mode::Logout {
        if authorized {
            client.sign_out().await?;
        }
        match std::fs::remove_file(config.session_file()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        println!("Sudah logout.");
        return Ok(Control::Shutdown);
    }
    if !authorized {
        login::interactive(client, &config).await?;
        session.flush()?;
        #[cfg(unix)]
        if mode == Mode::Run
            && let Some(hint) = install::hint()
        {
            println!("\n{hint}\n");
        }
    }
    let user = link::patiently(OFFLINE, || client.get_me()).await?;
    let peer = user
        .to_ref()
        .await
        .map_err(|e| anyhow!("{e}"))?
        .unwrap_or_else(|| user.id().to_ambient_ref());
    let premium =
        matches!(&user.raw, grammers_client::tl::enums::User::User(u) if u.premium).into();
    let me = Me { id: user.id(), name: user.full_name(), peer, premium };
    if user.is_bot() {
        bail!("ini akun bot; userbot butuh akun pengguna biasa");
    }
    if mode == Mode::Login {
        println!("Login sebagai {}.", me.name);
        return Ok(Control::Shutdown);
    }

    let (control, mut commands) = mpsc::channel(1);
    let app = Arc::new(App::new(client.clone(), session.clone(), config, me, control)?);
    let (n, errors) = app.scripts.reload(|n| app.is_reserved(n))?;
    for e in errors {
        warn!("skrip {e}");
    }
    info!("Masuk sebagai {}, {n} skrip dimuat. Coba kirim {}ping", app.me.name, app.config.prefix);
    // A new version has to run for a while first.
    let prove = tokio::time::sleep(if update::on_trial() { update::PROVE } else { Duration::ZERO });
    let mut prove = std::pin::pin!(prove);
    let mut proven = false;
    if let Some(token) = app.config.bot_token.clone() {
        // In the background: the userbot works without it.
        let app = app.clone();
        tokio::spawn(async move {
            let mut wait = 5;
            loop {
                let params = connection(&app.config);
                let Err(e) = assistant::start(app.clone(), &token, params).await else { return };
                let network = e.downcast_ref().is_some_and(link::is_network);
                let again = if network { ", dicoba lagi" } else { "" };
                warn!("bot asisten tidak aktif{again}, tombol ditampilkan sebagai teks: {e:#}");
                if !network {
                    return;
                }
                tokio::time::sleep(Duration::from_secs(wait)).await;
                wait = (wait * 2).min(300);
            }
        });
    }

    let weak = Arc::downgrade(&app);
    let mut updates =
        link::listen(source, move || weak.upgrade().is_some_and(|a| !a.tasks.list().is_empty()));
    let mut tasks = JoinSet::new();
    let mut flush = tokio::time::interval(Duration::from_secs(30));
    let ticker = tokio::spawn({
        let app = app.clone();
        async move {
            let mut every = tokio::time::interval(Duration::from_secs(5));
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let timer = dispatch::Timer::new(&app);
            loop {
                every.tick().await;
                timer.round(&app);
            }
        }
    });
    let mut terminate = std::pin::pin!(terminated());

    let outcome: Result<Control> = loop {
        tokio::select! {
            _ = &mut terminate => break Ok(Control::Shutdown),
            _ = &mut prove, if !proven => {
                proven = true;
                let app = app.clone();
                tasks.spawn(async move { announce_restart(&app).await });
            }
            Some(c) = commands.recv() => break Ok(c),
            _ = flush.tick() => {
                let session = session.clone();
                // Off this loop, which feeds everything else.
                tokio::task::spawn_blocking(move || {
                    if let Err(e) = session.flush_due() {
                        error!("{e}");
                    }
                });
            }
            Some(done) = tasks.join_next(), if !tasks.is_empty() => {
                if let Err(e) = done {
                    error!("handler panicked: {e}");
                }
            }
            update = updates.recv() => match update {
                Some(Ok(u)) => {
                    tasks.spawn(dispatch::on_update(app.clone(), u));
                }
                Some(Err(e)) => break Err(e),
                None => break Err(anyhow!("penerima update berhenti")),
            },
        }
    };

    info!("Berhenti…");
    ticker.abort();
    let drain = async { while tasks.join_next().await.is_some() {} };
    let _ = tokio::time::timeout(Duration::from_secs(5), drain).await;
    if let Some(bot) = app.assistant.get() {
        bot.stop();
    }
    // Explicitly, and after an error too: a task that is still ending could keep the store from
    // being dropped.
    app.store.flush()?;
    outcome
}

/// Says that the bot is back, where it was told to restart.
async fn announce_restart(app: &App) {
    let update = plugins::update::outcome(app).unwrap_or_else(|e| {
        warn!("{e:#}");
        None
    });
    let from = app.store.get::<(PeerRef, i32)>("core", "restarted_from");
    let text = update.clone().unwrap_or("✅ Userbot aktif lagi".into());
    let told = match from {
        Some((chat, id)) => {
            let done = InputMessage::new().html(&text);
            app.client.edit_message(chat, id, done).await.map_err(Into::into)
        }
        // An update started with a button has no message to edit.
        None if update.is_some() => app.notify(&ui::View::html(&text)).await,
        None => return,
    };
    if let Err(e) = told {
        warn!("cannot announce the restart: {e:#}");
    }
    if let Err(e) = app.store.remove("core", "restarted_from") {
        warn!("{e:#}");
    }
}

async fn terminated() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let p = |a: &[&str]| parse_args(a.iter().map(|s| s.to_string()));
        assert!(matches!(p(&[]).unwrap(), Some((Mode::Run, _))));
        let (m, c) = p(&["login", "--config", "x.toml"]).unwrap().unwrap();
        assert!(m == Mode::Login && c == *"x.toml");
        assert!(p(&["--help"]).unwrap().is_none());
        assert!(matches!(p(&["install"]).unwrap(), Some((Mode::Install, _))));
        assert!(p(&["nope"]).is_err() && p(&["--config"]).is_err());
    }
}
