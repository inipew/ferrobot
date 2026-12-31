use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use grammers_client::message::Message;

use crate::app::App;
use crate::ctx::Ctx;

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
    /// Called for every message that is not a command, in registration order.
    async fn on_message(&self, _ev: &Event<'_>) -> Result<Flow> {
        Ok(Flow::Continue)
    }
}

pub struct Registry {
    pub plugins: Vec<(Box<dyn Plugin>, Vec<Command>)>,
    index: HashMap<&'static str, (usize, usize)>,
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
        Self { plugins, index }
    }

    pub fn find(&self, name: &str) -> Option<&Command> {
        self.index.get(name).map(|(p, c)| &self.plugins[*p].1[*c])
    }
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
        for n in ["sh", "eval", "sudo", "install", "dl", "ul", "restart", "shutdown", "approve", "block"] {
            assert_eq!(r.find(n).expect(n).access, Access::Owner, "{n}");
        }
        assert_eq!(r.find("ping").unwrap().access, Access::Sudo);
    }
}
