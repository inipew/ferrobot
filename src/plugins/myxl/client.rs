//! Talks to MyXL's CIAM (login) and Engsel (everything else) APIs, in the shape their Android
//! app uses: encrypted bodies, derived IVs and the several signatures in `crypto`.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::{Client as Http, Method};
use serde_json::{Value, json};

use super::crypto;
use super::types::*;

const MAX_RESPONSE: usize = 8 << 20;
/// Refresh this long before a token is due to expire.
const REFRESH_SKEW: i64 = 120;
const EXPIRY_FALLBACK: i64 = 3600;

pub struct Client {
    http: Http,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn now_secs() -> i64 {
    now_ms() / 1000
}

impl Client {
    pub fn new(web_proxy: Option<&str>) -> Result<Self> {
        let mut b = Http::builder()
            .user_agent(crypto::USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60));
        if let Some(p) = web_proxy.filter(|p| !p.is_empty()) {
            b = b.proxy(reqwest::Proxy::all(p).context("web_proxy tidak valid")?);
        }
        Ok(Self { http: b.build()? })
    }

    async fn send(
        &self,
        method: Method,
        url: &str,
        body: Option<Vec<u8>>,
        headers: &[(&str, &str)],
    ) -> Result<(u16, Vec<u8>)> {
        let mut req = self.http.request(method, url);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        if let Some(body) = body {
            req = req.body(body);
        }
        // A hard ceiling on the whole exchange. reqwest's own timeout cannot cancel a blocking
        // DNS lookup (getaddrinfo), which never returns on a device without /etc/resolv.conf and
        // would otherwise hang the command until a restart; this timeout drops the request.
        let whole = async {
            let resp = req.send().await.map_err(tidy)?;
            let status = resp.status().as_u16();
            let bytes = resp.bytes().await.map_err(tidy)?;
            if bytes.len() > MAX_RESPONSE {
                bail!("jawaban MyXL terlalu besar");
            }
            Ok((status, bytes.to_vec()))
        };
        match tokio::time::timeout(Duration::from_secs(45), whole).await {
            Ok(r) => r,
            Err(_) => bail!("server MyXL tidak menjawab (timeout 45 detik — cek koneksi/DNS)"),
        }
    }

    fn ciam_headers(&self, request_at: &str) -> Vec<(&'static str, String)> {
        vec![
            ("Authorization", format!("Basic {}", crypto::BASIC_AUTH)),
            ("Ax-Device-Id", crypto::AX_DEVICE_ID.into()),
            ("Ax-Fingerprint", crypto::device_fingerprint("", crypto::AX_FP_KEY)),
            ("Ax-Request-Device", crypto::AX_DEVICE.into()),
            ("Ax-Request-Device-Model", crypto::AX_DEVICE_MODEL.into()),
            ("Ax-Request-Id", crypto::uuid()),
            ("Ax-Substype", "PREPAID".into()),
            ("User-Agent", crypto::USER_AGENT.into()),
            ("Ax-Request-At", request_at.into()),
        ]
    }

    // --- Authentication (CIAM) ---

    /// Asks for an OTP by SMS. Returns the subscriber id, when the server gives one.
    pub async fn request_otp(&self, msisdn: &str) -> Result<String> {
        let msisdn = normalize_msisdn(msisdn)?;
        let url = format!(
            "{}/realms/xl-ciam/auth/otp?contact={}&contactType=SMS&alternateContact=false",
            crypto::BASE_CIAM,
            urlencoding(&msisdn)
        );
        let at = crypto::header_ts(&now_wib());
        let mut h = self.ciam_headers(&at);
        h.push(("Content-Type", "application/json".into()));
        let (status, body) = self.send(Method::GET, &url, None, &borrow(&h)).await?;
        if (200..300).contains(&status) {
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            return Ok(v["subscriber_id"].as_str().unwrap_or_default().to_string());
        }
        bail!("{}", ciam_error(&body, status, "permintaan OTP"))
    }

