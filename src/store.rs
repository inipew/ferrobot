//! Small persistent key-value store: namespace -> key -> JSON value.
//!
//! Everything is answered from memory. A thread of its own writes changes to the file shortly
//! after they are made, several at once if they come quickly: waiting for the disk takes long
//! on a phone, and must hold up neither the bot nor other readers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tracing::error;

use crate::util::{lock, write_private};

/// How long changes are collected before they are written.
const COLLECT: Duration = Duration::from_millis(200);

type Data = BTreeMap<String, BTreeMap<String, Value>>;

pub struct Store {
    inner: Arc<Inner>,
    writer: Option<std::thread::JoinHandle<()>>,
}

struct Inner {
    path: PathBuf,
    data: Mutex<Data>,
    state: Mutex<State>,
    wake: Condvar,
    /// One writer at a time, so that an older state never replaces a newer one.
    writing: Mutex<()>,
    /// Entries already reported as unreadable. Some are asked for with every message.
    unreadable: Mutex<BTreeSet<(String, String)>>,
}

#[derive(Default)]
struct State {
    dirty: bool,
    stop: bool,
    /// Why the last attempt to write failed. The next change reports it.
    failed: Option<String>,
}

impl Inner {
    /// A stored value as `T`. One that does not fit counts as missing, but not silently.
    fn read<T: DeserializeOwned>(&self, ns: &str, key: &str, v: &Value) -> Option<T> {
        // Without the error itself, which may quote the value: that can be private.
        let value = T::deserialize(v).ok();
        if value.is_none() && lock(&self.unreadable).insert((ns.into(), key.into())) {
            error!("data {ns}/{key} tidak terbaca sebagai {}", std::any::type_name::<T>());
        }
        value
    }

    fn write(&self) -> Result<()> {
        let _turn = lock(&self.writing);
        if !std::mem::take(&mut lock(&self.state).dirty) {
            return Ok(());
        }
        // Only this holds up others; the slow part comes after.
        let bytes = serde_json::to_vec(&*lock(&self.data))?;
        let done = write_private(&self.path, &bytes);
        let mut state = lock(&self.state);
        state.failed = done.as_ref().err().map(|e| format!("{e:#}"));
        state.dirty |= done.is_err();
        done
    }

