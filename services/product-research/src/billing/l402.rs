//! L402 (formerly LSAT): HTTP 402 + macaroon + Lightning invoice.
//!
//! The macaroon is a standard libmacaroons/go-macaroon **v2 binary** macaroon (base64)
//! whose identifier follows the Aperture layout: `u16 version=0 | payment_hash[32] |
//! token_id[32]`. Clients treat it as opaque and send it back as
//! `Authorization: L402 <macaroon>:<preimage-hex>`; we verify the HMAC chain, the
//! caveats, and that sha256(preimage) == payment_hash. No node call is needed on the
//! retry: only the payer can know the preimage.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

fn hmac(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut m = HmacSha256::new_from_slice(key).expect("hmac accepts any key length");
    m.update(msg);
    m.finalize().into_bytes().into()
}

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub const SERVICE: &str = "product-research";

#[derive(Debug, Clone, PartialEq)]
pub struct Macaroon {
    pub location: String,
    pub identifier: Vec<u8>,
    pub caveats: Vec<String>,
    pub signature: [u8; 32],
}

fn put_varint(out: &mut Vec<u8>, mut v: usize) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}
fn put_field(out: &mut Vec<u8>, ty: u8, data: &[u8]) {
    out.push(ty);
    put_varint(out, data.len());
    out.extend_from_slice(data);
}

const F_EOS: u8 = 0;
const F_LOCATION: u8 = 1;
const F_IDENTIFIER: u8 = 2;
const F_VID: u8 = 4;
const F_SIGNATURE: u8 = 6;

impl Macaroon {
    /// Mint with go-macaroon's key derivation: HMAC("macaroons-key-generator", root).
    pub fn mint(
        root_key: &[u8],
        identifier: Vec<u8>,
        location: &str,
        caveats: Vec<String>,
    ) -> Self {
        let derived = hmac(b"macaroons-key-generator", root_key);
        let mut sig = hmac(&derived, &identifier);
        for c in &caveats {
            sig = hmac(&sig, c.as_bytes());
        }
        Macaroon {
            location: location.into(),
            identifier,
            caveats,
            signature: sig,
        }
    }

    pub fn verify_signature(&self, root_key: &[u8]) -> bool {
        let m = Macaroon::mint(
            root_key,
            self.identifier.clone(),
            &self.location,
            self.caveats.clone(),
        );
        ct_eq(&m.signature, &self.signature)
    }