    /// Verifies an OTP and returns fresh tokens.
    pub async fn submit_otp(&self, msisdn: &str, code: &str) -> Result<Tokens> {
        let msisdn = normalize_msisdn(msisdn)?;
        let code = normalize_otp(code)?;
        let base = jiff::Zoned::now();
        let ts_sign = crypto::sign_ts(&base);
        let header_time = crypto::sign_ts(&(&base - jiff::Span::new().minutes(5)));
        let sig = crypto::ax_signature(&ts_sign, &msisdn, &code, "SMS", crypto::AX_API_SIG_KEY);
        let form = form_encode(&[
            ("contactType", "SMS"),
            ("code", &code),
            ("grant_type", "password"),
            ("contact", &msisdn),
            ("scope", "openid"),
        ]);
        let mut h = self.ciam_headers(&header_time);
        h.push(("Content-Type", "application/x-www-form-urlencoded".into()));
        h.push(("Ax-Api-Signature", sig));
        let url = format!("{}/realms/xl-ciam/protocol/openid-connect/token", crypto::BASE_CIAM);
        let (status, body) = self.send(Method::POST, &url, Some(form.into_bytes()), &borrow(&h)).await?;
        if (200..300).contains(&status) {
            let t: Tokens = serde_json::from_slice(&body).context("parse tokens")?;
            if t.id_token.is_empty() {
                bail!("id_token tidak ada di jawaban");
            }
            return Ok(t);
        }
        bail!("{}", ciam_error(&body, status, "verifikasi OTP"))
    }

    /// A refresh-token grant, falling back to the extend-session flow when that fails.
    pub async fn refresh(&self, acc: &mut Account) -> Result<()> {
        let tokens = match self.refresh_grant(acc).await {
            Ok(t) => t,
            Err(e) => match self.extend_session(acc).await {
                Ok(t) => t,
                Err(_) => return Err(e),
            },
        };
        apply_tokens(acc, &tokens);
        Ok(())
    }

