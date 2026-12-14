//! Identifiers and the only "credentials" the service knows about.
//!
//! * Account number: 16 random digits (≈53 bits), shown as `1234 5678 9012 3456`.
//!   It is the whole login: no email, no password. Stored only as
//!   Argon2id(digits, secret = ACCOUNT_PEPPER): a database dump alone cannot be used
//!   to log in (the pepper lives in a separate Kubernetes secret), and even with
//!   the pepper, trying all 10^16 numbers costs ~10^16 memory-hard hashes.
//!   The salt is fixed on purpose: lookups must be deterministic, and the pepper
//!   already makes the hashes unique to this deployment.
//! * API key: `bk_` + 32 random bytes (hex). Stored as SHA-256 (high entropy, so no
//!   pepper needed). Optional per-service scopes.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("OS RNG unavailable");
    b
}

pub fn random_id(prefix: &str) -> String {
    format!("{prefix}{}", hex::encode(random_bytes::<12>()))
}

/// 16 uniformly random digits; the first is never 0 so the number never looks short.
pub fn new_account_number() -> String {
    let mut out = String::with_capacity(16);
    while out.len() < 16 {
        // Rejection sampling: bytes >= 250 would bias the digit distribution.
        for b in random_bytes::<32>() {
            if b >= 250 || out.len() >= 16 {
                continue;
            }
            let d = b % 10;
            if out.is_empty() && d == 0 {
                continue;
            }
            out.push(char::from(b'0' + d));
        }
    }
    out
}

/// Accepts `1234 5678 9012 3456`, `1234-5678-…`, or plain digits.
pub fn normalize_account_number(s: &str) -> Option<String> {
    let digits: String = s
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '\u{a0}'))
        .collect();
    (digits.len() == 16 && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

pub fn format_account_number(d: &str) -> String {
    d.as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Argon2id cost: 8 MiB, 3 passes. ~20-40 ms in release builds; callers bound
/// concurrency (see Db) so the pod stays inside its memory limit.
const ARGON_M_KIB: u32 = 8 * 1024;
const ARGON_T: u32 = 3;

pub fn account_hash(pepper: &[u8], digits: &str) -> Vec<u8> {
    use argon2::{Algorithm, Argon2, Params, Version};
    let params = Params::new(ARGON_M_KIB, ARGON_T, 1, Some(32)).expect("argon2 params");
    let a = Argon2::new_with_secret(pepper, Algorithm::Argon2id, Version::V0x13, params)
        .expect("argon2 secret");
    let mut out = vec![0u8; 32];
    a.hash_password_into(digits.as_bytes(), b"billing-account-number-v1", &mut out)
        .expect("argon2 hash");
    out
}

pub fn new_api_key() -> String {
    format!("bk_{}", hex::encode(random_bytes::<32>()))
}

pub fn is_api_key(s: &str) -> bool {
    s.len() == 67 && s.starts_with("bk_") && s[3..].bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn sha256(data: &[u8]) -> Vec<u8> {
    Sha256::digest(data).to_vec()
}

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn hmac_bytes(key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("hmac key");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().to_vec()
}

pub fn hmac_hex(key: &[u8], parts: &[&[u8]]) -> String {
    hex::encode(hmac_bytes(key, parts))
}

/// What a caller presented: an account number (all services) or an API key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credential {
    Account(String),
    ApiKey(String),
}

pub fn parse_credential(s: &str) -> Option<Credential> {
    let s = s.trim();
    if is_api_key(s) {
        Some(Credential::ApiKey(s.to_string()))
    } else {
        normalize_account_number(s).map(Credential::Account)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_numbers() {
        for _ in 0..200 {
            let n = new_account_number();
            assert_eq!(n.len(), 16);
            assert!(!n.starts_with('0'));
            let f = format_account_number(&n);
            assert_eq!(f.len(), 19);
            assert_eq!(normalize_account_number(&f).as_deref(), Some(n.as_str()));
        }
        assert!(normalize_account_number("1234 5678").is_none());
        assert!(normalize_account_number("1234-5678-9012-345a").is_none());
        assert_eq!(
            normalize_account_number("1234-5678-9012-3456").as_deref(),
            Some("1234567890123456")
        );
    }

    #[test]
    fn credentials() {
        let k = new_api_key();
        assert_eq!(parse_credential(&k), Some(Credential::ApiKey(k.clone())));
        assert_eq!(
            parse_credential(" 1234 5678 9012 3456 "),
            Some(Credential::Account("1234567890123456".into()))
        );
        assert_eq!(parse_credential("bk_short"), None);
        assert_eq!(parse_credential("hello"), None);
    }

    #[test]
    fn hashes_depend_on_pepper() {
        assert_ne!(account_hash(b"a", "1"), account_hash(b"b", "1"));
        assert!(ct_eq(&sha256(b"x"), &sha256(b"x")));
        assert!(!ct_eq(b"ab", b"abc"));
    }
}
