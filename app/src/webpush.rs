//! Web Push, pure Rust (no OpenSSL): VAPID (RFC 8292, ES256) and message encryption
//! with "aes128gcm" (RFC 8291 + RFC 8188). Used to notify the humans' phones (the
//! home-screen console app) directly through Apple's / Google's / Mozilla's push services.

use aes_gcm::{Aes128Gcm, KeyInit, aead::Aead};
use anyhow::{Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64U};
use hkdf::Hkdf;
use p256::{
    PublicKey, SecretKey,
    ecdsa::{Signature, SigningKey, signature::Signer},
    elliptic_curve::sec1::ToEncodedPoint,
};
use sha2::Sha256;

/// Record size we declare (one record carries the whole message).
const RS: u32 = 4096;

pub fn b64u(b: &[u8]) -> String {
    B64U.encode(b)
}

pub fn unb64u(s: &str) -> Result<Vec<u8>> {
    B64U.decode(s.trim().trim_end_matches('=')).map_err(|e| anyhow!("bad base64url: {e}"))
}

/// A fresh P-256 key (for VAPID and for each message's ephemeral key).
pub fn new_secret() -> SecretKey {
    loop {
        let b: [u8; 32] = rand::random();
        if let Ok(k) = SecretKey::from_slice(&b) {
            return k;
        }
    }
}

pub fn public_bytes(k: &SecretKey) -> Vec<u8> {
    k.public_key().to_encoded_point(false).as_bytes().to_vec()
}

/// Encrypt `plaintext` for a subscription (`p256dh` = the browser's public key, 65 bytes;
/// `auth` = its 16-byte secret). `sender` and `salt` are random per message; they're
/// parameters so the RFC 8291 test vector can be checked.
pub fn encrypt_with(plaintext: &[u8], p256dh: &[u8], auth: &[u8], sender: &SecretKey, salt: &[u8; 16]) -> Result<Vec<u8>> {
    if auth.len() != 16 {
        bail!("auth secret must be 16 bytes");
    }
    let ua_public = PublicKey::from_sec1_bytes(p256dh).map_err(|_| anyhow!("bad p256dh key"))?;
    let as_public = public_bytes(sender);
    let shared = p256::ecdh::diffie_hellman(sender.to_nonzero_scalar(), ua_public.as_affine());

    // IKM = HKDF(auth, ecdh, "WebPush: info\0" || ua_public || as_public, 32)
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(p256dh);
    key_info.extend_from_slice(&as_public);
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth), &shared.raw_secret_bytes()[..])
        .expand(&key_info, &mut ikm)
        .map_err(|_| anyhow!("hkdf"))?;

    // CEK and nonce from (salt, IKM)
    let hk = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let mut cek = [0u8; 16];
    let mut nonce = [0u8; 12];
    hk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).map_err(|_| anyhow!("hkdf"))?;
    hk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|_| anyhow!("hkdf"))?;

    // One record: plaintext, then the 0x02 "last record" delimiter (no padding).
    let mut record = plaintext.to_vec();
    record.push(2);
    if record.len() + 16 > RS as usize {
        bail!("push message too long");
    }
    let cipher = Aes128Gcm::new_from_slice(&cek).map_err(|_| anyhow!("aes key"))?;
    let ct = cipher.encrypt(nonce.as_slice().into(), record.as_slice()).map_err(|_| anyhow!("encrypt"))?;

    // Header: salt(16) | rs(4) | idlen(1) | keyid(as_public, 65) | ciphertext
    let mut out = Vec::with_capacity(16 + 4 + 1 + 65 + ct.len());
    out.extend_from_slice(salt);
    out.extend_from_slice(&RS.to_be_bytes());
    out.push(as_public.len() as u8);
    out.extend_from_slice(&as_public);
    out.extend_from_slice(&ct);
    Ok(out)
}

pub fn encrypt(plaintext: &[u8], p256dh: &[u8], auth: &[u8]) -> Result<Vec<u8>> {
    let salt: [u8; 16] = rand::random();
    encrypt_with(plaintext, p256dh, auth, &new_secret(), &salt)
}