    async fn refresh_grant(&self, acc: &Account) -> Result<Tokens> {
        if acc.refresh_token.is_empty() {
            bail!("tidak ada refresh token");
        }
        let form = form_encode(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &acc.refresh_token),
        ]);
        let mut h = self.ciam_headers(&crypto::header_ts(&now_wib()));
        h.push(("Content-Type", "application/x-www-form-urlencoded".into()));
        let url = format!("{}/realms/xl-ciam/protocol/openid-connect/token", crypto::BASE_CIAM);
        let (status, body) = self.send(Method::POST, &url, Some(form.into_bytes()), &borrow(&h)).await?;
        if !(200..300).contains(&status) {
            bail!("refresh token ditolak (HTTP {status})");
        }
        let t: Tokens = serde_json::from_slice(&body).context("parse refreshed tokens")?;
        if t.id_token.is_empty() {
            bail!("jawaban refresh tanpa id_token");
        }
        Ok(t)
    }

    async fn extend_session(&self, acc: &Account) -> Result<Tokens> {
        if acc.subscriber_id.is_empty() {
            bail!("tidak ada subscriber id");
        }
        use base64::Engine;
        let b64 = base64::prelude::BASE64_STANDARD.encode(acc.subscriber_id.as_bytes());
        let url = format!(
            "{}/realms/xl-ciam/auth/extend-session?contact={}&contactType=DEVICEID",
            crypto::BASE_CIAM,
            urlencoding(&b64)
        );
        let mut h = self.ciam_headers(&crypto::header_ts(&now_wib()));
        h.push(("Content-Type", "application/json".into()));
        let (status, body) = self.send(Method::GET, &url, None, &borrow(&h)).await?;
        if !(200..300).contains(&status) {
            bail!("extend session gagal (HTTP {status})");
        }
        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let code = v["data"]["exchange_code"].as_str().unwrap_or_default();
        if code.is_empty() {
            bail!("extend session tanpa exchange_code");
        }
        // Submit the exchange code as a DEVICEID grant.
        let base = jiff::Zoned::now();
        let ts_sign = crypto::sign_ts(&base);
        let header_time = crypto::sign_ts(&(&base - jiff::Span::new().minutes(5)));
        let sig = crypto::ax_signature(&ts_sign, &b64, code, "DEVICEID", crypto::AX_API_SIG_KEY);
        let form = form_encode(&[
            ("contactType", "DEVICEID"),
            ("code", code),
            ("grant_type", "password"),
            ("contact", &b64),
            ("scope", "openid"),
        ]);
        let mut h = self.ciam_headers(&header_time);
        h.push(("Content-Type", "application/x-www-form-urlencoded".into()));
        h.push(("Ax-Api-Signature", sig));
        let url = format!("{}/realms/xl-ciam/protocol/openid-connect/token", crypto::BASE_CIAM);
        let (status, body) = self.send(Method::POST, &url, Some(form.into_bytes()), &borrow(&h)).await?;
        if !(200..300).contains(&status) {
            bail!("tukar token device gagal (HTTP {status})");
        }
        let t: Tokens = serde_json::from_slice(&body).context("parse device tokens")?;
        if t.id_token.is_empty() {
            bail!("tukar token device tanpa id_token");
        }
        Ok(t)
    }

    fn token_fresh(&self, acc: &Account) -> bool {
        acc.token_expires_at > 0 && now_secs() + REFRESH_SKEW < acc.token_expires_at
    }

    // --- Engsel (encrypted) ---

    /// Sends an encrypted request; on a 401 it refreshes once and retries. `refreshed` is set
    /// when the token changed, so the caller can persist it.
    pub async fn execute_engsel(
        &self,
        acc: &mut Account,
        method: Method,
        path: &str,
        payload: Value,
        refreshed: &mut bool,
    ) -> Result<ApiResponse> {
        if !self.token_fresh(acc) {
            self.refresh(acc).await.context("perbarui token")?;
            *refreshed = true;
        }
        match self.engsel_once(acc, method.clone(), path, &payload).await {
            Ok(r) if !r.is_unauthorized() => Ok(r),
            other => {
                self.refresh(acc).await.context("sesi kedaluwarsa, refresh token gagal")?;
                *refreshed = true;
                match other {
                    Ok(_) | Err(_) => self.engsel_once(acc, method, path, &payload).await,
                }
            }
        }
    }

    async fn engsel_once(&self, acc: &Account, method: Method, path: &str, payload: &Value) -> Result<ApiResponse> {
        let plain = serde_json::to_string(payload)?;
        let body = self.encrypt_envelope(&plain)?;
        let path = path.trim_start_matches('/');
        let url = format!("{}/{}", crypto::BASE_API.trim_end_matches('/'), path);
        let sig_time = now_secs();
        let sig = crypto::x_signature(&acc.id_token, method.as_str(), path, sig_time, crypto::X_API_BASE_SECRET);
        let h = self.engsel_headers(&acc.id_token, sig_time, &sig);
        let (status, resp) = self.send(method, &url, Some(body), &borrow(&h)).await?;
        if status == 401 {
            return Ok(ApiResponse { status: "401".into(), message: "unauthorized".into(), data: Value::Null });
        }
        self.parse_envelope(&resp)
    }

    /// Sends an encrypted request signed with the payment secret (settlements).
    #[allow(clippy::too_many_arguments)]
    async fn send_payment(
        &self,
        acc: &Account,
        path: &str,
        payload: &Value,
        sig_time: i64,
        token_payment: &str,
        payment_for: &str,
        payment_method: &str,
        package_code: &str,
    ) -> Result<ApiResponse> {
        let plain = serde_json::to_string(payload)?;
        let body = self.encrypt_envelope(&plain)?;
        let path = path.trim_start_matches('/');
        let url = format!("{}/{}", crypto::BASE_API.trim_end_matches('/'), path);
        let sig = crypto::payment_signature(
            &acc.access_token,
            token_payment,
            sig_time,
            payment_for,
            payment_method,
            package_code,
            path,
            crypto::X_API_BASE_SECRET,
            crypto::PAYMENT_SIG_SECRET,
        );
        let h = self.engsel_headers(&acc.id_token, sig_time, &sig);
        let (status, resp) = self.send(Method::POST, &url, Some(body), &borrow(&h)).await?;
        if status == 401 {
            return Ok(ApiResponse { status: "401".into(), message: "unauthorized".into(), data: Value::Null });
        }
        self.parse_envelope(&resp)
    }

    fn engsel_headers(&self, id_token: &str, sig_time: i64, sig: &str) -> Vec<(&'static str, String)> {
        vec![
            ("Content-Type", "application/json; charset=utf-8".into()),
            ("User-Agent", crypto::USER_AGENT.into()),
            ("x-api-key", crypto::API_KEY.into()),
            ("authorization", format!("Bearer {id_token}")),
            ("x-hv", "v3".into()),
            ("x-signature-time", sig_time.to_string()),
            ("x-signature", sig.into()),
            ("x-request-id", crypto::uuid()),
            ("x-request-at", crypto::header_ts(&now_wib())),
            ("x-version-app", crypto::X_VERSION_APP.into()),
        ]
    }

    fn encrypt_envelope(&self, plain: &str) -> Result<Vec<u8>> {
        let xtime = now_ms();
        let xdata = crypto::encrypt_xdata(plain, xtime, crypto::XDATA_KEY)?;
        Ok(serde_json::to_vec(&EncryptedBody { xdata, xtime })?)
    }

    fn parse_envelope(&self, body: &[u8]) -> Result<ApiResponse> {
        if let Ok(env) = serde_json::from_slice::<EncryptedBody>(body)
            && !env.xdata.is_empty()
            && env.xtime > 0
            && let Ok(plain) = crypto::decrypt_xdata(&env.xdata, env.xtime, crypto::XDATA_KEY)
            && let Ok(resp) = serde_json::from_str::<ApiResponse>(&plain)
        {
            return Ok(resp);
        }
        if let Ok(resp) = serde_json::from_slice::<ApiResponse>(body)
            && (!resp.status.is_empty() || !resp.message.is_empty())
        {
            return Ok(resp);
        }
        bail!("jawaban MyXL tidak bisa dibaca")
    }

    // --- Typed endpoints ---

    pub async fn balance(&self, acc: &mut Account, refreshed: &mut bool) -> Result<BalanceData> {
        let payload = json!({"is_enterprise": false, "lang": "en"});
        let r = self
            .execute_engsel(acc, Method::POST, "api/v8/packages/balance-and-credit", payload, refreshed)
            .await?;
        ok(&r)?;
        #[derive(serde::Deserialize)]
        struct W {
            balance: BalanceData,
        }
        let w: W = serde_json::from_value(r.data).context("balance")?;
        Ok(w.balance)
    }

    pub async fn quota(&self, acc: &mut Account, refreshed: &mut bool) -> Result<QuotaDetails> {
        let payload = json!({"is_enterprise": false, "lang": "en", "family_member_id": ""});
        let r = self
            .execute_engsel(acc, Method::POST, "api/v8/packages/quota-details", payload, refreshed)
            .await?;
        ok(&r)?;
        serde_json::from_value(r.data).context("quota")
    }

    pub async fn packages_by_family(
        &self,
        acc: &mut Account,
        family_code: &str,
        refreshed: &mut bool,
    ) -> Result<PackageList> {
        let trials = [
            ("NONE", false),
            ("NONE", true),
            ("PRE_TO_PRIOH", false),
            ("PRIOH_TO_PRIO", false),
            ("PRIO_TO_PRIOH", false),
            ("PRE_TO_PRIOH", true),
        ];
        for (migration, enterprise) in trials {
            let payload = json!({
                "is_show_tagging_tab": true, "is_dedicated_event": true,
                "is_transaction_routine": false, "migration_type": migration,
                "package_family_code": family_code, "is_autobuy": false,
                "is_enterprise": enterprise, "is_pdlp": true, "referral_code": "",
                "is_migration": false, "lang": "en"
            });
            let Ok(r) = self
                .execute_engsel(acc, Method::POST, "api/v8/xl-stores/options/list", payload, refreshed)
                .await
            else {
                continue;
            };
            if !r.is_success() {
                continue;
            }
            if let Ok(list) = serde_json::from_value::<PackageList>(r.data)
                && !list.package_family.name.is_empty()
            {
                return Ok(list);
            }
        }
        bail!("tidak ada paket untuk family {family_code}")
    }

    pub async fn package_details(
        &self,
        acc: &mut Account,
        option_code: &str,
        refreshed: &mut bool,
    ) -> Result<PackageDetails> {
        self.package_detail_full(acc, option_code, "", "", refreshed).await
    }

    async fn package_detail_full(
        &self,
        acc: &mut Account,
        option_code: &str,
        family_code: &str,
        variant_code: &str,
        refreshed: &mut bool,
    ) -> Result<PackageDetails> {
        let payload = json!({
            "is_transaction_routine": false, "migration_type": "NONE",
            "package_family_code": family_code.trim(), "family_role_hub": "", "is_autobuy": false,
            "is_enterprise": false, "is_shareable": false, "is_migration": false,
            "lang": "en", "package_option_code": option_code.trim(),
            "is_upsell_pdp": false, "package_variant_code": variant_code.trim()
        });
        let r = self
            .execute_engsel(acc, Method::POST, "api/v8/xl-stores/options/detail", payload, refreshed)
            .await?;
        ok(&r)?;
        serde_json::from_value(r.data).context("package details")
    }

    /// Resolves a package by its variant code and 1-based position, as decoys are configured.
    pub async fn package_details_by_variant(
        &self,
        acc: &mut Account,
        family_code: &str,
        variant_code: &str,
        order: i64,
        refreshed: &mut bool,
    ) -> Result<PackageDetails> {
        let list = self.packages_by_family(acc, family_code, refreshed).await?;
        let option = list
            .package_variants
            .iter()
            .find(|v| v.package_variant_code == variant_code)
            .and_then(|v| v.package_options.get((order - 1).max(0) as usize))
            .map(|o| o.package_option_code.clone())
            .with_context(|| format!("opsi decoy tidak ditemukan untuk variant {variant_code} (urutan {order})"))?;
        self.package_detail_full(acc, &option, family_code, variant_code, refreshed).await
    }

    async fn payment_methods(
        &self,
        acc: &mut Account,
        token_confirmation: &str,
        item_code: &str,
        refreshed: &mut bool,
    ) -> Result<PaymentMethodsOption> {
        let payload = json!({
            "payment_type": "PURCHASE", "is_enterprise": false, "payment_target": item_code,
            "lang": "en", "is_referral": false, "token_confirmation": token_confirmation
        });
        let r = self
            .execute_engsel(acc, Method::POST, "payments/api/v8/payment-methods-option", payload, refreshed)
            .await?;
        ok(&r)?;
        serde_json::from_value(r.data).context("payment methods")
    }

    async fn qris_code(&self, acc: &mut Account, transaction_id: &str, refreshed: &mut bool) -> Result<String> {
        let payload = json!({"transaction_id": transaction_id, "is_enterprise": false, "lang": "en", "status": ""});
        let r = self
            .execute_engsel(acc, Method::POST, "payments/api/v8/pending-detail", payload, refreshed)
            .await?;
        ok(&r)?;
        Ok(r.data["qr_code"].as_str().unwrap_or_default().to_string())
    }

    /// MyXL's in-app notification inbox.
    pub async fn notifications(&self, acc: &mut Account, refreshed: &mut bool) -> Result<Vec<NotificationItem>> {
        let payload = json!({"access_token": acc.access_token});
        let r = self
            .execute_engsel(acc, Method::POST, "dashboard/api/v8/segments", payload, refreshed)
            .await?;
        ok(&r)?;
        #[derive(serde::Deserialize)]
        struct W {
            notification: Inner,
        }
        #[derive(serde::Deserialize, Default)]
        struct Inner {
            #[serde(default)]
            data: Vec<NotificationItem>,
        }
        let w: W = serde_json::from_value(r.data).context("notifications")?;
        Ok(w.notification.data)
    }

    async fn read_notification(&self, acc: &mut Account, id: &str, refreshed: &mut bool) -> Result<()> {
        let payload = json!({"is_enterprise": false, "lang": "en", "notification_id": id});
        let r = self
            .execute_engsel(acc, Method::POST, "api/v8/notification/detail", payload, refreshed)
            .await?;
        ok(&r)
    }

    /// Marks every unread notification read. Returns (read, failed).
    pub async fn read_all_notifications(
        &self,
        acc: &mut Account,
        items: &[NotificationItem],
        refreshed: &mut bool,
    ) -> (usize, usize) {
        let (mut read, mut failed) = (0, 0);
        for item in items {
            if item.is_read || item.notification_id.trim().is_empty() {
                continue;
            }
            match self.read_notification(acc, &item.notification_id, refreshed).await {
                Ok(()) => read += 1,
                Err(_) => failed += 1,
            }
        }
        (read, failed)
    }

    /// Purchase with main credit (pulsa).
    pub async fn settlement_balance(
        &self,
        acc: &mut Account,
        item: &PurchaseItem,
        overwrite: Option<i64>,
        refreshed: &mut bool,
    ) -> Result<SettlementResult> {
        let pm = self.payment_methods(acc, &item.token_confirmation, &item.item_code, refreshed).await?;
        let payment_for = non_empty(&pm.payment_for, "BUY_PACKAGE");
        let total = overwrite.unwrap_or(item.item_price);
        let path = "payments/api/v8/settlement-multipayment";
        let payload = balance_payload(acc, &pm, item, std::slice::from_ref(item), total, &payment_for);
        let r = self
            .send_payment(acc, path, &payload, pm.timestamp as i64, &pm.token_payment, &payment_for, "BALANCE", &item.item_code)
            .await?;
        // The server may dictate a corrected total; retry once with it.
        if !r.is_success()
            && r.message.contains("Bizz-err.Amount.Total")
            && let Some(valid) = parse_valid_amount(&r.message)
        {
            let payload = balance_payload(acc, &pm, item, std::slice::from_ref(item), valid, &payment_for);
            let r = self
                .send_payment(acc, path, &payload, pm.timestamp as i64, &pm.token_payment, &payment_for, "BALANCE", &item.item_code)
                .await?;
            return Ok(settlement_result(&r, None));
        }
        Ok(settlement_result(&r, None))
    }

    /// Purchase with an e-wallet (GOPAY, OVO, DANA, SHOPEEPAY).
    pub async fn settlement_ewallet(
        &self,
        acc: &mut Account,
        item: &PurchaseItem,
        method: &str,
        wallet: &str,
        overwrite: Option<i64>,
        refreshed: &mut bool,
    ) -> Result<SettlementResult> {
        let pm = self.payment_methods(acc, &item.token_confirmation, &item.item_code, refreshed).await?;
        let payment_for = non_empty(&pm.payment_for, "BUY_PACKAGE");
        let total = overwrite.unwrap_or(item.item_price);
        let path = "payments/api/v8/settlement-multipayment/ewallet";
        let payload = json!({
            "akrab": {"akrab_members": [], "akrab_parent_alias": "", "members": []},
            "can_trigger_rating": false, "total_discount": 0, "coupon": "",
            "payment_for": payment_for, "topup_number": "", "is_enterprise": false,
            "autobuy": autobuy(), "cc_payment_type": "", "access_token": acc.access_token,
            "is_myxl_wallet": false, "wallet_number": wallet.trim(), "additional_data": {},
            "total_amount": total, "total_fee": 0, "is_use_point": false, "lang": "en",
            "items": [item], "verification_token": pm.token_payment, "payment_method": method,
            "timestamp": now_secs()
        });
        let r = self
            .send_payment(acc, path, &payload, pm.timestamp as i64, &pm.token_payment, &payment_for, method, &item.item_code)
            .await?;
        Ok(settlement_result(&r, None))
    }

    /// Purchase with QRIS, then fetch the QR payload to show.
    pub async fn settlement_qris(
        &self,
        acc: &mut Account,
        item: &PurchaseItem,
        overwrite: Option<i64>,
        refreshed: &mut bool,
    ) -> Result<SettlementResult> {
        let pm = self.payment_methods(acc, &item.token_confirmation, &item.item_code, refreshed).await?;
        let payment_for = non_empty(&pm.payment_for, "BUY_PACKAGE");
        let total = overwrite.unwrap_or(item.item_price);
        let payload = qris_payload(acc, &pm, item, std::slice::from_ref(item), total, item.item_price, &payment_for);
        let r = self
            .send_payment(acc, "payments/api/v8/settlement-multipayment/qris", &payload, pm.timestamp as i64,
                &pm.token_payment, &payment_for, "QRIS", &item.item_code)
            .await?;
        let mut res = settlement_result(&r, None);
        if res.is_success && !res.transaction_code.is_empty() {
            let code = res.transaction_code.clone();
            if let Ok(qr) = self.qris_code(acc, &code, refreshed).await {
                res.qr_code = qr;
            }
        }
        Ok(res)
    }

    /// Purchase pairing the target package with a decoy item.
    #[allow(clippy::too_many_arguments)]
    pub async fn settlement_decoy(
        &self,
        acc: &mut Account,
        item: &PurchaseItem,
        decoy: &DecoyConfig,
        decoy_name: &str,
        decoy_kind: &str, // "balance" | "qris" | "qris0"
        overwrite: Option<i64>,
        refreshed: &mut bool,
    ) -> Result<SettlementResult> {
        let prefix = rand_prefix();
        let target = PurchaseItem { item_name: format!("{prefix} {}", item.item_name), ..item.clone() };
        let decoy_item = PurchaseItem {
            item_code: decoy.option_code.clone(),
            item_price: decoy.price,
            item_name: format!("{prefix} {decoy_name}"),
            tax: 0,
            token_confirmation: decoy.token_confirmation.clone(),
        };
        let items = [target, decoy_item.clone()];
        let total = overwrite.unwrap_or(item.item_price + decoy.price);
        let codes = format!("{};{}", item.item_code, decoy.option_code);
        let pm = self.payment_methods(acc, &decoy.token_confirmation, &decoy.option_code, refreshed).await?;
        let payment_for = non_empty(&pm.payment_for, "SHARE_PACKAGE");
        let balance = decoy_kind == "balance";

        let (path, payload, method) = if balance {
            let p = balance_payload(acc, &pm, item, &items, total, &payment_for);
            ("payments/api/v8/settlement-multipayment", p, "BALANCE")
        } else {
            let p = qris_payload(acc, &pm, item, &items, total, item.item_price, &payment_for);
            ("payments/api/v8/settlement-multipayment/qris", p, "QRIS")
        };
        let r = self
            .send_payment(acc, path, &payload, pm.timestamp as i64, &pm.token_payment, &payment_for, method, &codes)
            .await?;
        let r = if balance
            && !r.is_success()
            && r.message.contains("Bizz-err.Amount.Total")
            && let Some(valid) = parse_valid_amount(&r.message)
        {
            let p = balance_payload(acc, &pm, item, &items, valid, &payment_for);
            self.send_payment(acc, path, &p, pm.timestamp as i64, &pm.token_payment, &payment_for, method, &codes)
                .await?
        } else {
            r
        };
        let mut res = settlement_result(&r, None);
        if res.is_success && !balance && !res.transaction_code.is_empty() {
            let code = res.transaction_code.clone();
            if let Ok(qr) = self.qris_code(acc, &code, refreshed).await {
                res.qr_code = qr;
            }
        }
        Ok(res)
    }
}

