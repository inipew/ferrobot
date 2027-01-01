//! MyXL data kept in Ferrobot's store. One active account at a time, plus saved packages, a
//! pending QRIS bill per number, decoy targets and the purchase confirmations in flight.

use anyhow::{Result, bail};

use super::types::*;
use crate::store::Store;

const ACC: &str = "myxl:acc";
const META: &str = "myxl";
const QRIS: &str = "myxl:qris";
const DECOY: &str = "myxl:decoy";
const INTENT: &str = "myxl:intent";
const RESERVE: &str = "myxl:reserve";

fn saved_ns(msisdn: &str) -> String {
    format!("myxl:saved:{msisdn}")
}

pub struct Db<'a> {
    pub s: &'a Store,
}

impl<'a> Db<'a> {
    pub fn new(s: &'a Store) -> Self {
        Self { s }
    }

    // --- accounts ---

    pub fn list(&self) -> Vec<Account> {
        let mut all: Vec<Account> =
            self.s.keys(ACC).into_iter().filter_map(|k| self.s.get::<Account>(ACC, &k)).collect();
        let active = self.active_msisdn();
        all.sort_by(|a, b| {
            let rank = |m: &str| u8::from(Some(m) != active.as_deref());
            rank(&a.msisdn).cmp(&rank(&b.msisdn)).then(a.created_at.cmp(&b.created_at))
        });
        all
    }

    pub fn active_msisdn(&self) -> Option<String> {
        self.s.get::<String>(META, "active")
    }

    pub fn active(&self) -> Option<Account> {
        self.get(&self.active_msisdn()?)
    }

    /// Looks an account up by number or alias.
    pub fn get(&self, identifier: &str) -> Option<Account> {
        if let Some(acc) = self.s.get::<Account>(ACC, identifier) {
            return Some(acc);
        }
        self.list().into_iter().find(|a| a.alias.eq_ignore_ascii_case(identifier))
    }

    /// Stores an account; the first one, or an authenticated one with no active yet, becomes
    /// active.
    pub fn save(&self, mut acc: Account, make_active: bool) -> Result<()> {
        if acc.msisdn.is_empty() {
            bail!("nomor kosong");
        }
        if acc.created_at == 0 {
            acc.created_at = now();
        }
        let no_active = self.active_msisdn().map(|m| !self.s.has(ACC, &m)).unwrap_or(true);
        self.s.set(ACC, &acc.msisdn, &acc)?;
        if make_active || no_active {
            self.s.set(META, "active", &acc.msisdn)?;
        }
        Ok(())
    }

    pub fn set_active(&self, identifier: &str) -> Result<()> {
        let acc = self.get(identifier).ok_or_else(|| anyhow::anyhow!("akun tidak ditemukan"))?;
        self.s.set(META, "active", &acc.msisdn)
    }

    pub fn set_alias(&self, identifier: &str, alias: &str) -> Result<()> {
        let mut acc = self.get(identifier).ok_or_else(|| anyhow::anyhow!("akun tidak ditemukan"))?;
        acc.alias = alias.into();
        self.s.set(ACC, &acc.msisdn, &acc)
    }

    pub fn delete(&self, identifier: &str) -> Result<bool> {
        let Some(acc) = self.get(identifier) else { return Ok(false) };
        let removed = self.s.remove(ACC, &acc.msisdn)?;
        let _ = self.s.clear(&saved_ns(&acc.msisdn));
        let _ = self.s.remove(QRIS, &acc.msisdn);
        if self.active_msisdn().as_deref() == Some(acc.msisdn.as_str()) {
            match self.list().first() {
                Some(next) => self.s.set(META, "active", &next.msisdn)?,
                None => {
                    self.s.remove(META, "active")?;
                }
            }
        }
        Ok(removed)
    }

    // --- saved packages ---

    pub fn saved(&self, msisdn: &str) -> Vec<SavedPackage> {
        let ns = saved_ns(msisdn);
        self.s.keys(&ns).into_iter().filter_map(|k| self.s.get::<SavedPackage>(&ns, &k)).collect()
    }

    pub fn save_package(&self, pkg: &SavedPackage) -> Result<()> {
        self.s.set(&saved_ns(&pkg.msisdn), &pkg.option_code, pkg)
    }

    pub fn delete_package(&self, msisdn: &str, option_code: &str) -> Result<bool> {
        self.s.remove(&saved_ns(msisdn), option_code)
    }

    // --- pending QRIS ---

