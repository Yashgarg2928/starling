//! Signed messages: a person signs one exact message with a passkey (fingerprint, Face ID or
//! the device PIN, through WebAuthn). The private key never leaves their device's secure
//! hardware, so no agent, script or laptop can make a signature, only check one.
//!
//! What is signed: the message's id, sender, recipient, text, reply and time. Changing any of
//! them, or reusing the signature for another message, breaks it.
//!
//! Keys: a person's first key is trusted when it's added (trust on first use). Every later key
//! must be approved with a signature by one of their trusted keys. A removed key stays blocked,
//! so it can't come back, and removing keys never makes room for a new "first" key.

use anyhow::{Result, anyhow, bail, ensure};
use base64::Engine;
use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

/// A WebAuthn assertion (all base64url): which key, the authenticator data, the client data
/// JSON and the ECDSA signature over authData || sha256(clientData).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Sig {
    pub cred: String,
    pub auth: String,
    pub client: String,
    pub sig: String,
}

/// A person's passkey public key.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SignKey {
    /// Credential id (base64url).
    pub cred: String,
    pub human: String,
    /// P-256 public point, SEC1 uncompressed (base64url).
    pub pubkey: String,
    /// The site the passkey belongs to (e.g. "localhost", or the phone relay's host).
    pub rp_id: String,
    /// Where it was added, e.g. "MacBook (Chrome)".
    pub label: String,
    pub added_at: i64,
    /// Approval by one of the person's trusted keys (none for a first key).
    #[serde(default)]
    pub endorse: Option<Sig>,
}

pub fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

pub fn unb64(s: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s.trim_end_matches('='))
        .map_err(|_| anyhow!("bad base64"))
}

/// The exact bytes a message signature covers.
pub fn msg_payload(id: &str, from: &str, to: &str, body: &str, reply_to: Option<&str>, created_at: i64) -> Vec<u8> {
    serde_json::to_vec(&json!(["starling-sig-v1", id, from, to, body, reply_to.unwrap_or(""), created_at])).unwrap_or_default()
}

/// The exact bytes a key approval covers.
pub fn key_payload(k: &SignKey) -> Vec<u8> {
    serde_json::to_vec(&json!(["starling-key-v1", k.cred, k.human, k.pubkey, k.rp_id])).unwrap_or_default()
}

/// The WebAuthn challenge for a payload.
pub fn challenge(payload: &[u8]) -> String {
    b64(&Sha256::digest(payload))
}

/// P-256 SubjectPublicKeyInfo (from the browser's getPublicKey()) → SEC1 point.
pub fn spki_to_point(spki: &[u8]) -> Result<Vec<u8>> {
    const PREFIX: [u8; 26] = [
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01,
        0x07, 0x03, 0x42, 0x00,
    ];
    ensure!(spki.len() == 91 && spki[..26] == PREFIX && spki[26] == 0x04, "only P-256 passkeys are supported");
    VerifyingKey::from_sec1_bytes(&spki[26..]).map_err(|_| anyhow!("not a valid P-256 key"))?;
    Ok(spki[26..].to_vec())
}