// --- settlement payload builders ---

fn autobuy() -> Value {
    json!({
        "is_using_autobuy": false, "activated_autobuy_code": "",
        "autobuy_threshold_setting": {"label": "", "type": "", "value": 0}
    })
}

fn balance_payload(
    acc: &Account,
    pm: &PaymentMethodsOption,
    original: &PurchaseItem,
    items: &[PurchaseItem],
    total: i64,
    payment_for: &str,
) -> Value {
    json!({
        "total_discount": 0, "is_enterprise": false, "payment_token": "",
        "token_payment": pm.token_payment, "activated_autobuy_code": "", "cc_payment_type": "",
        "is_myxl_wallet": false, "pin": "", "ewallet_promo_id": "", "members": [],
        "total_fee": 0, "fingerprint": "",
        "autobuy_threshold_setting": {"label": "", "type": "", "value": 0},
        "is_use_point": false, "lang": "en", "payment_method": "BALANCE",
        "timestamp": now_secs(), "points_gained": 0, "can_trigger_rating": false,
        "akrab_members": [], "akrab_parent_alias": "", "referral_unique_code": "", "coupon": "",
        "payment_for": payment_for, "with_upsell": false, "topup_number": "", "stage_token": "",
        "authentication_id": "", "encrypted_payment_token": crypto::encrypted_field(crypto::ENCRYPTED_FIELD_KEY),
        "token": "", "token_confirmation": "", "access_token": acc.access_token,
        "wallet_number": "",
        "encrypted_authentication_id": crypto::encrypted_field(crypto::ENCRYPTED_FIELD_KEY),
        "additional_data": {
            "original_price": original.item_price, "is_spend_limit_temporary": false,
            "migration_type": "", "akrab_m2m_group_id": "", "spend_limit_amount": 0,
            "is_spend_limit": false, "mission_id": "", "tax": 0, "quota_bonus": 0, "cashtag": "",
            "is_family_plan": false, "combo_details": [], "is_switch_plan": false,
            "discount_recurring": 0, "is_akrab_m2m": false, "balance_type": "PREPAID_BALANCE",
            "has_bonus": false, "discount_promo": 0
        },
        "total_amount": total, "is_using_autobuy": false, "items": items
    })
}

