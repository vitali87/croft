//! Zero-knowledge end-to-end encryption shared between `croft daemon` (Rust `ring`)
//! and the browser client (WebCrypto `crypto.subtle`).
//!
//! Every primitive chosen here is natively supported in both `ring` 0.17 and modern
//! browsers' `crypto.subtle` with zero third-party JS crypto dependencies:
//! - Vault key derivation: `PBKDF2-HMAC-SHA256` (600,000 iterations)
//! - Machine attestation: `HMAC-SHA256` under the User Vault Key (`UVK`)
//! - Machine identity signing: `Ed25519`
//! - Per-stream / per-snapshot key exchange: ephemeral `X25519` + `HKDF-SHA256`
//! - Frame AEAD: `AES-256-GCM` with directional monotonic sequence nonces

use std::num::NonZeroU32;

use anyhow::{Context, Result, bail};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey};
use ring::hkdf::{self, HKDF_SHA256};
use ring::hmac;
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};

/// PBKDF2 iteration count matching OWASP 2023+ recommendation for HMAC-SHA256.
pub const VAULT_PBKDF2_ITERATIONS: u32 = 600_000;

/// Inner frame type tags carried inside encrypted stream payloads.
pub const INNER_BYTES: u8 = 0;
pub const INNER_CONTROL: u8 = 1;

/// Direction tags embedded in both nonces and AAD to separate keystreams cleanly.
pub const DIR_M2B: u8 = 1;
pub const DIR_B2M: u8 = 2;

/// Derive the 256-bit User Vault Key (`UVK`) from a user passphrase and per-user salt.
pub fn derive_vault_key(passphrase: &str, salt: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(VAULT_PBKDF2_ITERATIONS).unwrap(),
        salt,
        passphrase.as_bytes(),
        &mut out,
    );
    out
}

/// Generate a fresh Ed25519 machine identity keypair: `(pkcs8_bytes, raw_32b_pub)`.
pub fn generate_ed25519_keypair() -> Result<(Vec<u8>, [u8; 32])> {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
        .map_err(|_| anyhow::anyhow!("generating Ed25519 keypair"))?;
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
        .map_err(|_| anyhow::anyhow!("parsing generated Ed25519 keypair"))?;
    let pub_bytes: [u8; 32] = pair
        .public_key()
        .as_ref()
        .try_into()
        .map_err(|_| anyhow::anyhow!("unexpected Ed25519 public key length"))?;
    Ok((pkcs8.as_ref().to_vec(), pub_bytes))
}

/// Authenticate `(machine_id, ed25519_pub)` under the User Vault Key so the browser
/// can verify the machine's public key without trusting the relay server.
pub fn compute_machine_attest(uvk: &[u8; 32], machine_id: &str, ed25519_pub: &[u8]) -> [u8; 32] {
    let key = hmac::Key::new(hmac::HMAC_SHA256, uvk);
    let mut msg = Vec::with_capacity(20 + machine_id.len() + ed25519_pub.len());
    msg.extend_from_slice(b"croft-machine-v1:");
    msg.extend_from_slice(machine_id.as_bytes());
    msg.push(b':');
    msg.extend_from_slice(ed25519_pub);
    let tag = hmac::sign(&key, &msg);
    tag.as_ref().try_into().unwrap()
}

/// Maximum clock skew tolerated on owner-authenticated control requests.
pub const REQUEST_MAX_SKEW_SECS: u64 = 300;

/// Returns true if `ts_unix` is within [`REQUEST_MAX_SKEW_SECS`] of `now_unix`.
pub fn verify_fresh_timestamp(ts_unix: u64, now_unix: u64) -> bool {
    now_unix.abs_diff(ts_unix) <= REQUEST_MAX_SKEW_SECS
}

/// Sign an `open_stream` request binding the browser's ephemeral X25519 public
/// key, target machine, instance, and timestamp under `UVK`.
#[allow(dead_code)]
pub fn sign_open_stream_auth(
    uvk: &[u8; 32],
    machine_id: &str,
    instance_id: &str,
    browser_pub: &[u8],
    ts_unix: u64,
) -> [u8; 32] {
    let key = hmac::Key::new(hmac::HMAC_SHA256, uvk);
    let msg = build_open_stream_auth_msg(machine_id, instance_id, browser_pub, ts_unix);
    hmac::sign(&key, &msg).as_ref().try_into().unwrap()
}