/// Check one assertion by `key` over `payload`: right site, the person was present and
/// verified (fingerprint/face/PIN), the challenge is this payload, and the signature holds.
pub fn verify(sig: &Sig, key: &SignKey, payload: &[u8]) -> Result<()> {
    ensure!(sig.cred == key.cred, "signed with a different key");
    let auth = unb64(&sig.auth)?;
    let client = unb64(&sig.client)?;
    let der = unb64(&sig.sig)?;
    ensure!(auth.len() >= 37, "bad authenticator data");
    ensure!(auth[..32] == Sha256::digest(key.rp_id.as_bytes())[..], "signed for a different site");
    let flags = auth[32];
    ensure!(flags & 0x01 != 0, "the person wasn't present");
    ensure!(flags & 0x04 != 0, "fingerprint, face or PIN wasn't checked");
    let cd: Value = serde_json::from_slice(&client).map_err(|_| anyhow!("bad client data"))?;
    ensure!(cd["type"] == "webauthn.get", "not a signature");
    ensure!(cd["challenge"].as_str() == Some(challenge(payload).as_str()), "signature is for a different message");
    let origin = cd["origin"].as_str().unwrap_or("");
    let host = origin.split("://").nth(1).unwrap_or("").split(['/', ':']).next().unwrap_or("");
    ensure!(host == key.rp_id, "signed on a different site");
    let vk = VerifyingKey::from_sec1_bytes(&unb64(&key.pubkey)?).map_err(|_| anyhow!("bad key"))?;
    let s = Signature::from_der(&der).map_err(|_| anyhow!("bad signature encoding"))?;
    let mut msg = auth.clone();
    msg.extend_from_slice(&Sha256::digest(&client));
    vk.verify(&msg, &s).map_err(|_| anyhow!("signature doesn't match"))
}

/// Which keys are trusted: first keys (`tofu`), then, repeatedly, keys approved by a trusted
/// key of the same person.
pub fn trusted(keys: &[SignKey], tofu: &HashSet<String>) -> Vec<SignKey> {
    let mut ok: Vec<SignKey> = keys.iter().filter(|k| tofu.contains(&k.cred)).cloned().collect();
    loop {
        let mut added = false;
        for k in keys {
            if ok.iter().any(|x| x.cred == k.cred) {
                continue;
            }
            let Some(e) = &k.endorse else { continue };
            if let Some(by) = ok.iter().find(|x| x.cred == e.cred && x.human == k.human)
                && verify(e, by, &key_payload(k)).is_ok()
            {
                ok.push(k.clone());
                added = true;
            }
        }
        if !added {
            return ok;
        }
    }
}

/// Who signed this message (envelope fields + signature), if a trusted key of the sender did.
pub fn signer(trusted: &[SignKey], id: &str, from: &str, to: &str, body: &str, reply_to: Option<&str>, created_at: i64, sig: &Sig) -> Option<String> {
    let human = from.split('@').next()?;
    let key = trusted.iter().find(|k| k.cred == sig.cred && k.human == human)?;
    verify(sig, key, &msg_payload(id, from, to, body, reply_to, created_at)).ok()?;
    Some(human.to_string())
}