fn qris_payload(
    acc: &Account,
    pm: &PaymentMethodsOption,
    _original: &PurchaseItem,
    items: &[PurchaseItem],
    total: i64,
    original_price: i64,
    payment_for: &str,
) -> Value {
    json!({
        "akrab": {"akrab_members": [], "akrab_parent_alias": "", "members": []},
        "can_trigger_rating": false, "total_discount": 0, "coupon": "",
        "payment_for": payment_for, "topup_number": "", "stage_token": "", "is_enterprise": false,
        "autobuy": autobuy(), "access_token": acc.access_token, "is_myxl_wallet": false,
        "additional_data": {
            "original_price": original_price, "is_spend_limit_temporary": false,
            "migration_type": "", "spend_limit_amount": 0, "is_spend_limit": false, "tax": 0,
            "benefit_type": "", "quota_bonus": 0, "cashtag": "", "is_family_plan": false,
            "combo_details": [], "is_switch_plan": false, "discount_recurring": 0,
            "has_bonus": false, "discount_promo": 0
        },
        "total_amount": total, "total_fee": 0, "is_use_point": false, "lang": "en",
        "items": items, "verification_token": pm.token_payment, "payment_method": "QRIS",
        "timestamp": now_secs()
    })
}

fn settlement_result(r: &ApiResponse, _unused: Option<()>) -> SettlementResult {
    let mut res = SettlementResult {
        is_success: r.is_success(),
        status: r.status.clone(),
        message: r.message.clone(),
        ..Default::default()
    };
    if r.is_success()
        && let Ok(data) = serde_json::from_value::<SettlementData>(r.data.clone())
    {
        res.transaction_code = data.transaction_code;
        res.deeplink = data.deeplink;
    }
    res
}