/// Verify an owner-authenticated `open_stream` request so a compromised relay
/// cannot substitute its own X25519 key to read or control a session.
pub fn verify_open_stream_auth(
    uvk: &[u8; 32],
    machine_id: &str,
    instance_id: &str,
    browser_pub: &[u8],
    ts_unix: u64,
    mac_bytes: &[u8],
) -> bool {
    let key = hmac::Key::new(hmac::HMAC_SHA256, uvk);
    let msg = build_open_stream_auth_msg(machine_id, instance_id, browser_pub, ts_unix);
    hmac::verify(&key, &msg, mac_bytes).is_ok()
}

fn build_open_stream_auth_msg(
    machine_id: &str,
    instance_id: &str,
    browser_pub: &[u8],
    ts_unix: u64,
) -> Vec<u8> {
    let mut msg =
        Vec::with_capacity(16 + machine_id.len() + instance_id.len() + browser_pub.len() + 8);
    msg.extend_from_slice(b"croft-open-v1:");
    msg.extend_from_slice(machine_id.as_bytes());
    msg.push(b':');
    msg.extend_from_slice(instance_id.as_bytes());
    msg.push(b':');
    msg.extend_from_slice(browser_pub);
    msg.push(b':');
    msg.extend_from_slice(&ts_unix.to_be_bytes());
    msg
}

/// Sign a `snapshot_req` binding the browser's ephemeral X25519 public key,
/// target machine, instance, request ID, and timestamp under `UVK`.
#[allow(dead_code)]
pub fn sign_snapshot_req_auth(
    uvk: &[u8; 32],
    machine_id: &str,
    instance_id: &str,
    req_id: &str,
    browser_pub: &[u8],
    ts_unix: u64,
) -> [u8; 32] {
    let key = hmac::Key::new(hmac::HMAC_SHA256, uvk);
    let msg = build_snapshot_auth_msg(machine_id, instance_id, req_id, browser_pub, ts_unix);
    hmac::sign(&key, &msg).as_ref().try_into().unwrap()
}

/// Verify an owner-authenticated `snapshot_req` before exposing screen data.
pub fn verify_snapshot_req_auth(
    uvk: &[u8; 32],
    machine_id: &str,
    instance_id: &str,
    req_id: &str,
    browser_pub: &[u8],
    ts_unix: u64,
    mac_bytes: &[u8],
) -> bool {
    let key = hmac::Key::new(hmac::HMAC_SHA256, uvk);
    let msg = build_snapshot_auth_msg(machine_id, instance_id, req_id, browser_pub, ts_unix);
    hmac::verify(&key, &msg, mac_bytes).is_ok()
}

fn build_snapshot_auth_msg(
    machine_id: &str,
    instance_id: &str,
    req_id: &str,
    browser_pub: &[u8],
    ts_unix: u64,
) -> Vec<u8> {
    let mut msg = Vec::with_capacity(
        18 + machine_id.len() + instance_id.len() + req_id.len() + browser_pub.len() + 8,
    );
    msg.extend_from_slice(b"croft-snap-v1:");
    msg.extend_from_slice(machine_id.as_bytes());
    msg.push(b':');
    msg.extend_from_slice(instance_id.as_bytes());
    msg.push(b':');
    msg.extend_from_slice(req_id.as_bytes());
    msg.push(b':');
    msg.extend_from_slice(browser_pub);
    msg.push(b':');
    msg.extend_from_slice(&ts_unix.to_be_bytes());
    msg
}

/// Verify an owner-authenticated remote quit request signed under `UVK` with
/// freshness timestamp `ts_unix`.
pub fn verify_quit_mac(
    uvk: &[u8; 32],
    machine_id: &str,
    instance_id: &str,
    req_id: &str,
    ts_unix: u64,
    mac_bytes: &[u8],
) -> bool {
    let key = hmac::Key::new(hmac::HMAC_SHA256, uvk);
    let mut msg = Vec::with_capacity(28 + machine_id.len() + instance_id.len() + req_id.len());
    msg.extend_from_slice(b"croft-quit-v2:");
    msg.extend_from_slice(machine_id.as_bytes());
    msg.push(b':');
    msg.extend_from_slice(instance_id.as_bytes());
    msg.push(b':');
    msg.extend_from_slice(req_id.as_bytes());
    msg.push(b':');
    msg.extend_from_slice(&ts_unix.to_be_bytes());
    hmac::verify(&key, &msg, mac_bytes).is_ok()
}

