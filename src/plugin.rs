use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use grammers_client::message::Message;
use grammers_session::types::PeerId;

use crate::app::App;
use crate::ctx::Ctx;
use crate::ui::{CLOSE, View};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    /// Only messages written by the logged-in account.
    Owner,
    /// Also accounts added with `.sudo add`.
    Sudo,
}

pub struct Command {
    pub names: &'static [&'static str],
    pub usage: &'static str,
    pub help: &'static str,
    pub access: Access,
    pub run: for<'a> fn(&'a Ctx) -> BoxFuture<'a, Result<()>>,
}

/// What pressing a button leads to.
pub enum Answer {
    /// Replaces the message.
    View(View),
    /// A short notice at the top of the screen.
    Toast(String),
    /// A window that only the person who pressed sees, up to 200 characters.
    Alert(String),
}

/// A pressed button. By the owner, except for `public_actions`.
pub struct Press {
    pub app: Arc<App>,
    pub arg: String,
    pub from: PeerId,
    pub username: Option<String>,
}

impl Press {
    /// Splits the `arg/<page>` of a pager.
    pub fn page(&self) -> (&str, usize) {
        match self.arg.rsplit_once('/') {
            Some((a, n)) => n.parse().map_or((&self.arg, 0), |n| (a, n)),
            None => (&self.arg, 0),
        }
    }
}

pub type ActionFn = for<'a> fn(&'a Press) -> BoxFuture<'a, Result<Answer>>;

/// `action!("route", handler)` for buttons made with `Button::call(_, "route", _)`
#[macro_export]
macro_rules! action {
    ($route:literal, $handler:path) => {
        ($route, |press| Box::pin($handler(press)))
    };
}

/// `cmd!(Owner, ["name", "alias"], "<arguments>", "help text", handler)`
#[macro_export]
macro_rules! cmd {
    ($access:ident, [$($name:literal),+], $usage:literal, $help:literal, $handler:path) => {
        $crate::plugin::Command {
            names: &[$($name),+],
            usage: $usage,
            help: $help,
            access: $crate::plugin::Access::$access,
            run: |ctx| Box::pin($handler(ctx)),
        }
    };
}

#[derive(PartialEq, Eq, Debug)]
pub enum Flow {
    Continue,
    /// The message is dealt with; later plugins do not see it.
    Stop,
}

/// A message that is not a command.
pub struct Event<'a> {
    pub app: &'a Arc<App>,
    pub msg: &'a Message,
    pub mine: bool,
}

#[async_trait]
pub trait Plugin: Send + Sync {
    fn name(&self) -> &'static str;
    fn commands(&self) -> Vec<Command>;
    /// Routes of the plugin's buttons, see [`action!`].
    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![]
    }
    /// Like `actions`, but anyone may press these. The handler has to check `Press::from`.
    fn public_actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![]
    }
    /// Called when someone's message was edited and is not a command of the owner.
    async fn on_edit(&self, _ev: &Event<'_>) -> Result<()> {
        Ok(())
    }
    /// Called about every 5 seconds.
    async fn on_tick(&self, _app: &Arc<App>) -> Result<()> {
        Ok(())
    }
    /// Called for every message that is not a command, in registration order.
    async fn on_message(&self, _ev: &Event<'_>) -> Result<Flow> {
        Ok(Flow::Continue)
    }
}

pub struct Registry {
    pub plugins: Vec<(Box<dyn Plugin>, Vec<Command>)>,
    index: HashMap<&'static str, (usize, usize)>,
    /// With whether everyone may use it.
    actions: HashMap<&'static str, (ActionFn, bool)>,
}