// --- helpers ---

fn ok(r: &ApiResponse) -> Result<()> {
    if r.is_success() {
        Ok(())
    } else {
        bail!("API MyXL: {} ({})", r.message, r.status)
    }
}

fn apply_tokens(acc: &mut Account, t: &Tokens) {
    acc.access_token = t.access_token.clone();
    acc.id_token = t.id_token.clone();
    if !t.refresh_token.is_empty() {
        acc.refresh_token = t.refresh_token.clone();
    }
    let life = if t.expires_in > 0 { t.expires_in } else { EXPIRY_FALLBACK };
    acc.token_expires_at = now_secs() + life;
}

fn non_empty(s: &str, fallback: &str) -> String {
    let s = s.trim();
    if s.is_empty() { fallback.into() } else { s.into() }
}

fn parse_valid_amount(msg: &str) -> Option<i64> {
    let idx = msg.rfind('=')?;
    msg[idx + 1..].trim().trim_end_matches(['.', ';', ',', '"', '\'', ' ']).parse().ok()
}

fn rand_prefix() -> String {
    let mut b = [0u8; 2];
    let _ = getrandom::fill(&mut b);
    (((u16::from(b[0]) << 8 | u16::from(b[1])) % 9000) + 1000).to_string()
}

fn now_wib() -> jiff::Zoned {
    jiff::Zoned::now().with_time_zone(jiff::tz::TimeZone::fixed(jiff::tz::offset(7)))
}