/// Basic shape checks for a key someone wants to add.
pub fn check_new_key(k: &SignKey) -> Result<()> {
    if k.cred.is_empty() || k.cred.len() > 1400 || unb64(&k.cred).is_err() {
        bail!("bad key id");
    }
    let p = unb64(&k.pubkey)?;
    VerifyingKey::from_sec1_bytes(&p).map_err(|_| anyhow!("bad key"))?;
    ensure!(!k.rp_id.is_empty() && k.rp_id.len() < 200 && k.rp_id.chars().all(|c| c.is_ascii_alphanumeric() || "-.".contains(c)), "bad site");
    ensure!(k.label.len() < 120, "label too long");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{SigningKey, signature::Signer};

    fn key(sk: &SigningKey, cred: &str, human: &str) -> SignKey {
        SignKey {
            cred: b64(cred.as_bytes()),
            human: human.into(),
            pubkey: b64(sk.verifying_key().to_encoded_point(false).as_bytes()),
            rp_id: "localhost".into(),
            label: "test".into(),
            added_at: 1,
            endorse: None,
        }
    }

    /// What a browser + authenticator would produce.
    fn assert_sig(sk: &SigningKey, k: &SignKey, payload: &[u8], origin: &str, flags: u8) -> Sig {
        let mut auth = Sha256::digest(k.rp_id.as_bytes()).to_vec();
        auth.push(flags);
        auth.extend_from_slice(&[0, 0, 0, 1]);
        let client = serde_json::to_vec(&json!({"type": "webauthn.get", "challenge": challenge(payload), "origin": origin})).unwrap();
        let mut msg = auth.clone();
        msg.extend_from_slice(&Sha256::digest(&client));
        let s: Signature = sk.sign(&msg);
        Sig { cred: k.cred.clone(), auth: b64(&auth), client: b64(&client), sig: b64(s.to_der().as_bytes()) }
    }

    #[test]
    fn signs_and_rejects() {
        let sk = SigningKey::from_slice(&[7u8; 32]).unwrap();
        let k = key(&sk, "c1", "yash");
        let tofu: HashSet<String> = [k.cred.clone()].into();
        let tr = trusted(std::slice::from_ref(&k), &tofu);
        let p = msg_payload("ID1", "yash@mac", "bot@mac", "do it", None, 5);
        let s = assert_sig(&sk, &k, &p, "http://localhost:7777", 0x05);
        assert_eq!(signer(&tr, "ID1", "yash@mac", "bot@mac", "do it", None, 5, &s).as_deref(), Some("yash"));
        // Any change breaks it: text, recipient, id (reuse), sender.
        assert!(signer(&tr, "ID1", "yash@mac", "bot@mac", "do it now", None, 5, &s).is_none());
        assert!(signer(&tr, "ID1", "yash@mac", "other@mac", "do it", None, 5, &s).is_none());
        assert!(signer(&tr, "ID2", "yash@mac", "bot@mac", "do it", None, 5, &s).is_none());
        assert!(signer(&tr, "ID1", "madhvan@mac", "bot@mac", "do it", None, 5, &s).is_none());
        // No fingerprint/PIN check (UV flag), wrong site.
        let s2 = assert_sig(&sk, &k, &p, "http://localhost:7777", 0x01);
        assert!(signer(&tr, "ID1", "yash@mac", "bot@mac", "do it", None, 5, &s2).is_none());
        let s3 = assert_sig(&sk, &k, &p, "https://evil.example", 0x05);
        assert!(signer(&tr, "ID1", "yash@mac", "bot@mac", "do it", None, 5, &s3).is_none());
        // A key nobody trusts signs nothing.
        let other = SigningKey::from_slice(&[9u8; 32]).unwrap();
        let k2 = key(&other, "c2", "yash");
        let s4 = assert_sig(&other, &k2, &p, "http://localhost:7777", 0x05);
        let tr2 = trusted(&[k.clone(), k2.clone()], &tofu);
        assert!(signer(&tr2, "ID1", "yash@mac", "bot@mac", "do it", None, 5, &s4).is_none());
    }

    #[test]
    fn approvals_chain() {
        let a = SigningKey::from_slice(&[3u8; 32]).unwrap();
        let b = SigningKey::from_slice(&[4u8; 32]).unwrap();
        let ka = key(&a, "a", "yash");
        let mut kb = key(&b, "b", "yash");
        let tofu: HashSet<String> = [ka.cred.clone()].into();
        assert_eq!(trusted(&[ka.clone(), kb.clone()], &tofu).len(), 1);
        kb.endorse = Some(assert_sig(&a, &ka, &key_payload(&kb), "http://localhost:7777", 0x05));
        assert_eq!(trusted(&[kb.clone(), ka.clone()], &tofu).len(), 2);
        // Approved by someone else's key: no.
        let mut kc = key(&b, "c", "madhvan");
        kc.endorse = Some(assert_sig(&a, &ka, &key_payload(&kc), "http://localhost:7777", 0x05));
        assert_eq!(trusted(&[ka.clone(), kc], &tofu).len(), 1);
        // SPKI round trip.
        let mut spki = vec![
            0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01,
            0x07, 0x03, 0x42, 0x00,
        ];
        spki.extend_from_slice(a.verifying_key().to_encoded_point(false).as_bytes());
        assert_eq!(b64(&spki_to_point(&spki).unwrap()), ka.pubkey);
    }
}