    fn work(&self) {
        loop {
            let mut state = lock(&self.state);
            while !state.dirty && !state.stop {
                state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if state.stop {
                return;
            }
            drop(state);
            std::thread::sleep(COLLECT);
            if let Err(e) = self.write() {
                error!("data tidak bisa disimpan: {e:#}");
                // A full disk does not empty itself within milliseconds.
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
}

/// Removes what plugins that no longer exist left behind. MyXL kept account tokens, which would
/// otherwise go out with every backup.
fn drop_obsolete(data: &mut Data) -> bool {
    let before = data.len();
    data.retain(|ns, _| ns != "myxl" && !ns.starts_with("myxl:") && ns != "purge");
    data.len() != before
}

/// The same for the copy that `import` leaves.
fn clean_old_copy(path: &Path) {
    let Ok(bytes) = std::fs::read(path) else { return };
    let Ok(mut data) = serde_json::from_slice::<Data>(&bytes) else { return };
    if drop_obsolete(&mut data)
        && let Err(e) =
            serde_json::to_vec(&data).map_err(Into::into).and_then(|b| write_private(path, &b))
    {
        error!("{}: {e:#}", path.display());
    }
}

impl Store {
    pub fn open(path: PathBuf) -> Result<Self> {
        let mut data = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)
                .with_context(|| format!("{} is damaged", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Data::new(),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        let dropped = drop_obsolete(&mut data);
        clean_old_copy(&path.with_extension("bak"));
        let inner = Arc::new(Inner {
            path,
            data: Mutex::new(data),
            state: Mutex::default(),
            wake: Condvar::new(),
            writing: Mutex::new(()),
            unreadable: Mutex::default(),
        });
        let own = inner.clone();
        let writer = std::thread::Builder::new().name("store".into()).spawn(move || own.work())?;
        let store = Self { inner, writer: Some(writer) };
        if dropped {
            store.changed()?;
            store.flush()?;
        }
        Ok(store)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Data> {
        lock(&self.inner.data)
    }

    /// To be called after a change, without holding the data.
    fn changed(&self) -> Result<()> {
        let mut state = lock(&self.inner.state);
        state.dirty = true;
        self.inner.wake.notify_one();
        match state.failed.take() {
            Some(e) => Err(anyhow!("data tidak bisa disimpan: {e}")),
            None => Ok(()),
        }
    }

    /// Writes what has not been written yet, and waits for it.
    pub fn flush(&self) -> Result<()> {
        self.inner.write()
    }

    pub fn get<T: DeserializeOwned>(&self, ns: &str, key: &str) -> Option<T> {
        self.inner.read(ns, key, self.lock().get(ns)?.get(key)?)
    }

    pub fn set<T: Serialize>(&self, ns: &str, key: &str, value: &T) -> Result<()> {
        let value = serde_json::to_value(value)?;
        {
            let mut d = self.lock();
            match d.get_mut(ns) {
                Some(m) if m.get(key) == Some(&value) => return Ok(()),
                Some(m) => drop(m.insert(key.into(), value)),
                None => drop(d.insert(ns.into(), BTreeMap::from([(key.into(), value)]))),
            }
        }
        self.changed()
    }

    /// Changes a value in one step, starting from its default if it is missing.
    pub fn update<T>(&self, ns: &str, key: &str, change: impl FnOnce(&mut T)) -> Result<()>
    where
        T: Serialize + DeserializeOwned + Default,
    {
        {
            let mut d = self.lock();
            let old = d.get(ns).and_then(|m| m.get(key));
            let mut value = old.and_then(|v| self.inner.read(ns, key, v)).unwrap_or_default();
            change(&mut value);
            let value = serde_json::to_value(value)?;
            d.entry(ns.into()).or_default().insert(key.into(), value);
        }
        self.changed()
    }

    /// Returns whether the key existed.
    pub fn remove(&self, ns: &str, key: &str) -> Result<bool> {
        {
            let mut d = self.lock();
            let Some(m) = d.get_mut(ns) else { return Ok(false) };
            if m.remove(key).is_none() {
                return Ok(false);
            }
            if m.is_empty() {
                d.remove(ns);
            }
        }
        self.changed().map(|()| true)
    }

    pub fn keys(&self, ns: &str) -> Vec<String> {
        self.lock().get(ns).map(|m| m.keys().cloned().collect()).unwrap_or_default()
    }

    pub fn has(&self, ns: &str, key: &str) -> bool {
        self.lock().get(ns).is_some_and(|m| m.contains_key(key))
    }

    pub fn export(&self) -> Value {
        serde_json::json!(*self.lock())
    }

    /// Replaces everything. The previous content is kept next to the file as `store.bak`.
    pub fn import(&self, data: Value) -> Result<()> {
        let mut new: Data = serde_json::from_value(data).context("isi backup tidak valid")?;
        // A backup from back then must not bring it back.
        drop_obsolete(&mut new);
        let old = serde_json::to_vec(&*self.lock())?;
        write_private(&self.inner.path.with_extension("bak"), &old)?;
        *self.lock() = new;
        self.changed()?;
        self.flush()
    }

    /// Removes a whole namespace and returns how many entries it had.
    pub fn clear(&self, ns: &str) -> Result<usize> {
        let n = self.lock().remove(ns).map_or(0, |m| m.len());
        if n > 0 {
            self.changed()?;
        }
        Ok(n)
    }

    /// The first key, in order, that `f` picks. Unlike with `keys`, nothing is copied.
    pub fn find(&self, ns: &str, f: impl Fn(&str) -> bool) -> Option<String> {
        self.lock().get(ns)?.keys().find(|k| f(k)).cloned()
    }

    pub fn is_empty(&self, ns: &str) -> bool {
        !self.lock().contains_key(ns)
    }

    /// The next free number, as a key for a namespace whose entries the user picks by number.
    pub fn number(&self, ns: &str) -> Result<String> {
        let mut n = 0u32;
        self.update("counter", ns, |last: &mut u32| {
            *last += 1;
            n = *last;
        })?;
        Ok(n.to_string())
    }

    /// Entries of such a namespace, by number. As text, 10 would come before 2.
    pub fn numbered<T: DeserializeOwned>(&self, ns: &str) -> Vec<(String, T)> {
        let d = self.lock();
        let read = |(k, v): (&String, &Value)| Some((k.clone(), self.inner.read(ns, k, v)?));
        let mut all: Vec<_> = d.get(ns).into_iter().flatten().filter_map(read).collect();
        drop(d);
        all.sort_by_key(|(k, _)| k.parse().unwrap_or(u32::MAX));
        all
    }

    /// Removes the entries that `keep` does not want, and those that cannot be read.
    pub fn retain<T: DeserializeOwned>(
        &self,
        ns: &str,
        keep: impl Fn(&str, T) -> bool,
    ) -> Result<()> {
        {
            let mut d = self.lock();
            let Some(m) = d.get_mut(ns) else { return Ok(()) };
            let before = m.len();
            m.retain(|k, v| self.inner.read(ns, k, v).is_some_and(|v| keep(k, v)));
            if m.len() == before {
                return Ok(());
            }
            if m.is_empty() {
                d.remove(ns);
            }
        }
        self.changed()
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        lock(&self.inner.state).stop = true;
        self.inner.wake.notify_one();
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        }
        if let Err(e) = self.flush() {
            error!("data tidak bisa disimpan: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_cleaning() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path().join("s.json")).unwrap();
        for _ in 0..11 {
            let n = s.number("x").unwrap();
            s.set("x", &n, &n).unwrap();
        }
        let keys: Vec<_> = s.numbered::<String>("x").into_iter().map(|(k, _)| k).collect();
        assert_eq!((keys[1].as_str(), keys[10].as_str()), ("2", "11"));
        assert_eq!(s.find("x", |k| k.len() == 2).as_deref(), Some("10"));
        s.retain("x", |_, v: String| v == "3").unwrap();
        assert_eq!(s.keys("x"), ["3"]);
        s.retain("x", |_, _: String| false).unwrap();
        assert!(s.is_empty("x"));
    }

    /// Also from an old backup, and from the copy that restoring one leaves.
    #[test]
    fn tokens_of_removed_plugins_go_away() {
        let dir = tempfile::tempdir().unwrap();
        let (p, bak) = (dir.path().join("s.json"), dir.path().join("s.bak"));
        let old = r#"{"myxl":{"active":"62"},"myxl:acc":{"62":"TOKEN"},"purge":{"a":1},
            "notes":{"myxl":"TETAP"}}"#;
        std::fs::write(&p, old).unwrap();
        std::fs::write(&bak, old).unwrap();
        let s = Store::open(p.clone()).unwrap();
        for file in [&p, &bak] {
            let now = std::fs::read_to_string(file).unwrap();
            assert!(!now.contains("TOKEN") && now.contains("TETAP"), "{now}");
        }
        s.import(serde_json::from_str(old).unwrap()).unwrap();
        assert!(!s.has("myxl:acc", "62") && !s.has("purge", "a") && s.has("notes", "myxl"));
        assert!(!std::fs::read_to_string(&p).unwrap().contains("TOKEN"));
    }

    #[test]
    fn unreadable_entries_are_noticed_once() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path().join("s.json")).unwrap();
        s.set("a", "n", &"teks").unwrap();
        assert_eq!((s.get::<u32>("a", "n"), s.get::<u32>("a", "n")), (None, None));
        assert_eq!(s.get::<u32>("a", "tidak ada"), None);
        let noticed = lock(&s.inner.unreadable).clone();
        assert_eq!(noticed, BTreeSet::from([("a".into(), "n".into())]));
        assert_eq!(s.get::<String>("a", "n").as_deref(), Some("teks"));
    }

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.json");
        let s = Store::open(p.clone()).unwrap();
        s.set("notes:1", "hai", &"halo").unwrap();
        s.set("notes:1", "b", &3).unwrap();
        drop(s);
        let s = Store::open(p.clone()).unwrap();
        assert_eq!(s.get::<String>("notes:1", "hai").as_deref(), Some("halo"));
        assert_eq!(s.keys("notes:1"), ["b", "hai"]);
        assert!(s.remove("notes:1", "b").unwrap());
        assert!(!s.remove("notes:1", "b").unwrap());
        assert!(!s.has("notes:1", "b"));

        let backup = s.export();
        assert_eq!(s.clear("notes:1").unwrap(), 1);
        assert!(s.import(serde_json::json!([1])).is_err());
        s.import(backup).unwrap();
        assert!(s.has("notes:1", "hai"));
    }

    #[test]
    fn changes_reach_the_file_soon_and_failures_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub/s.json");
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let s = Store::open(p.clone()).unwrap();
        for i in 0..100 {
            s.set("a", "n", &i).unwrap();
        }
        let saved = || std::fs::read_to_string(&p).is_ok_and(|t| t.contains("99"));
        for _ in 0..100 {
            if saved() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(saved());
        std::fs::remove_dir_all(dir.path().join("sub")).unwrap();
        s.set("a", "n", &1).unwrap();
        assert!(s.flush().is_err());
        assert!(s.set("a", "n", &2).is_err(), "the owner hears about it");
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        s.flush().unwrap();
        assert_eq!(s.get::<i32>("a", "n"), Some(2));
    }
}