    pub fn pending_qris(&self, msisdn: &str) -> Option<PendingQris> {
        self.s.get::<PendingQris>(QRIS, msisdn).filter(|p| p.expires_at > now())
    }

    pub fn save_pending_qris(&self, p: &PendingQris) -> Result<()> {
        self.s.set(QRIS, &p.msisdn, p)
    }

    pub fn delete_pending_qris(&self, msisdn: &str) -> Result<bool> {
        self.s.remove(QRIS, msisdn)
    }

    pub fn prune_qris(&self) -> Result<()> {
        self.s.retain(QRIS, |_, p: PendingQris| p.expires_at > now())
    }

    // --- decoy ---

    pub fn decoy(&self, key: &str) -> Option<DecoyConfig> {
        self.seed_decoys();
        self.s.get::<DecoyConfig>(DECOY, key)
    }

    pub fn save_decoy(&self, key: &str, d: &DecoyConfig) -> Result<()> {
        self.s.set(DECOY, key, d)
    }

    fn seed_decoys(&self) {
        if !self.s.is_empty(DECOY) {
            return;
        }
        let seed = |key: &str, family: &str, variant: &str, order: i64, price: i64| {
            let _ = self.s.set(DECOY, key, &DecoyConfig {
                family_code: family.into(),
                variant_code: variant.into(),
                order_no: order,
                price,
                option_code: String::new(),
                token_confirmation: String::new(),
                last_fetched_at: 0,
            });
        };
        seed("default-balance", "b0a20d74-0c54-4e3b-8f3f-01e7482e50bf", "719d093f-6f8d-46a4-8390-6a0003a172ea", 1, 889750);
        seed("default-qris", "580c1f94-7dc4-416e-96f6-8faf26567516", "b50f954a-696e-46d0-8700-8e4d38521525", 27, 1000);
        seed("default-qris0", "c6f2cd72-8b21-420a-b8d5-e0186afe5be6", "b7cf278e-c989-4760-8a26-0a20c1a47a40", 11, 0);
        seed("prio-balance", "2512b72a-a3cd-4c70-a736-132cf2c1f0c0", "cff298bd-8ec8-4696-b689-12407d36be15", 1, 999000);
        seed("prio-qris", "5dab52d5-6f02-4678-b72f-088396ceb113", "bf84ad5b-87e9-4769-9bd2-2359535c05e4", 1, 2000);
        seed("prio-qris0", "5dab52d5-6f02-4678-b72f-088396ceb113", "bf84ad5b-87e9-4769-9bd2-2359535c05e4", 1, 2000);
    }

    /// The decoy key for an account and payment kind: `prio-*` for priority subscriptions.
    pub fn decoy_key(&self, acc: &Account, kind: &str) -> String {
        let prefix = match acc.subscription_type.to_uppercase().as_str() {
            "PRIORITAS" | "PRIOHYBRID" | "GO" => "prio",
            _ => "default",
        };
        format!("{prefix}-{kind}")
    }

    // --- purchase confirmations in flight ---

    pub fn put_intent(&self, id: &str, intent: &PendingIntent) -> Result<()> {
        self.s.set(INTENT, id, intent)
    }

    pub fn take_intent(&self, id: &str) -> Option<PendingIntent> {
        let intent = self.s.get::<PendingIntent>(INTENT, id)?;
        let _ = self.s.remove(INTENT, id);
        if intent.created_at + 300 < now() { None } else { Some(intent) }
    }

    pub fn prune_intents(&self) -> Result<()> {
        self.s.retain(INTENT, |_, i: PendingIntent| i.created_at + 300 >= now())
    }

    /// Reserves an idempotency key so a double tap cannot buy twice. False if already reserved or
    /// a recent success for the same package exists.
    pub fn reserve_purchase(&self, key: &str, msisdn: &str, option_code: &str) -> Result<bool> {
        if self.s.has(RESERVE, key) {
            return Ok(false);
        }
        let recent = format!("ok:{msisdn}:{option_code}");
        if let Some(t) = self.s.get::<i64>(RESERVE, &recent)
            && t + 30 > now()
        {
            return Ok(false);
        }
        self.s.set(RESERVE, key, &now())?;
        Ok(true)
    }

    pub fn finish_purchase(&self, key: &str, msisdn: &str, option_code: &str, success: bool) -> Result<()> {
        if success {
            self.s.set(RESERVE, &format!("ok:{msisdn}:{option_code}"), &now())?;
        }
        let _ = self.s.remove(RESERVE, key);
        Ok(())
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