/// Encrypt instance metadata JSON under `UVK` with AES-256-GCM: `[12B nonce][ciphertext || 16B tag]`.
pub fn encrypt_metadata(uvk: &[u8; 32], instance_id: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
    let rng = SystemRandom::new();
    let mut nonce_bytes = [0u8; 12];
    rng.fill(&mut nonce_bytes)
        .map_err(|_| anyhow::anyhow!("RNG failed"))?;
    let key = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, uvk).map_err(|_| anyhow::anyhow!("AES key init failed"))?,
    );
    let mut aad_bytes = Vec::with_capacity(14 + instance_id.len());
    aad_bytes.extend_from_slice(b"croft-meta-v1:");
    aad_bytes.extend_from_slice(instance_id.as_bytes());
    let mut buf = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(&aad_bytes),
        &mut buf,
    )
    .map_err(|_| anyhow::anyhow!("metadata encryption failed"))?;
    let mut out = Vec::with_capacity(12 + buf.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&buf);
    Ok(out)
}

/// Decrypt an instance metadata blob produced by [`encrypt_metadata`].
#[allow(dead_code)]
pub fn decrypt_metadata(uvk: &[u8; 32], instance_id: &str, blob: &[u8]) -> Result<Vec<u8>> {
    if blob.len() < 12 + 16 {
        bail!("metadata ciphertext too short");
    }
    let nonce_bytes: [u8; 12] = blob[..12].try_into().unwrap();
    let key = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, uvk).map_err(|_| anyhow::anyhow!("AES key init failed"))?,
    );
    let mut aad_bytes = Vec::with_capacity(14 + instance_id.len());
    aad_bytes.extend_from_slice(b"croft-meta-v1:");
    aad_bytes.extend_from_slice(instance_id.as_bytes());
    let mut buf = blob[12..].to_vec();
    let plain = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(&aad_bytes),
            &mut buf,
        )
        .map_err(|_| anyhow::anyhow!("metadata decryption failed"))?;
    Ok(plain.to_vec())
}

/// HKDF output length token for 32-byte AES-256 keys.
struct KeyLen32;
impl hkdf::KeyType for KeyLen32 {
    fn len(&self) -> usize {
        32
    }
}

fn expand_key(prk: &hkdf::Prk, info: &[u8]) -> Result<[u8; 32]> {
    let info_slices = [info];
    let okm = prk
        .expand(&info_slices, KeyLen32)
        .map_err(|_| anyhow::anyhow!("HKDF expand failed"))?;
    let mut key = [0u8; 32];
    okm.fill(&mut key)
        .map_err(|_| anyhow::anyhow!("HKDF fill failed"))?;
    Ok(key)
}

fn build_stream_transcript(
    stream_id: u32,
    machine_pub: &[u8; 32],
    browser_pub: &[u8; 32],
) -> Vec<u8> {
    let mut t = Vec::with_capacity(15 + 4 + 32 + 32);
    t.extend_from_slice(b"croft-stream-v1");
    t.extend_from_slice(&stream_id.to_be_bytes());
    t.extend_from_slice(machine_pub);
    t.extend_from_slice(browser_pub);
    t
}

fn build_snapshot_transcript(
    req_id: &str,
    machine_pub: &[u8; 32],
    browser_pub: &[u8; 32],
) -> Vec<u8> {
    let mut t = Vec::with_capacity(17 + req_id.len() + 32 + 32);
    t.extend_from_slice(b"croft-snapshot-v1");
    t.extend_from_slice(req_id.as_bytes());
    t.extend_from_slice(machine_pub);
    t.extend_from_slice(browser_pub);
    t
}

fn make_nonce(dir: u8, seq: u64) -> Nonce {
    let mut n = [0u8; 12];
    n[3] = dir;
    n[4..12].copy_from_slice(&seq.to_be_bytes());
    Nonce::assume_unique_for_key(n)
}

