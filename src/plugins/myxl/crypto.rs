//! The encryption and signatures that the MyXL app and its Engsel backend use. The values and
//! formulas here match what the server checks, so they are fixed, not a choice.

use aes::{Aes128, Aes256};
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use base64::Engine;
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE, BASE64_URL_SAFE_NO_PAD};
use sha2::digest::Digest;
use sha2::{Sha256, Sha512};

use anyhow::{Result, bail};

type Enc = cbc::Encryptor<Aes128>;
type Dec = cbc::Decryptor<Aes128>;
type Enc256 = cbc::Encryptor<Aes256>;
type Dec256 = cbc::Decryptor<Aes256>;

/// The defaults the app ships with. The server accepts these; the owner can rotate them upstream.
pub const BASE_API: &str = "https://api.myxl.xlaxiata.co.id";
pub const BASE_CIAM: &str = "https://gede.ciam.xlaxiata.co.id";
pub const API_KEY: &str = "vT8tINqHaOxXbGE7eOWAhA==";
pub const BASIC_AUTH: &str =
    "OWZjOTdlZDEtNmEzMC00OGQ1LTk1MTYtNjBjNTNjZTNhMTM1OllEV21GNExKajlYSUt3UW56eTJlMmxiMHRKUWIyOW8z";
pub const USER_AGENT: &str =
    "myXL / 8.9.0(1202); com.android.vending; (samsung; SM-N935F; SDK 33; Android 13)";
pub const AX_FP_KEY: &str = "18b4d589826af50241177961590e6693";
pub const AX_DEVICE_ID: &str = "a1b2c3d4e5f6g7h8";
pub const XDATA_KEY: &str = "5dccbf08920a5527b99e222789c34bb7";
pub const AX_API_SIG_KEY: &str = "18b4d589826af50241177961590e6693";
pub const X_API_BASE_SECRET: &str = "mU1Y4n1vBjf3M7tMnRkFU08mVyUJHed8B5En3EAniu1mXLixeuASmBmKnkyzVziOye7rG5nIekMdthensbQMcOJ6SLnrkGyfXALD7mrBC6vuWv6G01pmD3XlU5rT7Tzx";
pub const PAYMENT_SIG_SECRET: &str = "ae-hei_9Tee6he+Ik3Gais5=";
pub const ENCRYPTED_FIELD_KEY: &str = "5dccbf08920a5527";
pub const X_VERSION_APP: &str = "8.9.0";
pub const AX_DEVICE: &str = "samsung";
pub const AX_DEVICE_MODEL: &str = "SM-N935F";

fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// HMAC for any of the hashes, with the usual inner/outer padding.
fn hmac<D: Digest>(block: usize, key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut k = vec![0u8; block];
    if key.len() > block {
        let short = D::digest(key);
        k[..short.len()].copy_from_slice(&short);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let ipad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    let mut inner = D::new();
    inner.update(&ipad);
    for p in parts {
        inner.update(p);
    }
    let mut outer = D::new();
    outer.update(&opad);
    outer.update(inner.finalize());
    outer.finalize().to_vec()
}

/// The 16-byte IV the protocol derives from the millisecond timestamp: the first 8 bytes of
/// SHA-256 of the number, as hex.
fn derive_iv(xtime_ms: i64) -> [u8; 16] {
    let hash = Sha256::digest(xtime_ms.to_string().as_bytes());
    let mut iv = [0u8; 16];
    iv.copy_from_slice(to_hex(&hash[..8]).as_bytes());
    iv
}

/// Encrypts a request body with AES-CBC and returns URL-safe Base64.
pub fn encrypt_xdata(plain: &str, xtime_ms: i64, key: &str) -> Result<String> {
    let key = key.as_bytes();
    if ![16, 24, 32].contains(&key.len()) {
        bail!("xdata key must be 16, 24 or 32 bytes");
    }
    let iv = derive_iv(xtime_ms);
    // The key length picks the cipher, as AES does: 32 bytes (the default key) means AES-256.
    let out = match key.len() {
        32 => Enc256::new_from_slices(key, &iv)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .encrypt_padded_vec_mut::<Pkcs7>(plain.as_bytes()),
        _ => Enc::new_from_slices(key, &iv)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .encrypt_padded_vec_mut::<Pkcs7>(plain.as_bytes()),
    };
    Ok(BASE64_URL_SAFE.encode(out))
}

/// Decrypts a response body.
pub fn decrypt_xdata(xdata: &str, xtime_ms: i64, key: &str) -> Result<String> {
    let key = key.as_bytes();
    if ![16, 24, 32].contains(&key.len()) {
        bail!("xdata key must be 16, 24 or 32 bytes");
    }
    let raw = decode_base64(xdata)?;
    if raw.is_empty() || raw.len() % 16 != 0 {
        bail!("ciphertext is not a whole number of AES blocks");
    }
    let iv = derive_iv(xtime_ms);
    let out = match key.len() {
        32 => Dec256::new_from_slices(key, &iv)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .decrypt_padded_vec_mut::<Pkcs7>(&raw)
            .map_err(|e| anyhow::anyhow!("unpad: {e}"))?,
        _ => Dec::new_from_slices(key, &iv)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .decrypt_padded_vec_mut::<Pkcs7>(&raw)
            .map_err(|e| anyhow::anyhow!("unpad: {e}"))?,
    };
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// HMAC-SHA512 signature for Engsel requests.
pub fn x_signature(id_token: &str, method: &str, path: &str, sig_time: i64, secret: &str) -> String {
    let t = sig_time.to_string();
    let key = format!("{secret};{id_token};{method};{path};{t}");
    let mac = hmac::<Sha512>(
        128,
        key.as_bytes(),
        &[id_token.as_bytes(), b";", t.as_bytes(), b";"],
    );
    to_hex(&mac)
}

/// HMAC-SHA512 signature for the payment and settlement APIs.
#[allow(clippy::too_many_arguments)]
pub fn payment_signature(
    access_token: &str,
    token_payment: &str,
    sig_time: i64,
    payment_for: &str,
    payment_method: &str,
    package_code: &str,
    path: &str,
    base_secret: &str,
    payment_secret: &str,
) -> String {
    let t = sig_time.to_string();
    let key = format!("{base_secret};{t}#{payment_secret};POST;{path};{t}");
    let mac = hmac::<Sha512>(
        128,
        key.as_bytes(),
        &[
            access_token.as_bytes(),
            b";",
            token_payment.as_bytes(),
            b";",
            t.as_bytes(),
            b";",
            payment_for.as_bytes(),
            b";",
            payment_method.as_bytes(),
            b";",
            package_code.as_bytes(),
            b";",
        ],
    );
    to_hex(&mac)
}

/// HMAC-SHA256 signature for CIAM login and token exchange.
pub fn ax_signature(ts: &str, contact: &str, code: &str, contact_type: &str, key: &str) -> String {
    let mac = hmac::<Sha256>(
        64,
        key.as_bytes(),
        &[
            ts.as_bytes(),
            b"password",
            contact_type.as_bytes(),
            contact.as_bytes(),
            code.as_bytes(),
            b"openid",
        ],
    );
    BASE64_STANDARD.encode(mac)
}

/// The AES-256 device fingerprint the CIAM headers carry, with a fixed zero IV.
pub fn device_fingerprint(msisdn: &str, key: &str) -> String {
    let key = key.as_bytes();
    if key.len() != 32 {
        return String::new();
    }
    let plain =
        format!("Xiaomi|M2012K11AG|en|1080x2400|GMT+07:00|192.168.1.100|1.0|Android 11|{msisdn}");
    let Ok(enc) = Enc256::new_from_slices(key, &[0u8; 16]) else {
        return String::new();
    };
    BASE64_STANDARD.encode(enc.encrypt_padded_vec_mut::<Pkcs7>(plain.as_bytes()))
}

/// An encrypted field value: AES-128-CBC of an empty string with a random hex IV, the Base64
/// followed by the IV in hex.
pub fn encrypted_field(key: &str) -> String {
    let mut rnd = [0u8; 8];
    let _ = getrandom::fill(&mut rnd);
    let iv_hex = to_hex(&rnd);
    let mut key16 = [0u8; 16];
    let k = key.as_bytes();
    let n = k.len().min(16);
    key16[..n].copy_from_slice(&k[..n]);
    let Ok(enc) = Enc::new_from_slices(&key16, iv_hex.as_bytes()) else {
        return String::new();
    };
    let ct = enc.encrypt_padded_vec_mut::<Pkcs7>(b"");
    format!("{}{iv_hex}", BASE64_URL_SAFE_NO_PAD.encode(ct))
}

/// `YYYY-MM-DDTHH:mm:ss.cc+07:00`, in Jakarta time, as the headers expect.
pub fn header_ts(now: &jiff::Zoned) -> String {
    let wib = now.with_time_zone(jiff::tz::TimeZone::fixed(jiff::tz::offset(7)));
    let cs = wib.subsec_nanosecond() / 10_000_000;
    format!("{}.{:02}+07:00", wib.strftime("%Y-%m-%dT%H:%M:%S"), cs)
}

/// `YYYY-MM-DDTHH:mm:ss.mmm-0700`, used where a signature is built.
pub fn sign_ts(now: &jiff::Zoned) -> String {
    let wib = now.with_time_zone(jiff::tz::TimeZone::fixed(jiff::tz::offset(7)));
    format!("{}-0700", wib.strftime("%Y-%m-%dT%H:%M:%S.%3f"))
}

/// A random UUID (version 4), for the request-id headers.
pub fn uuid() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = to_hex(&b);
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

fn decode_base64(s: &str) -> Result<Vec<u8>> {
    let s = s.trim();
    if let Ok(b) = BASE64_URL_SAFE.decode(s) {
        return Ok(b);
    }
    if let Ok(b) = BASE64_URL_SAFE_NO_PAD.decode(s) {
        return Ok(b);
    }
    if let Ok(b) = BASE64_STANDARD.decode(s) {
        return Ok(b);
    }
    bail!("not valid base64")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdata_round_trips() {
        let key = XDATA_KEY;
        let t = 1_700_000_000_123;
        let enc = encrypt_xdata("{\"lang\":\"en\"}", t, key).unwrap();
        assert_eq!(decrypt_xdata(&enc, t, key).unwrap(), "{\"lang\":\"en\"}");
        // The IV follows from the time, so another time no longer decrypts.
        assert!(decrypt_xdata(&enc, t + 1, key).is_err());
    }

    #[test]
    fn xdata_uses_aes256_for_the_default_key() {
        // The default XDATA_KEY is 32 bytes, so the default path must be AES-256, not AES-128.
        assert_eq!(XDATA_KEY.len(), 32);
        let enc = encrypt_xdata("hello", 1_700_000_000_000, XDATA_KEY).unwrap();
        assert_eq!(decrypt_xdata(&enc, 1_700_000_000_000, XDATA_KEY).unwrap(), "hello");
        // A 16-byte key still works (AES-128) and is a different ciphertext.
        let enc16 = encrypt_xdata("hello", 1_700_000_000_000, "0123456789abcdef").unwrap();
        assert_ne!(enc, enc16);
    }

    #[test]
    fn iv_is_deterministic() {
        // hex(sha256("0")[..8]) — a fixed, known vector.
        assert_eq!(&derive_iv(0), b"5feceb66ffc86f38");
        assert_eq!(derive_iv(123), derive_iv(123));
    }

    #[test]
    fn hmac_matches_known_vectors() {
        // RFC 4231 test case 1.
        let mac = hmac::<Sha256>(64, &[0x0b; 20], &[b"Hi There"]);
        assert_eq!(
            to_hex(&mac),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn signatures_are_stable_and_hex() {
        let s = x_signature("idtok", "POST", "api/v8/x", 1_700_000_000, X_API_BASE_SECRET);
        assert_eq!(s.len(), 128);
        assert!(s.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(s, x_signature("idtok", "POST", "api/v8/x", 1_700_000_000, X_API_BASE_SECRET));
        let ax = ax_signature("2027-01-01T00:00:00.000+0700", "628123", "123456", "SMS", AX_API_SIG_KEY);
        assert!(BASE64_STANDARD.decode(&ax).is_ok());
    }

    #[test]
    fn fingerprint_and_field() {
        // The default fp key is 32 ASCII characters, i.e. a valid 32-byte (AES-256) key.
        let fp = device_fingerprint("628123456789", AX_FP_KEY);
        assert!(BASE64_STANDARD.decode(&fp).is_ok() && !fp.is_empty());
        // A key that is not 16/24/32 bytes yields nothing.
        assert!(device_fingerprint("628", "tooshort").is_empty());
        let key32 = "0123456789abcdef0123456789abcdef";
        assert!(BASE64_STANDARD.decode(device_fingerprint("628", key32)).is_ok());
        let f = encrypted_field(ENCRYPTED_FIELD_KEY);
        // 16 hex chars of IV at the end.
        assert!(f.len() > 16 && f[f.len() - 16..].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn uuid_shape() {
        let u = uuid();
        assert_eq!(u.len(), 36);
        assert_eq!(u.as_bytes()[14], b'4');
        assert!(matches!(u.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
    }

    #[test]
    fn header_timestamps() {
        let now: jiff::Zoned = "2027-01-01T10:20:30.456+07:00[Asia/Jakarta]".parse().unwrap();
        assert_eq!(header_ts(&now), "2027-01-01T10:20:30.45+07:00");
        assert_eq!(sign_ts(&now), "2027-01-01T10:20:30.456-0700");
    }
}