    pub fn encode_v2(&self) -> Vec<u8> {
        let mut out = vec![2u8];
        if !self.location.is_empty() {
            put_field(&mut out, F_LOCATION, self.location.as_bytes());
        }
        put_field(&mut out, F_IDENTIFIER, &self.identifier);
        out.push(F_EOS);
        for c in &self.caveats {
            put_field(&mut out, F_IDENTIFIER, c.as_bytes());
            out.push(F_EOS);
        }
        out.push(F_EOS);
        put_field(&mut out, F_SIGNATURE, &self.signature);
        out
    }

    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.encode_v2())
    }

    pub fn decode_v2(b: &[u8]) -> Result<Self, String> {
        let mut p = 0usize;
        let byte = |p: &mut usize| -> Result<u8, String> {
            let v = *b.get(*p).ok_or("truncated macaroon")?;
            *p += 1;
            Ok(v)
        };
        let field = |p: &mut usize, ty: u8| -> Result<Vec<u8>, String> {
            let mut len = 0usize;
            let mut shift = 0;
            loop {
                let x = *b.get(*p).ok_or("truncated varint")?;
                *p += 1;
                len |= ((x & 0x7f) as usize) << shift;
                if x & 0x80 == 0 {
                    break;
                }
                shift += 7;
                if shift > 28 {
                    return Err("varint too long".into());
                }
            }
            let end = p
                .checked_add(len)
                .filter(|e| *e <= b.len())
                .ok_or("field overruns macaroon")?;
            let _ = ty;
            let v = b[*p..end].to_vec();
            *p = end;
            Ok(v)
        };
        if byte(&mut p)? != 2 {
            return Err("only v2 binary macaroons are supported".into());
        }
        let mut location = String::new();
        let mut t = byte(&mut p)?;
        if t == F_LOCATION {
            location = String::from_utf8_lossy(&field(&mut p, t)?).into_owned();
            t = byte(&mut p)?;
        }
        if t != F_IDENTIFIER {
            return Err("missing identifier".into());
        }
        let identifier = field(&mut p, t)?;
        if byte(&mut p)? != F_EOS {
            return Err("bad header terminator".into());
        }
        let mut caveats = Vec::new();
        loop {
            let t = byte(&mut p)?;
            if t == F_EOS {
                break;
            }
            let mut t = t;
            if t == F_LOCATION {
                field(&mut p, t)?;
                t = byte(&mut p)?;
            }
            if t != F_IDENTIFIER {
                return Err("bad caveat".into());
            }
            let cid = field(&mut p, t)?;
            let mut t = byte(&mut p)?;
            if t == F_VID {
                return Err("third-party caveats are not supported".into());
            }
            while t != F_EOS {
                field(&mut p, t)?;
                t = byte(&mut p)?;
            }
            caveats.push(String::from_utf8(cid).map_err(|_| "caveat is not UTF-8")?);
        }
        if byte(&mut p)? != F_SIGNATURE {
            return Err("missing signature".into());
        }
        let sig = field(&mut p, F_SIGNATURE)?;
        let signature: [u8; 32] = sig.try_into().map_err(|_| "signature must be 32 bytes")?;
        Ok(Macaroon {
            location,
            identifier,
            caveats,
            signature,
        })
    }

    pub fn from_base64(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let raw = STANDARD
            .decode(s)
            .or_else(|_| URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')))
            .map_err(|_| "macaroon is not base64")?;
        Macaroon::decode_v2(&raw)
    }

    /// Aperture identifier: version(0) | payment_hash | token_id.
    pub fn payment_hash(&self) -> Option<[u8; 32]> {
        (self.identifier.len() == 66 && self.identifier[..2] == [0, 0])
            .then(|| self.identifier[2..34].try_into().ok())
            .flatten()
    }
    pub fn token_id(&self) -> Option<&[u8]> {
        (self.identifier.len() == 66).then(|| &self.identifier[34..])
    }
}

pub fn identifier(payment_hash: &[u8; 32], token_id: &[u8; 32]) -> Vec<u8> {
    let mut id = vec![0u8, 0u8];
    id.extend_from_slice(payment_hash);
    id.extend_from_slice(token_id);
    id
}

/// Per-token root key so a leaked token never helps forge another.
pub fn token_root_key(master: &[u8], token_id: &[u8]) -> [u8; 32] {
    hmac(master, token_id)
}

pub fn mint_token(
    master: &[u8],
    payment_hash: [u8; 32],
    endpoint: &str,
    expiry_unix: i64,
) -> Macaroon {
    let token_id: [u8; 32] = crate::db::random_bytes();
    let root = token_root_key(master, &token_id);
    Macaroon::mint(
        &root,
        identifier(&payment_hash, &token_id),
        SERVICE,
        vec![
            format!("services={SERVICE}:0"),
            format!("{SERVICE}_capabilities={endpoint}"),
            format!("{SERVICE}_valid_until={expiry_unix}"),
        ],
    )
}

#[derive(Debug)]
pub struct Verified {
    pub payment_hash: String,
    pub endpoint: String,
}