/// Standardizes an Indonesian number to `628…`.
pub fn normalize_msisdn(raw: &str) -> Result<String> {
    let mut s: String = raw.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    s = s.trim_start_matches('+').to_string();
    // As the Go client does: "08…" drops only the leading 0 (keeping the 8), "8…" gains "62".
    if s.starts_with("08") {
        s = format!("62{}", &s[1..]);
    } else if s.starts_with('8') {
        s = format!("62{s}");
    }
    let ok = s.starts_with("628") && (10..=15).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    if ok { Ok(s) } else { bail!("nomor Indonesia tidak valid") }
}

fn normalize_otp(code: &str) -> Result<String> {
    let c = code.trim();
    if c.len() == 6 && c.bytes().all(|b| b.is_ascii_digit()) {
        Ok(c.into())
    } else {
        bail!("OTP harus 6 digit angka")
    }
}

fn urlencoding(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn form_encode(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{}={}", urlencoding(k), urlencoding(v))).collect::<Vec<_>>().join("&")
}

fn borrow<'a>(h: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    h.iter().map(|(k, v)| (*k, v.as_str())).collect()
}

fn ciam_error(body: &[u8], status: u16, what: &str) -> String {
    if let Ok(v) = serde_json::from_slice::<Value>(body) {
        for k in ["error_description", "message"] {
            if let Some(d) = v[k].as_str().filter(|d| !d.is_empty()) {
                return format!("{what} gagal: {d}");
            }
        }
    }
    format!("{what} gagal (HTTP {status})")
}

