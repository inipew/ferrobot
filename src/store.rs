//! Small persistent key-value store: namespace -> key -> JSON value.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::util::write_private;

type Data = BTreeMap<String, BTreeMap<String, Value>>;

pub struct Store {
    path: PathBuf,
    data: Mutex<Data>,
}

impl Store {
    pub fn open(path: PathBuf) -> Result<Self> {
        let data = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)
                .with_context(|| format!("{} is damaged", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Data::new(),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        Ok(Self { path, data: Mutex::new(data) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Data> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get<T: DeserializeOwned>(&self, ns: &str, key: &str) -> Option<T> {
        let v = self.lock().get(ns)?.get(key)?.clone();
        serde_json::from_value(v).ok()
    }

    pub fn set<T: Serialize>(&self, ns: &str, key: &str, value: &T) -> Result<()> {
        let value = serde_json::to_value(value)?;
        let mut d = self.lock();
        d.entry(ns.into()).or_default().insert(key.into(), value);
        self.save(&d)
    }

    /// Changes a value in one step, starting from its default if it is missing.
    pub fn update<T>(&self, ns: &str, key: &str, change: impl FnOnce(&mut T)) -> Result<()>
    where
        T: Serialize + DeserializeOwned + Default,
    {
        let mut d = self.lock();
        let slot = d.entry(ns.into()).or_default().entry(key.into()).or_default();
        let mut value: T = serde_json::from_value(slot.take()).unwrap_or_default();
        change(&mut value);
        *slot = serde_json::to_value(value)?;
        self.save(&d)
    }

    /// Returns whether the key existed.
    pub fn remove(&self, ns: &str, key: &str) -> Result<bool> {
        let mut d = self.lock();
        let Some(m) = d.get_mut(ns) else { return Ok(false) };
        let had = m.remove(key).is_some();
        if m.is_empty() {
            d.remove(ns);
        }
        if had {
            self.save(&d)?;
        }
        Ok(had)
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
        let new: Data = serde_json::from_value(data).context("isi backup tidak valid")?;
        let mut d = self.lock();
        write_private(&self.path.with_extension("bak"), &serde_json::to_vec_pretty(&*d)?)?;
        self.save(&new)?;
        *d = new;
        Ok(())
    }

    /// Removes a whole namespace and returns how many entries it had.
    pub fn clear(&self, ns: &str) -> Result<usize> {
        let mut d = self.lock();
        let n = d.remove(ns).map_or(0, |m| m.len());
        if n > 0 {
            self.save(&d)?;
        }
        Ok(n)
    }

    fn save(&self, d: &Data) -> Result<()> {
        write_private(&self.path, &serde_json::to_vec_pretty(d)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.json");
        let s = Store::open(p.clone()).unwrap();
        s.set("notes:1", "hai", &"halo").unwrap();
        s.set("notes:1", "b", &3).unwrap();
        let s = Store::open(p).unwrap();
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
}