/// Parse `Authorization: L402 <mac>:<preimage>` (or legacy `LSAT`) and verify it.
pub fn verify_header(master: &[u8], header: &str, now_unix: i64) -> Result<Verified, String> {
    let rest = header
        .strip_prefix("L402 ")
        .or_else(|| header.strip_prefix("LSAT "))
        .ok_or("not an L402 authorization")?;
    let (mac_b64, preimage_hex) = rest
        .trim()
        .rsplit_once(':')
        .ok_or("expected <macaroon>:<preimage>")?;
    let mac = Macaroon::from_base64(mac_b64.split(',').next().unwrap_or(""))?;
    let token_id = mac.token_id().ok_or("unknown macaroon identifier")?;
    let ph = mac
        .payment_hash()
        .ok_or("unknown macaroon identifier version")?;
    if !mac.verify_signature(&token_root_key(master, token_id)) {
        return Err("invalid macaroon signature".into());
    }
    let preimage = hex::decode(preimage_hex.trim()).map_err(|_| "preimage must be hex")?;
    if preimage.len() != 32 || !ct_eq(&Sha256::digest(&preimage), &ph) {
        return Err("preimage does not match the invoice payment hash".into());
    }
    let mut endpoint = String::new();
    let mut service_ok = false;
    for c in &mac.caveats {
        let (k, v) = c.split_once('=').ok_or("malformed caveat")?;
        match k {
            "services" => service_ok = v.split(',').any(|s| s.split(':').next() == Some(SERVICE)),
            k if k == format!("{SERVICE}_capabilities") => endpoint = v.to_string(),
            k if k == format!("{SERVICE}_valid_until") => {
                if v.parse::<i64>().map_err(|_| "bad expiry caveat")? < now_unix {
                    return Err("L402 token expired".into());
                }
            }
            // Unknown first-party caveats must fail closed.
            _ => return Err(format!("unsupported caveat {k}")),
        }
    }
    if !service_ok {
        return Err("macaroon is not valid for this service".into());
    }
    Ok(Verified {
        payment_hash: hex::encode(ph),
        endpoint,
    })
}

pub fn www_authenticate(mac: &Macaroon, bolt11: &str) -> [String; 2] {
    let m = mac.to_base64();
    [
        format!("L402 macaroon=\"{m}\", invoice=\"{bolt11}\""),
        format!("LSAT macaroon=\"{m}\", invoice=\"{bolt11}\""),
    ]
}

// ── BOLT11: just enough to read the payment hash (tag `p`) ─────────────────
const CHARSET: &str = "qpzry9x8gf2tvdw0s3jn54khce6mua7l";

fn polymod(values: &[u8]) -> u32 {
    const G: [u32; 5] = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
    let mut chk: u32 = 1;
    for v in values {
        let b = chk >> 25;
        chk = ((chk & 0x1ffffff) << 5) ^ (*v as u32);
        for (i, g) in G.iter().enumerate() {
            if (b >> i) & 1 == 1 {
                chk ^= g;
            }
        }
    }
    chk
}