fn tidy(e: reqwest::Error) -> anyhow::Error {
    if e.is_timeout() {
        return anyhow!("server MyXL tidak menjawab tepat waktu");
    }
    if e.is_connect() {
        return anyhow!("tidak bisa terhubung ke server MyXL");
    }
    anyhow!(e.without_url())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msisdn_forms() {
        assert_eq!(normalize_msisdn("081912345678").unwrap(), "6281912345678");
        assert_eq!(normalize_msisdn("+62 819-1234-5678").unwrap(), "6281912345678");
        assert_eq!(normalize_msisdn("81912345678").unwrap(), "6281912345678");
        for bad in ["123", "07812345678", "abcd", "628"] {
            assert!(normalize_msisdn(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn otp_must_be_six_digits() {
        assert_eq!(normalize_otp(" 123456 ").unwrap(), "123456");
        assert!(normalize_otp("12345").is_err() && normalize_otp("12345a").is_err());
    }

    #[test]
    fn server_amount_is_parsed() {
        assert_eq!(parse_valid_amount("Bizz-err.Amount.Total=12345"), Some(12345));
        assert_eq!(parse_valid_amount("... = 6789."), Some(6789));
        assert_eq!(parse_valid_amount("no equals"), None);
    }

    #[test]
    fn form_and_url_encoding() {
        assert_eq!(form_encode(&[("a", "b c"), ("d", "e&f")]), "a=b%20c&d=e%26f");
        assert_eq!(urlencoding("628+x/y"), "628%2Bx%2Fy");
    }
}