fn make_aad(stream_id: u32, seq: u64, dir: u8) -> [u8; 13] {
    let mut aad = [0u8; 13];
    aad[0..4].copy_from_slice(&stream_id.to_be_bytes());
    aad[4..12].copy_from_slice(&seq.to_be_bytes());
    aad[12] = dir;
    aad
}

/// Bidirectional E2E cipher for one multiplexed stream (`stream_id`).
pub struct StreamCipher {
    stream_id: u32,
    tx_key: LessSafeKey,
    rx_key: LessSafeKey,
    tx_seq: u64,
    rx_highest: Option<u64>,
}

/// Public handshake reply returned to the browser in `stream_ready`.
pub struct StreamHandshakeReply {
    pub machine_ephemeral_pub: [u8; 32],
    pub signature: [u8; 64],
}

impl StreamCipher {
    /// Machine-side handshake: given the browser's ephemeral X25519 public key,
    /// generate our ephemeral keypair, sign the transcript with the machine's
    /// Ed25519 identity key, and derive directional AES-256-GCM keys.
    pub fn accept_as_machine(
        stream_id: u32,
        browser_pub: &[u8],
        identity_pkcs8: &[u8],
    ) -> Result<(Self, StreamHandshakeReply)> {
        let browser_pub: [u8; 32] = browser_pub
            .try_into()
            .map_err(|_| anyhow::anyhow!("browser X25519 pubkey must be 32 bytes"))?;
        let id_key = Ed25519KeyPair::from_pkcs8(identity_pkcs8)
            .map_err(|_| anyhow::anyhow!("invalid Ed25519 identity key"))?;
        let rng = SystemRandom::new();
        let priv_key = EphemeralPrivateKey::generate(&agreement::X25519, &rng)
            .map_err(|_| anyhow::anyhow!("X25519 keygen failed"))?;
        let machine_pub: [u8; 32] = priv_key
            .compute_public_key()
            .map_err(|_| anyhow::anyhow!("X25519 pubkey failed"))?
            .as_ref()
            .try_into()
            .unwrap();
        let transcript = build_stream_transcript(stream_id, &machine_pub, &browser_pub);
        let sig: [u8; 64] = id_key.sign(&transcript).as_ref().try_into().unwrap();

        let shared = agreement::agree_ephemeral(
            priv_key,
            &UnparsedPublicKey::new(&agreement::X25519, &browser_pub),
            |secret| Ok::<Vec<u8>, anyhow::Error>(secret.to_vec()),
        )
        .map_err(|_| anyhow::anyhow!("X25519 agreement failed"))??;

        let mut salt = Vec::with_capacity(20);
        salt.extend_from_slice(b"croft-stream-v1:");
        salt.extend_from_slice(&stream_id.to_be_bytes());
        let prk = hkdf::Salt::new(HKDF_SHA256, &salt).extract(&shared);
        let m2b = expand_key(&prk, b"m2b")?;
        let b2m = expand_key(&prk, b"b2m")?;

        let cipher = Self {
            stream_id,
            tx_key: LessSafeKey::new(
                UnboundKey::new(&AES_256_GCM, &m2b)
                    .map_err(|_| anyhow::anyhow!("m2b key init failed"))?,
            ),
            rx_key: LessSafeKey::new(
                UnboundKey::new(&AES_256_GCM, &b2m)
                    .map_err(|_| anyhow::anyhow!("b2m key init failed"))?,
            ),
            tx_seq: 0,
            rx_highest: None,
        };
        Ok((
            cipher,
            StreamHandshakeReply {
                machine_ephemeral_pub: machine_pub,
                signature: sig,
            },
        ))
    }

