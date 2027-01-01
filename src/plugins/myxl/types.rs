//! The data the MyXL plugin stores and the shapes its API returns.

use serde::{Deserialize, Serialize};

/// A logged-in MyXL number. The tokens are full access to the account, so the file that holds
/// them is treated like the session (see `files::is_secret`).
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Account {
    pub msisdn: String,
    #[serde(default)]
    pub alias: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub id_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub subscriber_id: String,
    #[serde(default)]
    pub subscription_type: String,
    /// Unix seconds; 0 means unknown.
    #[serde(default)]
    pub token_expires_at: i64,
    #[serde(default)]
    pub created_at: i64,
}

impl Account {
    pub fn authenticated(&self) -> bool {
        !self.id_token.is_empty() || !self.refresh_token.is_empty()
    }
}

/// The credentials CIAM hands back on login or refresh.
#[derive(Deserialize, Default)]
pub struct Tokens {
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub id_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub expires_in: i64,
}

/// The decrypted envelope every Engsel call returns.
#[derive(Deserialize)]
pub struct ApiResponse {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub data: serde_json::Value,
}

impl ApiResponse {
    pub fn is_success(&self) -> bool {
        matches!(self.status.to_uppercase().as_str(), "SUCCESS" | "OK" | "00" | "200")
    }

    pub fn is_unauthorized(&self) -> bool {
        let s = self.status.to_uppercase();
        let m = self.message.to_lowercase();
        if s == "401"
            || s == "REQUEST_MISSING_BEARER"
            || s.contains("UNAUTHORIZED")
            || s.contains("INVALID_TOKEN")
            || s.contains("EXPIRED_TOKEN")
        {
            return true;
        }
        ["unauthorized", "token expired", "expired token", "invalid token", "invalid_token",
         "invalid_grant", "session not active"]
            .iter()
            .any(|needle| m.contains(needle))
    }
}

/// The request and response envelope: Base64 ciphertext and the millisecond time its IV derives
/// from.
#[derive(Serialize, Deserialize)]
pub struct EncryptedBody {
    pub xdata: String,
    pub xtime: i64,
}

#[derive(Deserialize, Default)]
pub struct BalanceData {
    #[serde(default)]
    pub remaining: f64,
    #[serde(default)]
    pub expired_at: f64,
}

#[derive(Deserialize, Default)]
pub struct QuotaDetails {
    #[serde(default)]
    pub quotas: Vec<QuotaInfo>,
}

#[derive(Deserialize, Default)]
pub struct QuotaInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub expired_at: f64,
    #[serde(default)]
    pub benefits: Vec<BenefitInfo>,
}

#[derive(Deserialize, Default)]
pub struct BenefitInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub data_type: String,
    #[serde(default)]
    pub remaining: f64,
    #[serde(default)]
    pub total: f64,
}

#[derive(Deserialize, Default)]
pub struct PackageFamily {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub package_family_code: String,
}

#[derive(Deserialize, Default, Clone)]
pub struct PackageOption {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub package_option_code: String,
    #[serde(default)]
    pub price: f64,
}

#[derive(Deserialize, Default)]
pub struct PackageVariant {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub package_variant_code: String,
    #[serde(default)]
    pub package_options: Vec<PackageOption>,
}

#[derive(Deserialize, Default)]
pub struct PackageList {
    #[serde(default)]
    pub package_family: PackageFamily,
    #[serde(default)]
    pub package_variants: Vec<PackageVariant>,
}

#[derive(Deserialize, Default)]
pub struct PackageDetails {
    #[serde(default)]
    pub package_family: PackageFamily,
    #[serde(default)]
    pub package_option: Option<PackageOption>,
    #[serde(default)]
    pub token_confirmation: String,
}

#[derive(Deserialize, Default)]
pub struct PaymentMethodsOption {
    #[serde(default)]
    pub token_payment: String,
    #[serde(default)]
    pub payment_for: String,
    #[serde(default)]
    pub timestamp: f64,
}

/// One line item in a settlement.
#[derive(Serialize, Clone, Default)]
pub struct PurchaseItem {
    pub item_code: String,
    pub item_price: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub item_name: String,
    pub tax: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub token_confirmation: String,
}

#[derive(Deserialize, Default)]
pub struct SettlementData {
    #[serde(default)]
    pub transaction_code: String,
    #[serde(default)]
    pub deeplink: String,
}

/// The unified outcome the plugin shows after a purchase attempt.
#[derive(Default)]
pub struct SettlementResult {
    pub is_success: bool,
    pub status: String,
    pub message: String,
    pub transaction_code: String,
    pub deeplink: String,
    pub qr_code: String,
}

/// A bookmarked package, for quick re-purchase.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct SavedPackage {
    #[serde(default)]
    pub msisdn: String,
    pub option_code: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub price: i64,
    #[serde(default)]
    pub family_code: String,
}

/// A QRIS bill waiting to be paid, kept for five minutes so its image can be shown again.
#[derive(Serialize, Deserialize, Clone)]
pub struct PendingQris {
    pub transaction_code: String,
    pub msisdn: String,
    pub option_code: String,
    pub package_name: String,
    pub price: i64,
    pub qr_code: String,
    /// Unix seconds.
    pub created_at: i64,
    pub expires_at: i64,
}

/// A decoy target: a throwaway package paired with the real one to steer the charged total.
#[derive(Serialize, Deserialize, Clone)]
pub struct DecoyConfig {
    pub family_code: String,
    pub variant_code: String,
    pub order_no: i64,
    pub price: i64,
    #[serde(default)]
    pub option_code: String,
    #[serde(default)]
    pub token_confirmation: String,
    #[serde(default)]
    pub last_fetched_at: i64,
}

/// A purchase the owner has been shown and may still confirm. Stored under a short id whose only
/// job is to fit in a button; the price is a consent fence, re-checked before settling.
#[derive(Serialize, Deserialize, Clone)]
pub struct PendingIntent {
    pub msisdn: String,
    pub option_code: String,
    /// The code to look the package up by, kept stable across re-resolves.
    pub lookup_code: String,
    pub method: String,
    pub wallet_number: String,
    pub quoted_price: i64,
    pub overwrite: Option<i64>,
    pub package_name: String,
    /// Unix seconds, for the five-minute expiry.
    pub created_at: i64,
}

/// One entry in MyXL's in-app notification inbox.
#[derive(serde::Deserialize, Default)]
pub struct NotificationItem {
    #[serde(default)]
    pub notification_id: String,
    #[serde(default)]
    pub is_read: bool,
    #[serde(default)]
    pub brief_message: String,
    #[serde(default)]
    pub full_message: String,
    #[serde(default)]
    pub timestamp: String,
}

/// Per-account memory for the quota-low alerts, so the same warning is not repeated every check.
#[derive(serde::Serialize, serde::Deserialize, Default)]
pub struct AlertState {
    /// Whether the last check was already below the threshold.
    pub low: bool,
    /// Unix seconds of the last alert sent.
    pub last: i64,
}