impl Registry {
    /// Panics on duplicate names: that is a bug in the plugin list, caught by a test.
    pub fn new(plugins: Vec<Box<dyn Plugin>>) -> Self {
        let plugins: Vec<_> = plugins
            .into_iter()
            .map(|p| {
                let c = p.commands();
                (p, c)
            })
            .collect();
        let mut index = HashMap::new();
        for (pi, (_, cmds)) in plugins.iter().enumerate() {
            for (ci, c) in cmds.iter().enumerate() {
                for n in c.names {
                    assert!(index.insert(*n, (pi, ci)).is_none(), "duplicate command {n}");
                }
            }
        }
        let mut actions = HashMap::new();
        for (p, _) in &plugins {
            let own = p.actions().into_iter().map(|a| (a, false));
            for ((name, run), public) in
                own.chain(p.public_actions().into_iter().map(|a| (a, true)))
            {
                let new = name != CLOSE && actions.insert(name, (run, public)).is_none();
                assert!(new, "duplicate route {name}");
            }
        }
        Self { plugins, index, actions }
    }

    pub fn find(&self, name: &str) -> Option<&Command> {
        self.index.get(name).map(|(p, c)| &self.plugins[*p].1[*c])
    }

    pub fn action(&self, route: &str) -> Option<(ActionFn, bool)> {
        self.actions.get(route).copied()
    }

    /// The command name closest to a mistyped one.
    pub fn similar(&self, name: &str) -> Option<&'static str> {
        let limit = if name.chars().count() < 4 { 1 } else { 2 };
        // The name breaks ties: a HashMap has no order of its own.
        self.index
            .keys()
            .map(|n| (distance(name, n), *n))
            .filter(|(d, _)| *d <= limit)
            .min()
            .map(|(_, n)| n)
    }
}

/// Edit distance: how many letters to add, remove, change or swap.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<_>, Vec<_>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            d[i][j] = if i == 0 || j == 0 {
                i + j
            } else {
                let change = d[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
                let mut best = change.min(d[i - 1][j] + 1).min(d[i][j - 1] + 1);
                if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                    best = best.min(d[i - 2][j - 2] + 1);
                }
                best
            };
        }
    }
    d[a.len()][b.len()]
}

/// Splits `.name args` into a lowercase name and the trimmed arguments.
pub fn parse_command(text: &str, prefix: char) -> Option<(String, &str)> {
    let body = text.strip_prefix(prefix)?;
    let end = body.find(char::is_whitespace).unwrap_or(body.len());
    let (name, args) = body.split_at(end);
    let valid = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then(|| (name.to_ascii_lowercase(), args.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(parse_command(".Ping", '.'), Some(("ping".into(), "")));
        assert_eq!(parse_command(".sh  ls -l\npwd ", '.'), Some(("sh".into(), "ls -l\npwd")));
        assert_eq!(parse_command(".save\nx", '.'), Some(("save".into(), "x")));
        for t in ["...", ". ping", "ping", "", ".", "/ping", ".a.b"] {
            assert_eq!(parse_command(t, '.'), None, "{t}");
        }
    }

    #[test]
    fn registry_has_no_duplicates_and_keeps_dangerous_commands_private() {
        let r = Registry::new(crate::plugins::all());
        for n in [
            "sh",
            "eval",
            "sudo",
            "install",
            "dl",
            "ul",
            "restart",
            "shutdown",
            "approve",
            "block",
            "alias",
            "backup",
            "restore",
            "logs",
            "cancel",
            "ls",
            "zombies",
            "gban",
            "guard",
            "fsub",
            "paste",
            "web",
            "yt",
            "song",
            "ytcookies",
            "ai",
            "rss",
            "botpm",
            "botcmd",
            "share",
            "unshare",
            "zip",
            "unzip",
            "ocr",
            "status",
            "captcha",
            "paket",
            "pdf",
            "tts",
            "update",
            "deps",
        ] {
            assert_eq!(r.find(n).expect(n).access, Access::Owner, "{n}");
        }
        assert_eq!(r.find("ping").unwrap().access, Access::Sudo);
        assert_eq!(r.similar("pnig"), Some("ping"));
        assert_eq!(r.similar("unbn"), Some("unban"));
        assert_eq!(r.similar("zzzzzz"), None);
    }
}