    /// Seal one outbound machine→browser frame into the wire binary layout:
    /// `[stream_id: u32 be][seq: u64 be][ciphertext || 16B tag]`.
    pub fn seal_m2b(&mut self, inner_kind: u8, payload: &[u8]) -> Result<Vec<u8>> {
        let seq = self.tx_seq;
        self.tx_seq = self
            .tx_seq
            .checked_add(1)
            .context("stream sequence counter exhausted")?;
        let mut buf = Vec::with_capacity(1 + payload.len() + 16);
        buf.push(inner_kind);
        buf.extend_from_slice(payload);
        let aad = make_aad(self.stream_id, seq, DIR_M2B);
        self.tx_key
            .seal_in_place_append_tag(make_nonce(DIR_M2B, seq), Aad::from(&aad), &mut buf)
            .map_err(|_| anyhow::anyhow!("stream seal failed"))?;
        let mut wire = Vec::with_capacity(12 + buf.len());
        wire.extend_from_slice(&self.stream_id.to_be_bytes());
        wire.extend_from_slice(&seq.to_be_bytes());
        wire.extend_from_slice(&buf);
        Ok(wire)
    }

    /// Open an inbound browser→machine binary wire frame (after stripping the
    /// leading 4-byte `stream_id` or passing the whole wire frame).
    pub fn open_b2m(&mut self, wire: &[u8]) -> Result<(u8, Vec<u8>)> {
        if wire.len() < 12 + 1 + 16 {
            bail!("encrypted stream frame too short");
        }
        let sid = u32::from_be_bytes(wire[0..4].try_into().unwrap());
        if sid != self.stream_id {
            bail!("stream_id mismatch: got {sid}, expected {}", self.stream_id);
        }
        let seq = u64::from_be_bytes(wire[4..12].try_into().unwrap());
        if self.rx_highest.is_some_and(|hi| seq <= hi) {
            bail!("replayed or out-of-order stream frame seq={seq}");
        }
        let aad = make_aad(self.stream_id, seq, DIR_B2M);
        let mut buf = wire[12..].to_vec();
        let plain = self
            .rx_key
            .open_in_place(make_nonce(DIR_B2M, seq), Aad::from(&aad), &mut buf)
            .map_err(|_| anyhow::anyhow!("stream decrypt/auth failed"))?;
        if plain.is_empty() {
            bail!("empty decrypted payload");
        }
        self.rx_highest = Some(seq);
        Ok((plain[0], plain[1..].to_vec()))
    }
}

/// Encrypted one-shot snapshot response for hover previews.
pub struct EncryptedSnapshot {
    pub machine_ephemeral_pub: [u8; 32],
    pub signature: [u8; 64],
    pub ciphertext: Vec<u8>,
}