pub fn bolt11_payment_hash(invoice: &str) -> Result<[u8; 32], String> {
    let inv = invoice
        .trim()
        .trim_start_matches("lightning:")
        .to_ascii_lowercase();
    let sep = inv.rfind('1').ok_or("not bech32")?;
    let (hrp, data) = (&inv[..sep], &inv[sep + 1..]);
    if !hrp.starts_with("ln") || data.len() < 7 + 104 + 6 {
        return Err("not a BOLT11 invoice".into());
    }
    let words: Vec<u8> = data
        .chars()
        .map(|c| {
            CHARSET
                .find(c)
                .map(|i| i as u8)
                .ok_or("invalid bech32 character")
        })
        .collect::<Result<_, _>>()?;
    let mut exp: Vec<u8> = hrp.bytes().map(|b| b >> 5).collect();
    exp.push(0);
    exp.extend(hrp.bytes().map(|b| b & 31));
    exp.extend_from_slice(&words);
    if polymod(&exp) != 1 {
        return Err("bad bech32 checksum".into());
    }
    let body = &words[7..words.len() - 6 - 104];
    let mut i = 0;
    while i + 3 <= body.len() {
        let tag = body[i];
        let len = (body[i + 1] as usize) * 32 + body[i + 2] as usize;
        let start = i + 3;
        let end = start + len;
        if end > body.len() {
            break;
        }
        if tag == 1 && len == 52 {
            let mut acc: u32 = 0;
            let mut bits = 0;
            let mut out = Vec::with_capacity(33);
            for w in &body[start..end] {
                acc = (acc << 5) | *w as u32;
                bits += 5;
                if bits >= 8 {
                    bits -= 8;
                    out.push((acc >> bits) as u8);
                    acc &= (1 << bits) - 1;
                }
            }
            return out[..32].try_into().map_err(|_| "bad payment hash".into());
        }
        i = end;
    }
    Err("invoice has no payment hash".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macaroon_roundtrip_and_verify() {
        let master = b"0123456789abcdef0123456789abcdef";
        let preimage = [7u8; 32];
        let ph: [u8; 32] = Sha256::digest(preimage).into();
        let mac = mint_token(master, ph, "research", 4_000_000_000);
        let decoded = Macaroon::from_base64(&mac.to_base64()).unwrap();
        assert_eq!(decoded, mac);
        let header = format!("L402 {}:{}", mac.to_base64(), hex::encode(preimage));
        let v = verify_header(master, &header, 1_700_000_000).unwrap();
        assert_eq!(v.endpoint, "research");
        assert_eq!(v.payment_hash, hex::encode(ph));
        // wrong preimage
        let bad = format!("L402 {}:{}", mac.to_base64(), hex::encode([8u8; 32]));
        assert!(verify_header(master, &bad, 0).is_err());
        // expired
        assert!(verify_header(master, &header, 4_000_000_001).is_err());
        // wrong master key
        assert!(verify_header(b"another-master-key-another-master", &header, 0).is_err());
        // tampered caveat
        let mut t = mac.clone();
        t.caveats[1] = "product-research_capabilities=admin".into();
        let h = format!("LSAT {}:{}", t.to_base64(), hex::encode(preimage));
        assert!(
            verify_header(master, &h, 0)
                .unwrap_err()
                .contains("signature")
        );
    }

    #[test]
    fn go_macaroon_compatible_signature() {
        // The signature chain go-macaroon / libmacaroons use: derive the key with
        // HMAC("macaroons-key-generator", root), then HMAC over id, then each caveat.
        let m = Macaroon::mint(b"secret", b"id".to_vec(), "loc", vec!["a=b".into()]);
        let derived = hmac(b"macaroons-key-generator", b"secret");
        let s0 = hmac(&derived, b"id");
        assert_eq!(m.signature, hmac(&s0, b"a=b"));
        assert_eq!(Macaroon::decode_v2(&m.encode_v2()).unwrap(), m);
    }

    #[test]
    fn bolt11_hash_from_spec_example() {
        // BOLT #11 example "Please make a donation of any amount using payment_hash
        // 0001020304050607080900010203040506070809000102030405060708090102".
        let inv = "lnbc1pvjluezsp5zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zygspp5qqqsyqcyq5rqwzqfqqqsyqcyq5rqwzqfqqqsyqcyq5rqwzqfqypqdpl2pkx2ctnv5sxxmmwwd5kgetjypeh2ursdae8g6twvus8g6rfwvs8qun0dfjkxaq9qrsgq357wnc5r2ueh7ck6q93dj32dlqnls087fxdwk8qakdyafkq3yap9us6v52vjjsrvywa6rt52cm9r9zqt8r2t7mlcwspyetp5h2tztugp9lfyql";
        assert_eq!(
            hex::encode(bolt11_payment_hash(inv).unwrap()),
            "0001020304050607080900010203040506070809000102030405060708090102"
        );
        assert!(bolt11_payment_hash("lnbc1notaninvoice").is_err());
    }
}
