mod app;
mod config;
mod ctx;
mod dispatch;
#[cfg(test)]
mod dispatch_tests;
#[cfg(test)]
mod e2e_tests;
mod imaging;
mod login;
mod plugin;
mod plugins;
mod script;
mod session;
mod store;
#[cfg(test)]
mod testserver;
mod util;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use grammers_client::message::InputMessage;
use grammers_client::update::Update;
use grammers_client::{Client, InvocationError};
use grammers_mtsender::{ConnectionParams, SenderPool, UpdatesConfiguration};
use grammers_session::types::PeerRef;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::app::{App, Control, Me};
use crate::config::Config;
use crate::plugin::Registry;
use crate::script::Scripts;
use crate::session::FileSession;
use crate::store::Store;

const USAGE: &str = "\
ferrobot: userbot Telegram, Rust murni di atas MTProto

  ferrobot [run]    jalankan (login dulu kalau belum)
  ferrobot login    login saja, lalu keluar
  ferrobot logout   akhiri sesi di server Telegram dan hapus file session

  --config <file>   default: config.toml
";

#[derive(PartialEq, Clone, Copy)]
enum Mode {
    Run,
    Login,
    Logout,
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Option<(Mode, PathBuf)>> {
    let (mut mode, mut config) = (Mode::Run, PathBuf::from("config.toml"));
    let mut args = args;
    while let Some(a) = args.next() {
        match a.as_str() {
            "run" => mode = Mode::Run,
            "login" => mode = Mode::Login,
            "logout" => mode = Mode::Logout,
            "--config" => config = args.next().context("--config butuh nama file")?.into(),
            "-h" | "--help" => return Ok(None),
            other => bail!("argumen tidak dikenal: {other}\n\n{USAGE}"),
        }
    }
    Ok(Some((mode, config)))
}

fn main() -> Result<()> {
    let Some((mode, path)) = parse_args(std::env::args().skip(1))? else {
        print!("{USAGE}");
        return Ok(());
    };
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("warn,ferrobot=info,script=info")),
        )
        .with_writer(std::io::stderr)
        .init();
    let config = Config::load(&path)?;
    std::fs::create_dir_all(&config.data_dir)
        .with_context(|| format!("cannot create {}", config.data_dir.display()))?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let outcome = runtime.block_on(run(mode, config));
    runtime.shutdown_timeout(Duration::from_secs(2));
    if let Control::Restart = outcome? {
        return restart();
    }
    Ok(())
}

/// Replaces this process with a fresh copy of the program: same PID, so systemd does not notice.
#[cfg(unix)]
fn restart() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe()?;
    let err = std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec();
    Err(err).context("restart failed")
}

#[cfg(not(unix))]
fn restart() -> Result<()> {
    bail!("restart is not supported on this system")
}

async fn run(mode: Mode, config: Config) -> Result<Control> {
    let session = Arc::new(FileSession::open(config.session_file())?);
    let params = ConnectionParams {
        proxy_url: config.proxy.clone(),
        app_version: env!("CARGO_PKG_VERSION").into(),
        ..Default::default()
    };
    let SenderPool { runner, updates, handle } =
        SenderPool::with_configuration(Arc::clone(&session), config.api_id, params);
    let client = Client::new(handle.clone());
    let pool = tokio::spawn(runner.run());

    let result = connected(mode, config, &client, &session, updates).await;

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
    updates: mpsc::Receiver<grammers_session::updates::UpdatesLike>,
) -> Result<Control> {
    info!("Menghubungi Telegram…");
    let authorized =
        client.is_authorized().await.context("tidak bisa terhubung ke Telegram")?;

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
    }
    let user = client.get_me().await?;
    let me = Me { id: user.id(), name: user.full_name() };
    if user.is_bot() {
        bail!("ini akun bot; userbot butuh akun user biasa");
    }
    if mode == Mode::Login {
        println!("Login sebagai {}.", me.name);
        return Ok(Control::Shutdown);
    }

    let (control, mut commands) = mpsc::channel(1);
    let store = Arc::new(Store::open(config.store_file())?);
    let app = Arc::new(App {
        client: client.clone(),
        session: session.clone(),
        scripts: Scripts::new(config.scripts_dir(), store.clone()),
        store,
        me,
        started: Instant::now(),
        registry: Registry::new(plugins::all()),
        control,
        config,
        users: Default::default(),
    });
    let (n, errors) = app.scripts.reload(|n| app.registry.find(n).is_some())?;
    for e in errors {
        warn!("script {e}");
    }
    info!("Masuk sebagai {}, {n} script dimuat. Coba kirim {}ping", app.me.name, app.config.prefix);
    announce_restart(&app).await;

    // catch_up is off on purpose: commands sent while the bot was down should not run hours later.
    let mut stream = client
        .stream_updates(updates, UpdatesConfiguration { catch_up: false })
        .await
        .map_err(|e| anyhow!("{e}"))?;
    let mut tasks = JoinSet::new();
    let mut flush = tokio::time::interval(Duration::from_secs(30));
    let mut terminate = std::pin::pin!(terminated());

    let outcome = loop {
        tokio::select! {
            _ = &mut terminate => break Control::Shutdown,
            Some(c) = commands.recv() => break c,
            _ = flush.tick() => {
                if let Err(e) = session.flush() {
                    error!("{e}");
                }
            }
            Some(done) = tasks.join_next(), if !tasks.is_empty() => {
                if let Err(e) = done {
                    error!("handler panicked: {e}");
                }
            }
            update = stream.next() => match update {
                Ok(Update::NewMessage(m)) => {
                    tasks.spawn(dispatch::handle(app.clone(), m.into_inner()));
                }
                Ok(_) => {}
                Err(InvocationError::Rpc(e)) if e.code == 401 => {
                    bail!("sesi sudah tidak berlaku ({}). Jalankan `ferrobot login`", e.name)
                }
                Err(InvocationError::Dropped(why)) => bail!("koneksi berhenti: {why}"),
                Err(e) => {
                    warn!("gagal mengambil update, coba lagi: {e}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    };

    info!("Berhenti…");
    let drain = async { while tasks.join_next().await.is_some() {} };
    let _ = tokio::time::timeout(Duration::from_secs(5), drain).await;
    stream.sync_update_state().await.map_err(|e| anyhow!("{e}"))?;
    Ok(outcome)
}

async fn announce_restart(app: &App) {
    let Some((chat, id)) = app.store.get::<(PeerRef, i32)>("core", "restarted_from") else {
        return;
    };
    let done = InputMessage::new().text("✅ Userbot aktif lagi");
    if let Err(e) = app.client.edit_message(chat, id, done).await {
        warn!("cannot edit the restart message: {e}");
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
        assert!(p(&["nope"]).is_err() && p(&["--config"]).is_err());
    }
}