/// Encrypt a hover-preview snapshot for a browser's ephemeral X25519 key.
pub fn encrypt_snapshot(
    req_id: &str,
    browser_pub: &[u8],
    identity_pkcs8: &[u8],
    plaintext: &[u8],
) -> Result<EncryptedSnapshot> {
    let browser_pub: [u8; 32] = browser_pub
        .try_into()
        .map_err(|_| anyhow::anyhow!("browser X25519 pubkey must be 32 bytes"))?;
    let id_key = Ed25519KeyPair::from_pkcs8(identity_pkcs8)
        .map_err(|_| anyhow::anyhow!("invalid Ed25519 identity key"))?;
    let rng = SystemRandom::new();
    let priv_key = EphemeralPrivateKey::generate(&agreement::X25519, &rng)
        .map_err(|_| anyhow::anyhow!("X25519 keygen failed"))?;
    let machine_pub: [u8; 32] = priv_key
        .compute_public_key()
        .map_err(|_| anyhow::anyhow!("X25519 pubkey failed"))?
        .as_ref()
        .try_into()
        .unwrap();
    let transcript = build_snapshot_transcript(req_id, &machine_pub, &browser_pub);
    let sig: [u8; 64] = id_key.sign(&transcript).as_ref().try_into().unwrap();

    let shared = agreement::agree_ephemeral(
        priv_key,
        &UnparsedPublicKey::new(&agreement::X25519, &browser_pub),
        |secret| Ok::<Vec<u8>, anyhow::Error>(secret.to_vec()),
    )
    .map_err(|_| anyhow::anyhow!("X25519 agreement failed"))??;

    let mut salt = Vec::with_capacity(18 + req_id.len());
    salt.extend_from_slice(b"croft-snapshot-v1:");
    salt.extend_from_slice(req_id.as_bytes());
    let prk = hkdf::Salt::new(HKDF_SHA256, &salt).extract(&shared);
    let key_bytes = expand_key(&prk, b"snapshot")?;
    let key = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &key_bytes)
            .map_err(|_| anyhow::anyhow!("snapshot key init failed"))?,
    );
    let mut buf = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key([0u8; 12]),
        Aad::from(req_id.as_bytes()),
        &mut buf,
    )
    .map_err(|_| anyhow::anyhow!("snapshot seal failed"))?;
    Ok(EncryptedSnapshot {
        machine_ephemeral_pub: machine_pub,
        signature: sig,
        ciphertext: buf,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ED25519, UnparsedPublicKey as SigPubKey};

    #[test]
    fn metadata_round_trip_and_aad_binding() {
        let salt = ring::rand::generate::<[u8; 16]>(&SystemRandom::new())
            .unwrap()
            .expose();
        let uvk = derive_vault_key("correct horse battery staple", &salt);
        assert_eq!(uvk, derive_vault_key("correct horse battery staple", &salt));
        let blob = encrypt_metadata(&uvk, "inst-a", br#"{"name":"croft-4"}"#).unwrap();
        let back = decrypt_metadata(&uvk, "inst-a", &blob).unwrap();
        assert_eq!(back, br#"{"name":"croft-4"}"#);
        assert!(
            decrypt_metadata(&uvk, "inst-b", &blob).is_err(),
            "AAD must bind ciphertext to instance_id"
        );
    }

    #[test]
    fn machine_attest_is_deterministic_and_binds_machine_id_and_pubkey() {
        let uvk = [7u8; 32];
        let (_pkcs8, pub_a) = generate_ed25519_keypair().unwrap();
        let (_pkcs8_b, pub_b) = generate_ed25519_keypair().unwrap();
        let a1 = compute_machine_attest(&uvk, "m1", &pub_a);
        let a2 = compute_machine_attest(&uvk, "m1", &pub_a);
        assert_eq!(a1, a2);
        assert_ne!(a1, compute_machine_attest(&uvk, "m2", &pub_a));
        assert_ne!(a1, compute_machine_attest(&uvk, "m1", &pub_b));
    }

    #[test]
    fn quit_mac_verifies_exact_parameters_only() {
        let uvk = [9u8; 32];
        let ts = 1_750_000_000u64;
        let key = hmac::Key::new(hmac::HMAC_SHA256, &uvk);
        let mut msg = b"croft-quit-v2:m1:inst1:req1:".to_vec();
        msg.extend_from_slice(&ts.to_be_bytes());
        let tag = hmac::sign(&key, &msg);
        assert!(verify_quit_mac(
            &uvk,
            "m1",
            "inst1",
            "req1",
            ts,
            tag.as_ref()
        ));
        assert!(!verify_quit_mac(
            &uvk,
            "m1",
            "inst2",
            "req1",
            ts,
            tag.as_ref()
        ));
        assert!(!verify_quit_mac(
            &uvk,
            "m1",
            "inst1",
            "req2",
            ts,
            tag.as_ref()
        ));
        assert!(!verify_quit_mac(
            &uvk,
            "m1",
            "inst1",
            "req1",
            ts + 1,
            tag.as_ref()
        ));
    }

    #[test]
    fn browser_request_auth_binds_key_target_and_freshness() {
        let uvk = [42u8; 32];
        let pub_a = [1u8; 32];
        let pub_b = [2u8; 32];
        let ts = 1_750_000_123u64;

        let open_mac = sign_open_stream_auth(&uvk, "m1", "inst1", &pub_a, ts);
        assert!(verify_open_stream_auth(
            &uvk, "m1", "inst1", &pub_a, ts, &open_mac
        ));
        assert!(!verify_open_stream_auth(
            &uvk, "m1", "inst1", &pub_b, ts, &open_mac
        ));
        assert!(!verify_open_stream_auth(
            &uvk, "m1", "inst2", &pub_a, ts, &open_mac
        ));
        assert!(!verify_open_stream_auth(
            &uvk,
            "m1",
            "inst1",
            &pub_a,
            ts + 1,
            &open_mac
        ));

        let snap_mac = sign_snapshot_req_auth(&uvk, "m1", "inst1", "req-9", &pub_a, ts);
        assert!(verify_snapshot_req_auth(
            &uvk, "m1", "inst1", "req-9", &pub_a, ts, &snap_mac
        ));
        assert!(!verify_snapshot_req_auth(
            &uvk, "m1", "inst1", "req-X", &pub_a, ts, &snap_mac
        ));
        assert!(!verify_snapshot_req_auth(
            &uvk, "m1", "inst1", "req-9", &pub_b, ts, &snap_mac
        ));

        assert!(verify_fresh_timestamp(ts, ts + REQUEST_MAX_SKEW_SECS));
        assert!(!verify_fresh_timestamp(ts, ts + REQUEST_MAX_SKEW_SECS + 1));
    }

    #[test]
    fn stream_handshake_and_bidirectional_aead_round_trip() {
        let (pkcs8, id_pub) = generate_ed25519_keypair().unwrap();
        let rng = SystemRandom::new();
        let browser_priv = EphemeralPrivateKey::generate(&agreement::X25519, &rng).unwrap();
        let browser_pub: [u8; 32] = browser_priv
            .compute_public_key()
            .unwrap()
            .as_ref()
            .try_into()
            .unwrap();

        let (mut machine_cipher, reply) =
            StreamCipher::accept_as_machine(42, &browser_pub, &pkcs8).unwrap();

        // Browser verifies Ed25519 signature over transcript.
        let transcript = build_stream_transcript(42, &reply.machine_ephemeral_pub, &browser_pub);
        SigPubKey::new(&ED25519, &id_pub)
            .verify(&transcript, &reply.signature)
            .expect("valid Ed25519 handshake signature");

        // Browser derives the same directional keys.
        let shared = agreement::agree_ephemeral(
            browser_priv,
            &UnparsedPublicKey::new(&agreement::X25519, &reply.machine_ephemeral_pub),
            |s| Ok::<Vec<u8>, anyhow::Error>(s.to_vec()),
        )
        .unwrap()
        .unwrap();
        let mut salt = b"croft-stream-v1:".to_vec();
        salt.extend_from_slice(&42u32.to_be_bytes());
        let prk = hkdf::Salt::new(HKDF_SHA256, &salt).extract(&shared);
        let m2b_key = LessSafeKey::new(
            UnboundKey::new(&AES_256_GCM, &expand_key(&prk, b"m2b").unwrap()).unwrap(),
        );
        let b2m_key = LessSafeKey::new(
            UnboundKey::new(&AES_256_GCM, &expand_key(&prk, b"b2m").unwrap()).unwrap(),
        );

        // Machine -> Browser
        let wire_m2b = machine_cipher
            .seal_m2b(INNER_BYTES, b"hello screen")
            .unwrap();
        let seq = u64::from_be_bytes(wire_m2b[4..12].try_into().unwrap());
        assert_eq!(seq, 0);
        let mut ct = wire_m2b[12..].to_vec();
        let plain = m2b_key
            .open_in_place(
                make_nonce(DIR_M2B, seq),
                Aad::from(&make_aad(42, seq, DIR_M2B)),
                &mut ct,
            )
            .unwrap();
        assert_eq!(plain[0], INNER_BYTES);
        assert_eq!(&plain[1..], b"hello screen");

        // Browser -> Machine
        let mut b_buf = vec![INNER_CONTROL];
        b_buf.extend_from_slice(br#"{"t":"resize","cols":100,"rows":30}"#);
        b2m_key
            .seal_in_place_append_tag(
                make_nonce(DIR_B2M, 0),
                Aad::from(&make_aad(42, 0, DIR_B2M)),
                &mut b_buf,
            )
            .unwrap();
        let mut wire_b2m = Vec::new();
        wire_b2m.extend_from_slice(&42u32.to_be_bytes());
        wire_b2m.extend_from_slice(&0u64.to_be_bytes());
        wire_b2m.extend_from_slice(&b_buf);

        let (kind, payload) = machine_cipher.open_b2m(&wire_b2m).unwrap();
        assert_eq!(kind, INNER_CONTROL);
        assert_eq!(payload, br#"{"t":"resize","cols":100,"rows":30}"#);
        // Replay rejected.
        assert!(machine_cipher.open_b2m(&wire_b2m).is_err());
    }
}