/// The receiving side (the browser does this). Used by tests.
#[cfg_attr(not(test), allow(dead_code))]
pub fn decrypt(body: &[u8], ua_secret: &SecretKey, auth: &[u8]) -> Result<Vec<u8>> {
    if body.len() < 21 {
        bail!("too short");
    }
    let salt = &body[..16];
    let idlen = body[20] as usize;
    let as_public = &body[21..21 + idlen];
    let ct = &body[21 + idlen..];
    let ua_public = public_bytes(ua_secret);
    let shared = p256::ecdh::diffie_hellman(
        ua_secret.to_nonzero_scalar(),
        PublicKey::from_sec1_bytes(as_public).map_err(|_| anyhow!("bad key"))?.as_affine(),
    );
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(&ua_public);
    key_info.extend_from_slice(as_public);
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth), &shared.raw_secret_bytes()[..]).expand(&key_info, &mut ikm).map_err(|_| anyhow!("hkdf"))?;
    let hk = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let (mut cek, mut nonce) = ([0u8; 16], [0u8; 12]);
    hk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).map_err(|_| anyhow!("hkdf"))?;
    hk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|_| anyhow!("hkdf"))?;
    let mut pt = Aes128Gcm::new_from_slice(&cek)
        .map_err(|_| anyhow!("aes"))?
        .decrypt(nonce.as_slice().into(), ct)
        .map_err(|_| anyhow!("decryption failed"))?;
    while pt.last() == Some(&0) {
        pt.pop();
    }
    if pt.pop() != Some(2) {
        bail!("bad padding delimiter");
    }
    Ok(pt)
}

/// The VAPID `Authorization` header value for a push endpoint (RFC 8292).
pub fn vapid_header(endpoint: &str, key: &SecretKey, subject: &str) -> Result<String> {
    let url = reqwest::Url::parse(endpoint)?;
    let aud = format!("{}://{}", url.scheme(), url.host_str().ok_or_else(|| anyhow!("no host"))?)
        + &url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let exp = crate::proto::now_ms() / 1000 + 12 * 3600;
    let header = b64u(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = b64u(serde_json::json!({"aud": aud, "exp": exp, "sub": subject}).to_string().as_bytes());
    let signing_input = format!("{header}.{claims}");
    let sig: Signature = SigningKey::from(key.clone()).sign(signing_input.as_bytes());
    Ok(format!("vapid t={signing_input}.{}, k={}", b64u(&sig.to_bytes()), b64u(&public_bytes(key))))
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 8291, section 5 (example).
    #[test]
    fn rfc8291_vector() {
        let plaintext = b"When I grow up, I want to be a watermelon";
        let as_private = SecretKey::from_slice(&unb64u("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw").unwrap()).unwrap();
        assert_eq!(
            b64u(&public_bytes(&as_private)),
            "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"
        );
        let ua_private = SecretKey::from_slice(&unb64u("q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94").unwrap()).unwrap();
        let ua_public = unb64u("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4").unwrap();
        assert_eq!(public_bytes(&ua_private), ua_public);
        let auth = unb64u("BTBZMqHH6r4Tts7J_aSIgg").unwrap();
        let salt: [u8; 16] = unb64u("DGv6ra1nlYgDCS1FRnbzlw").unwrap().try_into().unwrap();
        let body = encrypt_with(plaintext, &ua_public, &auth, &as_private, &salt).unwrap();
        assert_eq!(
            b64u(&body),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
        assert_eq!(decrypt(&body, &ua_private, &auth).unwrap(), plaintext);
    }

    #[test]
    fn roundtrip_and_vapid() {
        let ua = new_secret();
        let auth: [u8; 16] = rand::random();
        let body = encrypt(b"hello", &public_bytes(&ua), &auth).unwrap();
        assert_eq!(decrypt(&body, &ua, &auth).unwrap(), b"hello");

        let k = new_secret();
        let h = vapid_header("https://web.push.apple.com/QGuQyavXutnMH", &k, "https://<your-relay>.pages.dev").unwrap();
        let t = h.strip_prefix("vapid t=").unwrap().split(", k=").next().unwrap();
        let parts: Vec<&str> = t.split('.').collect();
        let claims: serde_json::Value = serde_json::from_slice(&unb64u(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://web.push.apple.com");
        use p256::ecdsa::{VerifyingKey, signature::Verifier};
        let sig = Signature::from_slice(&unb64u(parts[2]).unwrap()).unwrap();
        VerifyingKey::from(k.public_key()).verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig).unwrap();
    }
}
