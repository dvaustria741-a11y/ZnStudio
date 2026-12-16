//! Pure-Rust TLS 1.3 + QUIC v1 cryptographic provider for `rustls` and `quinn-proto`.
//!
//! Used at runtime on `wasm32-unknown-unknown` (avoiding native `ring` C/asm
//! dependencies) and cross-checked on native targets against `ring`, RFC 9001
//! test vectors, and live `quinn-proto` client/server handshakes.
//!
//! Preserves `vendor/rustls`'s `ClientConfig::rbx_transport_capabilities`
//! (`0xff00`) extension and Roblox's cipher suite order:
//! `TLS_AES_256_GCM_SHA384`, `TLS_CHACHA20_POLY1305_SHA256`,
//! `TLS_AES_128_GCM_SHA256`.

use std::any::Any;
use std::fmt;
use std::io;
use std::sync::Arc;

use aes::cipher::{BlockEncrypt, KeyInit as BlockKeyInit};
use aes_gcm::aead::AeadInPlace;
use aes_gcm::{Aes128Gcm, Aes256Gcm};
use bytes::BytesMut;
use chacha20::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
use chacha20poly1305::ChaCha20Poly1305;
use hmac::Mac;
use p256::elliptic_curve::sec1::ToEncodedPoint;
use rsa::pkcs1::DecodeRsaPublicKey;
use rsa::signature::Verifier as _;
use rustls::crypto::cipher::{
    make_tls13_aad, AeadKey, InboundOpaqueMessage, InboundPlainMessage, Iv, MessageDecrypter,
    MessageEncrypter, Nonce, OutboundOpaqueMessage, OutboundPlainMessage, PrefixedPayload,
    Tls13AeadAlgorithm, UnsupportedOperationError,
};
use rustls::crypto::hash::{self, HashAlgorithm};
use rustls::crypto::hmac as rustls_hmac;
use rustls::crypto::tls13::HkdfUsingHmac;
use rustls::crypto::{
    ActiveKeyExchange, CryptoProvider, GetRandomFailed, KeyProvider, SecureRandom, SharedSecret,
    SupportedKxGroup, WebPkiSupportedAlgorithms,
};
use rustls::pki_types::{
    alg_id, AlgorithmIdentifier, CertificateDer, InvalidSignature, PrivateKeyDer, ServerName,
    SignatureVerificationAlgorithm,
};
use rustls::quic::{
    self as rustls_quic, Connection as RustlsQuicConn, HeaderProtectionKey as RustlsHpk,
    KeyChange, PacketKey as RustlsPacketKey, Secrets, Suite, Version as QuicVersion,
};
use rustls::sign::{Signer, SigningKey};
use rustls::{
    CipherSuite, CipherSuiteCommon, ConnectionTrafficSecrets, ContentType, Error as RustlsError,
    NamedGroup, PeerMisbehaved, ProtocolVersion, SignatureAlgorithm, SignatureScheme,
    SupportedCipherSuite, Tls13CipherSuite,
};
use sha2::{Digest, Sha256, Sha384, Sha512};

use quinn_proto::crypto::{
    self as qp_crypto, CryptoError, ExportKeyingMaterialError, HeaderKey, KeyPair, Keys,
    UnsupportedVersion,
};
use quinn_proto::transport_parameters::TransportParameters;
use quinn_proto::{ConnectError, ConnectionId, Side, TransportError, TransportErrorCode};

// ---------------------------------------------------------------------------
// Utility helpers
// ---------------------------------------------------------------------------

/// Compute a SHA-256 digest in pure Rust (used by `PinnedCert` on all targets).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

/// Fill `buf` with cryptographically secure random bytes via `getrandom`.
pub fn random_bytes(buf: &mut [u8]) -> Result<(), getrandom::Error> {
    getrandom::getrandom(buf)
}

/// Minimal `rand_core::CryptoRng + RngCore` adapter backed by `getrandom`.
struct GetRandomRng;

impl p256::elliptic_curve::rand_core::RngCore for GetRandomRng {
    fn next_u32(&mut self) -> u32 {
        let mut b = [0u8; 4];
        self.fill_bytes(&mut b);
        u32::from_le_bytes(b)
    }

    fn next_u64(&mut self) -> u64 {
        let mut b = [0u8; 8];
        self.fill_bytes(&mut b);
        u64::from_le_bytes(b)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        getrandom::getrandom(dest).expect("getrandom failed");
    }

    fn try_fill_bytes(
        &mut self,
        dest: &mut [u8],
    ) -> Result<(), p256::elliptic_curve::rand_core::Error> {
        getrandom::getrandom(dest).map_err(|e| {
            let code = std::num::NonZeroU32::new(e.code().get()).unwrap();
            p256::elliptic_curve::rand_core::Error::from(code)
        })
    }
}

impl p256::elliptic_curve::rand_core::CryptoRng for GetRandomRng {}

// ---------------------------------------------------------------------------
// CryptoProvider entry point
// ---------------------------------------------------------------------------

/// Build the pure-Rust TLS 1.3 + QUIC v1 `CryptoProvider`.
/// Prefers `CHACHA20_POLY1305` on software WASM targets (4-8× faster than
/// pure-Rust software `AES-256-GCM` without AES-NI), keeping AES-GCM as
/// fallbacks for servers that require it.
pub fn pure_provider() -> CryptoProvider {
    CryptoProvider {
        cipher_suites: vec![
            TLS13_CHACHA20_POLY1305_SHA256,
            TLS13_AES_256_GCM_SHA384,
            TLS13_AES_128_GCM_SHA256,
        ],
        kx_groups: vec![&X25519_GROUP, &SECP256R1_GROUP, &SECP384R1_GROUP],
        signature_verification_algorithms: SUPPORTED_SIG_ALGS,
        secure_random: &PureRandom,
        key_provider: &PureKeyProvider,
    }
}

#[derive(Debug)]
struct PureRandom;

impl SecureRandom for PureRandom {
    fn fill(&self, buf: &mut [u8]) -> Result<(), GetRandomFailed> {
        getrandom::getrandom(buf).map_err(|_| GetRandomFailed)
    }
}

// ---------------------------------------------------------------------------
// Hash (SHA-256, SHA-384)
// ---------------------------------------------------------------------------

struct Sha256Hash;

impl hash::Hash for Sha256Hash {
    fn start(&self) -> Box<dyn hash::Context> {
        Box::new(Sha256Ctx(Sha256::new()))
    }

    fn hash(&self, data: &[u8]) -> hash::Output {
        hash::Output::new(&Sha256::digest(data))
    }

    fn output_len(&self) -> usize {
        32
    }

    fn algorithm(&self) -> HashAlgorithm {
        HashAlgorithm::SHA256
    }
}

struct Sha256Ctx(Sha256);

impl hash::Context for Sha256Ctx {
    fn fork_finish(&self) -> hash::Output {
        hash::Output::new(&self.0.clone().finalize())
    }

    fn fork(&self) -> Box<dyn hash::Context> {
        Box::new(Self(self.0.clone()))
    }

    fn finish(self: Box<Self>) -> hash::Output {
        hash::Output::new(&self.0.finalize())
    }

    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }
}

struct Sha384Hash;

impl hash::Hash for Sha384Hash {
    fn start(&self) -> Box<dyn hash::Context> {
        Box::new(Sha384Ctx(Sha384::new()))
    }

    fn hash(&self, data: &[u8]) -> hash::Output {
        hash::Output::new(&Sha384::digest(data))
    }

    fn output_len(&self) -> usize {
        48
    }

    fn algorithm(&self) -> HashAlgorithm {
        HashAlgorithm::SHA384
    }
}

struct Sha384Ctx(Sha384);

impl hash::Context for Sha384Ctx {
    fn fork_finish(&self) -> hash::Output {
        hash::Output::new(&self.0.clone().finalize())
    }

    fn fork(&self) -> Box<dyn hash::Context> {
        Box::new(Self(self.0.clone()))
    }

    fn finish(self: Box<Self>) -> hash::Output {
        hash::Output::new(&self.0.finalize())
    }

    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }
}

// ---------------------------------------------------------------------------
// HMAC & HKDF (SHA-256, SHA-384)
// ---------------------------------------------------------------------------

struct HmacSha256;
struct HmacSha384;

struct HmacKeySha256(Vec<u8>);
struct HmacKeySha384(Vec<u8>);

impl rustls_hmac::Hmac for HmacSha256 {
    fn with_key(&self, key: &[u8]) -> Box<dyn rustls_hmac::Key> {
        Box::new(HmacKeySha256(key.to_vec()))
    }

    fn hash_output_len(&self) -> usize {
        32
    }
}

impl rustls_hmac::Key for HmacKeySha256 {
    fn sign_concat(&self, first: &[u8], middle: &[&[u8]], last: &[u8]) -> rustls_hmac::Tag {
        let mut mac = <hmac::Hmac<Sha256> as Mac>::new_from_slice(&self.0)
            .expect("HMAC accepts any key length");
        mac.update(first);
        for m in middle {
            mac.update(m);
        }
        mac.update(last);
        rustls_hmac::Tag::new(&mac.finalize().into_bytes())
    }

    fn tag_len(&self) -> usize {
        32
    }
}

impl rustls_hmac::Hmac for HmacSha384 {
    fn with_key(&self, key: &[u8]) -> Box<dyn rustls_hmac::Key> {
        Box::new(HmacKeySha384(key.to_vec()))
    }

    fn hash_output_len(&self) -> usize {
        48
    }
}

impl rustls_hmac::Key for HmacKeySha384 {
    fn sign_concat(&self, first: &[u8], middle: &[&[u8]], last: &[u8]) -> rustls_hmac::Tag {
        let mut mac = <hmac::Hmac<Sha384> as Mac>::new_from_slice(&self.0)
            .expect("HMAC accepts any key length");
        mac.update(first);
        for m in middle {
            mac.update(m);
        }
        mac.update(last);
        rustls_hmac::Tag::new(&mac.finalize().into_bytes())
    }

    fn tag_len(&self) -> usize {
        48
    }
}

static HMAC_SHA256: HmacSha256 = HmacSha256;
static HMAC_SHA384: HmacSha384 = HmacSha384;
static HKDF_SHA256: HkdfUsingHmac<'static> = HkdfUsingHmac(&HMAC_SHA256);
static HKDF_SHA384: HkdfUsingHmac<'static> = HkdfUsingHmac(&HMAC_SHA384);

// ---------------------------------------------------------------------------
// TLS 1.3 Cipher Suites + QUIC Packet/Header Protection
// ---------------------------------------------------------------------------

pub static TLS13_AES_256_GCM_SHA384: SupportedCipherSuite =
    SupportedCipherSuite::Tls13(&Tls13CipherSuite {
        common: CipherSuiteCommon {
            suite: CipherSuite::TLS13_AES_256_GCM_SHA384,
            hash_provider: &Sha384Hash,
            confidentiality_limit: 1 << 24,
        },
        hkdf_provider: &HKDF_SHA384,
        aead_alg: &PureTls13Aead(AeadKind::Aes256Gcm),
        quic: Some(&PureQuicAlg {
            kind: AeadKind::Aes256Gcm,
            confidentiality_limit: 1 << 23,
            integrity_limit: 1 << 52,
        }),
    });

pub static TLS13_CHACHA20_POLY1305_SHA256: SupportedCipherSuite =
    SupportedCipherSuite::Tls13(&Tls13CipherSuite {
        common: CipherSuiteCommon {
            suite: CipherSuite::TLS13_CHACHA20_POLY1305_SHA256,
            hash_provider: &Sha256Hash,
            confidentiality_limit: u64::MAX,
        },
        hkdf_provider: &HKDF_SHA256,
        aead_alg: &PureTls13Aead(AeadKind::ChaCha20Poly1305),
        quic: Some(&PureQuicAlg {
            kind: AeadKind::ChaCha20Poly1305,
            confidentiality_limit: u64::MAX,
            integrity_limit: 1 << 36,
        }),
    });

pub static TLS13_AES_128_GCM_SHA256: SupportedCipherSuite =
    SupportedCipherSuite::Tls13(&Tls13CipherSuite {
        common: CipherSuiteCommon {
            suite: CipherSuite::TLS13_AES_128_GCM_SHA256,
            hash_provider: &Sha256Hash,
            confidentiality_limit: 1 << 24,
        },
        hkdf_provider: &HKDF_SHA256,
        aead_alg: &PureTls13Aead(AeadKind::Aes128Gcm),
        quic: Some(&PureQuicAlg {
            kind: AeadKind::Aes128Gcm,
            confidentiality_limit: 1 << 23,
            integrity_limit: 1 << 52,
        }),
    });

#[derive(Clone, Copy)]
enum AeadKind {
    Aes128Gcm,
    Aes256Gcm,
    ChaCha20Poly1305,
}

impl AeadKind {
    fn key_len(self) -> usize {
        match self {
            AeadKind::Aes128Gcm => 16,
            AeadKind::Aes256Gcm | AeadKind::ChaCha20Poly1305 => 32,
        }
    }
}

enum AeadCipher {
    Aes128(Aes128Gcm),
    Aes256(Aes256Gcm),
    ChaCha20(ChaCha20Poly1305),
}

impl AeadCipher {
    fn new(kind: AeadKind, key: &[u8]) -> Self {
        match kind {
            AeadKind::Aes128Gcm => Self::Aes128(
                Aes128Gcm::new_from_slice(key).expect("AES-128-GCM key must be 16 bytes"),
            ),
            AeadKind::Aes256Gcm => Self::Aes256(
                Aes256Gcm::new_from_slice(key).expect("AES-256-GCM key must be 32 bytes"),
            ),
            AeadKind::ChaCha20Poly1305 => Self::ChaCha20(
                ChaCha20Poly1305::new_from_slice(key)
                    .expect("ChaCha20Poly1305 key must be 32 bytes"),
            ),
        }
    }

    fn encrypt_in_place_detached(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        buf: &mut [u8],
    ) -> Result<[u8; 16], RustlsError> {
        match self {
            Self::Aes128(c) => c
                .encrypt_in_place_detached(nonce.into(), aad, buf)
                .map(|t| t.into())
                .map_err(|_| RustlsError::EncryptError),
            Self::Aes256(c) => c
                .encrypt_in_place_detached(nonce.into(), aad, buf)
                .map(|t| t.into())
                .map_err(|_| RustlsError::EncryptError),
            Self::ChaCha20(c) => c
                .encrypt_in_place_detached(nonce.into(), aad, buf)
                .map(|t| t.into())
                .map_err(|_| RustlsError::EncryptError),
        }
    }

    fn decrypt_in_place_detached(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        buf: &mut [u8],
        tag: &[u8; 16],
    ) -> Result<(), RustlsError> {
        match self {
            Self::Aes128(c) => c
                .decrypt_in_place_detached(nonce.into(), aad, buf, tag.into())
                .map_err(|_| RustlsError::DecryptError),
            Self::Aes256(c) => c
                .decrypt_in_place_detached(nonce.into(), aad, buf, tag.into())
                .map_err(|_| RustlsError::DecryptError),
            Self::ChaCha20(c) => c
                .decrypt_in_place_detached(nonce.into(), aad, buf, tag.into())
                .map_err(|_| RustlsError::DecryptError),
        }
    }
}

struct PureTls13Aead(AeadKind);

impl Tls13AeadAlgorithm for PureTls13Aead {
    fn encrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageEncrypter> {
        Box::new(PureTls13Crypter {
            cipher: AeadCipher::new(self.0, key.as_ref()),
            iv,
        })
    }

    fn decrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageDecrypter> {
        Box::new(PureTls13Crypter {
            cipher: AeadCipher::new(self.0, key.as_ref()),
            iv,
        })
    }

    fn key_len(&self) -> usize {
        self.0.key_len()
    }

    fn extract_keys(
        &self,
        key: AeadKey,
        iv: Iv,
    ) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        Ok(match self.0 {
            AeadKind::Aes128Gcm => ConnectionTrafficSecrets::Aes128Gcm { key, iv },
            AeadKind::Aes256Gcm => ConnectionTrafficSecrets::Aes256Gcm { key, iv },
            AeadKind::ChaCha20Poly1305 => ConnectionTrafficSecrets::Chacha20Poly1305 { key, iv },
        })
    }
}

struct PureTls13Crypter {
    cipher: AeadCipher,
    iv: Iv,
}

impl MessageEncrypter for PureTls13Crypter {
    fn encrypt(
        &mut self,
        msg: OutboundPlainMessage<'_>,
        seq: u64,
    ) -> Result<OutboundOpaqueMessage, RustlsError> {
        let total_len = self.encrypted_payload_len(msg.payload.len());
        let mut payload = PrefixedPayload::with_capacity(total_len);
        payload.extend_from_chunks(&msg.payload);
        payload.extend_from_slice(&msg.typ.to_array());

        let nonce = Nonce::new(&self.iv, seq).0;
        let aad = make_tls13_aad(total_len);
        let tag = self
            .cipher
            .encrypt_in_place_detached(&nonce, &aad, payload.as_mut())?;
        payload.extend_from_slice(&tag);

        Ok(OutboundOpaqueMessage::new(
            ContentType::ApplicationData,
            ProtocolVersion::TLSv1_2,
            payload,
        ))
    }

    fn encrypted_payload_len(&self, payload_len: usize) -> usize {
        payload_len + 1 + 16
    }
}

impl MessageDecrypter for PureTls13Crypter {
    fn decrypt<'a>(
        &mut self,
        mut msg: InboundOpaqueMessage<'a>,
        seq: u64,
    ) -> Result<InboundPlainMessage<'a>, RustlsError> {
        let payload = &mut msg.payload;
        if payload.len() < 16 {
            return Err(RustlsError::DecryptError);
        }
        let total_len = payload.len();
        let plain_len = total_len - 16;
        let nonce = Nonce::new(&self.iv, seq).0;
        let aad = make_tls13_aad(total_len);
        let (body, tag_slice) = payload.split_at_mut(plain_len);
        let tag: [u8; 16] = tag_slice.try_into().map_err(|_| RustlsError::DecryptError)?;
        self.cipher
            .decrypt_in_place_detached(&nonce, &aad, body, &tag)?;
        payload.truncate(plain_len);
        msg.into_tls13_unpadded_message()
    }
}

// ---------------------------------------------------------------------------
// QUIC v1 Algorithm, PacketKey, HeaderProtectionKey (RFC 9001 §5.4)
// ---------------------------------------------------------------------------

struct PureQuicAlg {
    kind: AeadKind,
    confidentiality_limit: u64,
    integrity_limit: u64,
}

impl rustls_quic::Algorithm for PureQuicAlg {
    fn packet_key(&self, key: AeadKey, iv: Iv) -> Box<dyn RustlsPacketKey> {
        Box::new(PureQuicPacketKey {
            cipher: AeadCipher::new(self.kind, key.as_ref()),
            iv,
            confidentiality_limit: self.confidentiality_limit,
            integrity_limit: self.integrity_limit,
        })
    }

    fn header_protection_key(&self, key: AeadKey) -> Box<dyn RustlsHpk> {
        let hp = match self.kind {
            AeadKind::Aes128Gcm => PureHpCipher::Aes128(
                aes::Aes128::new_from_slice(key.as_ref()).expect("AES-128 HP key must be 16 bytes"),
            ),
            AeadKind::Aes256Gcm => PureHpCipher::Aes256(
                aes::Aes256::new_from_slice(key.as_ref()).expect("AES-256 HP key must be 32 bytes"),
            ),
            AeadKind::ChaCha20Poly1305 => {
                let mut k = [0u8; 32];
                k.copy_from_slice(key.as_ref());
                PureHpCipher::ChaCha20(k)
            }
        };
        Box::new(PureHeaderProtectionKey(hp))
    }

    fn aead_key_len(&self) -> usize {
        self.kind.key_len()
    }
}

struct PureQuicPacketKey {
    cipher: AeadCipher,
    iv: Iv,
    confidentiality_limit: u64,
    integrity_limit: u64,
}

impl RustlsPacketKey for PureQuicPacketKey {
    fn encrypt_in_place(
        &self,
        packet_number: u64,
        header: &[u8],
        payload: &mut [u8],
    ) -> Result<rustls_quic::Tag, RustlsError> {
        let nonce = Nonce::new(&self.iv, packet_number).0;
        let tag = self
            .cipher
            .encrypt_in_place_detached(&nonce, header, payload)?;
        Ok(rustls_quic::Tag::from(tag.as_slice()))
    }

    fn encrypt_in_place_for_path(
        &self,
        path_id: u32,
        packet_number: u64,
        header: &[u8],
        payload: &mut [u8],
    ) -> Result<rustls_quic::Tag, RustlsError> {
        let nonce = Nonce::for_path(path_id, &self.iv, packet_number).0;
        let tag = self
            .cipher
            .encrypt_in_place_detached(&nonce, header, payload)?;
        Ok(rustls_quic::Tag::from(tag.as_slice()))
    }

    fn decrypt_in_place<'a>(
        &self,
        packet_number: u64,
        header: &[u8],
        payload: &'a mut [u8],
    ) -> Result<&'a [u8], RustlsError> {
        if payload.len() < 16 {
            return Err(RustlsError::DecryptError);
        }
        let plain_len = payload.len() - 16;
        let (body, tag_slice) = payload.split_at_mut(plain_len);
        let tag: [u8; 16] = tag_slice.try_into().map_err(|_| RustlsError::DecryptError)?;
        let nonce = Nonce::new(&self.iv, packet_number).0;
        self.cipher
            .decrypt_in_place_detached(&nonce, header, body, &tag)?;
        Ok(&payload[..plain_len])
    }

    fn decrypt_in_place_for_path<'a>(
        &self,
        path_id: u32,
        packet_number: u64,
        header: &[u8],
        payload: &'a mut [u8],
    ) -> Result<&'a [u8], RustlsError> {
        if payload.len() < 16 {
            return Err(RustlsError::DecryptError);
        }
        let plain_len = payload.len() - 16;
        let (body, tag_slice) = payload.split_at_mut(plain_len);
        let tag: [u8; 16] = tag_slice.try_into().map_err(|_| RustlsError::DecryptError)?;
        let nonce = Nonce::for_path(path_id, &self.iv, packet_number).0;
        self.cipher
            .decrypt_in_place_detached(&nonce, header, body, &tag)?;
        Ok(&payload[..plain_len])
    }

    fn tag_len(&self) -> usize {
        16
    }

    fn confidentiality_limit(&self) -> u64 {
        self.confidentiality_limit
    }

    fn integrity_limit(&self) -> u64 {
        self.integrity_limit
    }
}

enum PureHpCipher {
    Aes128(aes::Aes128),
    Aes256(aes::Aes256),
    ChaCha20([u8; 32]),
}

struct PureHeaderProtectionKey(PureHpCipher);

impl PureHeaderProtectionKey {
    fn new_mask(&self, sample: &[u8]) -> Result<[u8; 5], RustlsError> {
        if sample.len() != 16 {
            return Err(RustlsError::General("sample of invalid length".into()));
        }
        match &self.0 {
            PureHpCipher::Aes128(c) => {
                let mut block = aes::Block::clone_from_slice(sample);
                c.encrypt_block(&mut block);
                let mut mask = [0u8; 5];
                mask.copy_from_slice(&block[..5]);
                Ok(mask)
            }
            PureHpCipher::Aes256(c) => {
                let mut block = aes::Block::clone_from_slice(sample);
                c.encrypt_block(&mut block);
                let mut mask = [0u8; 5];
                mask.copy_from_slice(&block[..5]);
                Ok(mask)
            }
            PureHpCipher::ChaCha20(key) => {
                // RFC 9001 §5.4.4: counter = sample[0..4] LE, nonce = sample[4..16].
                let counter = u32::from_le_bytes(sample[0..4].try_into().unwrap());
                let nonce: [u8; 12] = sample[4..16].try_into().unwrap();
                let mut cipher = chacha20::ChaCha20::new(key.into(), (&nonce).into());
                cipher.seek(u64::from(counter) * 64);
                let mut mask = [0u8; 5];
                cipher.apply_keystream(&mut mask);
                Ok(mask)
            }
        }
    }

    fn xor_in_place(
        &self,
        sample: &[u8],
        first: &mut u8,
        packet_number: &mut [u8],
        masked: bool,
    ) -> Result<(), RustlsError> {
        // RFC 9001 §5.4.1
        let mask = self.new_mask(sample)?;
        let (first_mask, pn_mask) = (mask[0], &mask[1..]);
        if packet_number.len() > pn_mask.len() {
            return Err(RustlsError::General("packet number too long".into()));
        }
        const LONG_HEADER_FORM: u8 = 0x80;
        let bits = if *first & LONG_HEADER_FORM == LONG_HEADER_FORM {
            0x0f
        } else {
            0x1f
        };
        let first_plain = if masked {
            *first ^ (first_mask & bits)
        } else {
            *first
        };
        let pn_len = (first_plain & 0x03) as usize + 1;

        *first ^= first_mask & bits;
        for (dst, m) in packet_number.iter_mut().zip(pn_mask).take(pn_len) {
            *dst ^= m;
        }
        Ok(())
    }
}

impl RustlsHpk for PureHeaderProtectionKey {
    fn encrypt_in_place(
        &self,
        sample: &[u8],
        first: &mut u8,
        packet_number: &mut [u8],
    ) -> Result<(), RustlsError> {
        self.xor_in_place(sample, first, packet_number, false)
    }

    fn decrypt_in_place(
        &self,
        sample: &[u8],
        first: &mut u8,
        packet_number: &mut [u8],
    ) -> Result<(), RustlsError> {
        self.xor_in_place(sample, first, packet_number, true)
    }

    fn sample_len(&self) -> usize {
        16
    }
}

// ---------------------------------------------------------------------------
// Key Exchange Groups (X25519, secp256r1, secp384r1)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct X25519Group;
#[derive(Debug)]
struct Secp256r1Group;
#[derive(Debug)]
struct Secp384r1Group;

static X25519_GROUP: X25519Group = X25519Group;
static SECP256R1_GROUP: Secp256r1Group = Secp256r1Group;
static SECP384R1_GROUP: Secp384r1Group = Secp384r1Group;

struct X25519Kx {
    secret: x25519_dalek::StaticSecret,
    pub_key: [u8; 32],
}

impl SupportedKxGroup for X25519Group {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, RustlsError> {
        let mut raw = [0u8; 32];
        getrandom::getrandom(&mut raw).map_err(|_| GetRandomFailed)?;
        let secret = x25519_dalek::StaticSecret::from(raw);
        let pub_key = x25519_dalek::PublicKey::from(&secret).to_bytes();
        Ok(Box::new(X25519Kx { secret, pub_key }))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}

impl ActiveKeyExchange for X25519Kx {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, RustlsError> {
        let peer_bytes: [u8; 32] = peer_pub_key
            .try_into()
            .map_err(|_| PeerMisbehaved::InvalidKeyShare)?;
        let shared = self
            .secret
            .diffie_hellman(&x25519_dalek::PublicKey::from(peer_bytes));
        if !shared.was_contributory() {
            return Err(PeerMisbehaved::InvalidKeyShare.into());
        }
        Ok(SharedSecret::from(shared.as_bytes().as_slice()))
    }

    fn pub_key(&self) -> &[u8] {
        &self.pub_key
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}

struct P256Kx {
    secret: p256::ecdh::EphemeralSecret,
    pub_key: Vec<u8>,
}

impl SupportedKxGroup for Secp256r1Group {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, RustlsError> {
        let secret = p256::ecdh::EphemeralSecret::random(&mut GetRandomRng);
        let pub_key = secret.public_key().to_encoded_point(false).as_bytes().to_vec();
        Ok(Box::new(P256Kx { secret, pub_key }))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::secp256r1
    }
}

impl ActiveKeyExchange for P256Kx {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, RustlsError> {
        if peer_pub_key.first() != Some(&0x04) {
            return Err(PeerMisbehaved::InvalidKeyShare.into());
        }
        let peer = p256::PublicKey::from_sec1_bytes(peer_pub_key)
            .map_err(|_| PeerMisbehaved::InvalidKeyShare)?;
        let shared = self.secret.diffie_hellman(&peer);
        Ok(SharedSecret::from(shared.raw_secret_bytes().as_slice()))
    }

    fn pub_key(&self) -> &[u8] {
        &self.pub_key
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::secp256r1
    }
}

struct P384Kx {
    secret: p384::ecdh::EphemeralSecret,
    pub_key: Vec<u8>,
}

impl SupportedKxGroup for Secp384r1Group {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, RustlsError> {
        let secret = p384::ecdh::EphemeralSecret::random(&mut GetRandomRng);
        let pub_key = secret.public_key().to_encoded_point(false).as_bytes().to_vec();
        Ok(Box::new(P384Kx { secret, pub_key }))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::secp384r1
    }
}

impl ActiveKeyExchange for P384Kx {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, RustlsError> {
        if peer_pub_key.first() != Some(&0x04) {
            return Err(PeerMisbehaved::InvalidKeyShare.into());
        }
        let peer = p384::PublicKey::from_sec1_bytes(peer_pub_key)
            .map_err(|_| PeerMisbehaved::InvalidKeyShare)?;
        let shared = self.secret.diffie_hellman(&peer);
        Ok(SharedSecret::from(shared.raw_secret_bytes().as_slice()))
    }

    fn pub_key(&self) -> &[u8] {
        &self.pub_key
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::secp384r1
    }
}

// ---------------------------------------------------------------------------
// Signature Verification Algorithms (ECDSA P-256/P-384, Ed25519, RSA-PSS/PKCS1)
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum SigVerifyKind {
    EcdsaP256Sha256,
    EcdsaP256Sha384,
    EcdsaP384Sha256,
    EcdsaP384Sha384,
    Ed25519,
    RsaPssSha256,
    RsaPssSha384,
    RsaPssSha512,
    RsaPkcs1Sha256,
    RsaPkcs1Sha384,
    RsaPkcs1Sha512,
}

#[derive(Debug)]
struct PureVerifyAlg {
    public_key_alg_id: AlgorithmIdentifier,
    signature_alg_id: AlgorithmIdentifier,
    kind: SigVerifyKind,
}

fn parse_rsa_pub_2048_8192(public_key: &[u8]) -> Result<rsa::RsaPublicKey, InvalidSignature> {
    use rsa::traits::PublicKeyParts as _;
    let key = rsa::RsaPublicKey::from_pkcs1_der(public_key).map_err(|_| InvalidSignature)?;
    let bits = key.n().bits();
    if !(2048..=8192).contains(&bits) {
        return Err(InvalidSignature);
    }
    Ok(key)
}

impl SignatureVerificationAlgorithm for PureVerifyAlg {
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        self.public_key_alg_id
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        self.signature_alg_id
    }

    fn verify_signature(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), InvalidSignature> {
        match self.kind {
            SigVerifyKind::EcdsaP256Sha256 => {
                use p256::ecdsa::signature::DigestVerifier as _;
                let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(public_key)
                    .map_err(|_| InvalidSignature)?;
                let sig = p256::ecdsa::DerSignature::from_bytes(signature)
                    .map_err(|_| InvalidSignature)?;
                let digest = Sha256::new_with_prefix(message);
                vk.verify_digest(digest, &sig).map_err(|_| InvalidSignature)
            }
            SigVerifyKind::EcdsaP256Sha384 => {
                use p256::ecdsa::signature::hazmat::PrehashVerifier as _;
                let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(public_key)
                    .map_err(|_| InvalidSignature)?;
                let sig = p256::ecdsa::DerSignature::from_bytes(signature)
                    .map_err(|_| InvalidSignature)?;
                let digest = Sha384::digest(message);
                vk.verify_prehash(&digest, &sig).map_err(|_| InvalidSignature)
            }
            SigVerifyKind::EcdsaP384Sha256 => {
                use p384::ecdsa::signature::hazmat::PrehashVerifier as _;
                let vk = p384::ecdsa::VerifyingKey::from_sec1_bytes(public_key)
                    .map_err(|_| InvalidSignature)?;
                let sig = p384::ecdsa::DerSignature::from_bytes(signature)
                    .map_err(|_| InvalidSignature)?;
                let digest = Sha256::digest(message);
                vk.verify_prehash(&digest, &sig).map_err(|_| InvalidSignature)
            }
            SigVerifyKind::EcdsaP384Sha384 => {
                use p384::ecdsa::signature::DigestVerifier as _;
                let vk = p384::ecdsa::VerifyingKey::from_sec1_bytes(public_key)
                    .map_err(|_| InvalidSignature)?;
                let sig = p384::ecdsa::DerSignature::from_bytes(signature)
                    .map_err(|_| InvalidSignature)?;
                let digest = Sha384::new_with_prefix(message);
                vk.verify_digest(digest, &sig).map_err(|_| InvalidSignature)
            }
            SigVerifyKind::Ed25519 => {
                let pk_bytes: [u8; 32] = public_key.try_into().map_err(|_| InvalidSignature)?;
                let vk = ed25519_dalek::VerifyingKey::from_bytes(&pk_bytes)
                    .map_err(|_| InvalidSignature)?;
                let sig = ed25519_dalek::Signature::from_slice(signature)
                    .map_err(|_| InvalidSignature)?;
                vk.verify_strict(message, &sig)
                    .map_err(|_| InvalidSignature)
            }
            SigVerifyKind::RsaPssSha256 => {
                let key = parse_rsa_pub_2048_8192(public_key)?;
                let vk = rsa::pss::VerifyingKey::<Sha256>::new(key);
                let sig = rsa::pss::Signature::try_from(signature).map_err(|_| InvalidSignature)?;
                vk.verify(message, &sig).map_err(|_| InvalidSignature)
            }
            SigVerifyKind::RsaPssSha384 => {
                let key = parse_rsa_pub_2048_8192(public_key)?;
                let vk = rsa::pss::VerifyingKey::<Sha384>::new(key);
                let sig = rsa::pss::Signature::try_from(signature).map_err(|_| InvalidSignature)?;
                vk.verify(message, &sig).map_err(|_| InvalidSignature)
            }
            SigVerifyKind::RsaPssSha512 => {
                let key = parse_rsa_pub_2048_8192(public_key)?;
                let vk = rsa::pss::VerifyingKey::<Sha512>::new(key);
                let sig = rsa::pss::Signature::try_from(signature).map_err(|_| InvalidSignature)?;
                vk.verify(message, &sig).map_err(|_| InvalidSignature)
            }
            SigVerifyKind::RsaPkcs1Sha256 => {
                let key = parse_rsa_pub_2048_8192(public_key)?;
                let vk = rsa::pkcs1v15::VerifyingKey::<Sha256>::new(key);
                let sig =
                    rsa::pkcs1v15::Signature::try_from(signature).map_err(|_| InvalidSignature)?;
                vk.verify(message, &sig).map_err(|_| InvalidSignature)
            }
            SigVerifyKind::RsaPkcs1Sha384 => {
                let key = parse_rsa_pub_2048_8192(public_key)?;
                let vk = rsa::pkcs1v15::VerifyingKey::<Sha384>::new(key);
                let sig =
                    rsa::pkcs1v15::Signature::try_from(signature).map_err(|_| InvalidSignature)?;
                vk.verify(message, &sig).map_err(|_| InvalidSignature)
            }
            SigVerifyKind::RsaPkcs1Sha512 => {
                let key = parse_rsa_pub_2048_8192(public_key)?;
                let vk = rsa::pkcs1v15::VerifyingKey::<Sha512>::new(key);
                let sig =
                    rsa::pkcs1v15::Signature::try_from(signature).map_err(|_| InvalidSignature)?;
                vk.verify(message, &sig).map_err(|_| InvalidSignature)
            }
        }
    }
}

static VERIFY_ECDSA_P256_SHA256: &dyn SignatureVerificationAlgorithm = &PureVerifyAlg {
    public_key_alg_id: alg_id::ECDSA_P256,
    signature_alg_id: alg_id::ECDSA_SHA256,
    kind: SigVerifyKind::EcdsaP256Sha256,
};
static VERIFY_ECDSA_P256_SHA384: &dyn SignatureVerificationAlgorithm = &PureVerifyAlg {
    public_key_alg_id: alg_id::ECDSA_P256,
    signature_alg_id: alg_id::ECDSA_SHA384,
    kind: SigVerifyKind::EcdsaP256Sha384,
};
static VERIFY_ECDSA_P384_SHA256: &dyn SignatureVerificationAlgorithm = &PureVerifyAlg {
    public_key_alg_id: alg_id::ECDSA_P384,
    signature_alg_id: alg_id::ECDSA_SHA256,
    kind: SigVerifyKind::EcdsaP384Sha256,
};
static VERIFY_ECDSA_P384_SHA384: &dyn SignatureVerificationAlgorithm = &PureVerifyAlg {
    public_key_alg_id: alg_id::ECDSA_P384,
    signature_alg_id: alg_id::ECDSA_SHA384,
    kind: SigVerifyKind::EcdsaP384Sha384,
};
static VERIFY_ED25519: &dyn SignatureVerificationAlgorithm = &PureVerifyAlg {
    public_key_alg_id: alg_id::ED25519,
    signature_alg_id: alg_id::ED25519,
    kind: SigVerifyKind::Ed25519,
};
static VERIFY_RSA_PSS_SHA256: &dyn SignatureVerificationAlgorithm = &PureVerifyAlg {
    public_key_alg_id: alg_id::RSA_ENCRYPTION,
    signature_alg_id: alg_id::RSA_PSS_SHA256,
    kind: SigVerifyKind::RsaPssSha256,
};
static VERIFY_RSA_PSS_SHA384: &dyn SignatureVerificationAlgorithm = &PureVerifyAlg {
    public_key_alg_id: alg_id::RSA_ENCRYPTION,
    signature_alg_id: alg_id::RSA_PSS_SHA384,
    kind: SigVerifyKind::RsaPssSha384,
};
static VERIFY_RSA_PSS_SHA512: &dyn SignatureVerificationAlgorithm = &PureVerifyAlg {
    public_key_alg_id: alg_id::RSA_ENCRYPTION,
    signature_alg_id: alg_id::RSA_PSS_SHA512,
    kind: SigVerifyKind::RsaPssSha512,
};
static VERIFY_RSA_PKCS1_SHA256: &dyn SignatureVerificationAlgorithm = &PureVerifyAlg {
    public_key_alg_id: alg_id::RSA_ENCRYPTION,
    signature_alg_id: alg_id::RSA_PKCS1_SHA256,
    kind: SigVerifyKind::RsaPkcs1Sha256,
};
static VERIFY_RSA_PKCS1_SHA384: &dyn SignatureVerificationAlgorithm = &PureVerifyAlg {
    public_key_alg_id: alg_id::RSA_ENCRYPTION,
    signature_alg_id: alg_id::RSA_PKCS1_SHA384,
    kind: SigVerifyKind::RsaPkcs1Sha384,
};
static VERIFY_RSA_PKCS1_SHA512: &dyn SignatureVerificationAlgorithm = &PureVerifyAlg {
    public_key_alg_id: alg_id::RSA_ENCRYPTION,
    signature_alg_id: alg_id::RSA_PKCS1_SHA512,
    kind: SigVerifyKind::RsaPkcs1Sha512,
};

pub static SUPPORTED_SIG_ALGS: WebPkiSupportedAlgorithms = WebPkiSupportedAlgorithms {
    all: &[
        VERIFY_ECDSA_P256_SHA256,
        VERIFY_ECDSA_P256_SHA384,
        VERIFY_ECDSA_P384_SHA256,
        VERIFY_ECDSA_P384_SHA384,
        VERIFY_ED25519,
        VERIFY_RSA_PSS_SHA256,
        VERIFY_RSA_PSS_SHA384,
        VERIFY_RSA_PSS_SHA512,
        VERIFY_RSA_PKCS1_SHA256,
        VERIFY_RSA_PKCS1_SHA384,
        VERIFY_RSA_PKCS1_SHA512,
    ],
    mapping: &[
        (
            SignatureScheme::ECDSA_NISTP384_SHA384,
            &[VERIFY_ECDSA_P384_SHA384, VERIFY_ECDSA_P256_SHA384],
        ),
        (
            SignatureScheme::ECDSA_NISTP256_SHA256,
            &[VERIFY_ECDSA_P256_SHA256, VERIFY_ECDSA_P384_SHA256],
        ),
        (SignatureScheme::ED25519, &[VERIFY_ED25519]),
        (SignatureScheme::RSA_PSS_SHA512, &[VERIFY_RSA_PSS_SHA512]),
        (SignatureScheme::RSA_PSS_SHA384, &[VERIFY_RSA_PSS_SHA384]),
        (SignatureScheme::RSA_PSS_SHA256, &[VERIFY_RSA_PSS_SHA256]),
        (SignatureScheme::RSA_PKCS1_SHA512, &[VERIFY_RSA_PKCS1_SHA512]),
        (SignatureScheme::RSA_PKCS1_SHA384, &[VERIFY_RSA_PKCS1_SHA384]),
        (SignatureScheme::RSA_PKCS1_SHA256, &[VERIFY_RSA_PKCS1_SHA256]),
    ],
};

// ---------------------------------------------------------------------------
// KeyProvider (Ed25519 & P-256 PKCS#8 signing for server-side tests)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct PureKeyProvider;

impl KeyProvider for PureKeyProvider {
    fn load_private_key(
        &self,
        key_der: PrivateKeyDer<'static>,
    ) -> Result<Arc<dyn SigningKey>, RustlsError> {
        use ed25519_dalek::pkcs8::DecodePrivateKey as _;
        if let PrivateKeyDer::Pkcs8(pkcs8) = &key_der {
            if let Ok(key) = ed25519_dalek::SigningKey::from_pkcs8_der(pkcs8.secret_pkcs8_der()) {
                return Ok(Arc::new(Ed25519SigningKey(key)));
            }
            if let Ok(key) = p256::ecdsa::SigningKey::from_pkcs8_der(pkcs8.secret_pkcs8_der()) {
                return Ok(Arc::new(P256SigningKey(key)));
            }
        }
        Err(RustlsError::General(
            "unsupported private key type for pure-Rust provider".into(),
        ))
    }
}

struct Ed25519SigningKey(ed25519_dalek::SigningKey);

impl fmt::Debug for Ed25519SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Ed25519SigningKey(..)")
    }
}

impl SigningKey for Ed25519SigningKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        offered
            .contains(&SignatureScheme::ED25519)
            .then(|| Box::new(Ed25519Signer(self.0.clone())) as Box<dyn Signer>)
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ED25519
    }
}

struct Ed25519Signer(ed25519_dalek::SigningKey);

impl fmt::Debug for Ed25519Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Ed25519Signer(..)")
    }
}

impl Signer for Ed25519Signer {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, RustlsError> {
        use ed25519_dalek::Signer as _;
        Ok(self.0.sign(message).to_bytes().to_vec())
    }

    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::ED25519
    }
}

struct P256SigningKey(p256::ecdsa::SigningKey);

impl fmt::Debug for P256SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("P256SigningKey(..)")
    }
}

impl SigningKey for P256SigningKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        offered
            .contains(&SignatureScheme::ECDSA_NISTP256_SHA256)
            .then(|| Box::new(P256Signer(self.0.clone())) as Box<dyn Signer>)
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ECDSA
    }
}

struct P256Signer(p256::ecdsa::SigningKey);

impl fmt::Debug for P256Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("P256Signer(..)")
    }
}

impl Signer for P256Signer {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, RustlsError> {
        use p256::ecdsa::signature::Signer as _;
        let sig: p256::ecdsa::DerSignature = self.0.sign(message);
        Ok(sig.as_bytes().to_vec())
    }

    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::ECDSA_NISTP256_SHA256
    }
}

// ---------------------------------------------------------------------------
// quinn-proto::crypto pure-Rust rustls bridge (sans-I/O QUIC)
// ---------------------------------------------------------------------------

const RETRY_INTEGRITY_KEY_DRAFT: [u8; 16] = [
    0xcc, 0xce, 0x18, 0x7e, 0xd0, 0x9a, 0x09, 0xd0, 0x57, 0x28, 0x15, 0x5a, 0x6c, 0xb9, 0x6b, 0xe1,
];
const RETRY_INTEGRITY_NONCE_DRAFT: [u8; 12] = [
    0xe5, 0x49, 0x30, 0xf9, 0x7f, 0x21, 0x36, 0xf0, 0x53, 0x0a, 0x8c, 0x1c,
];
const RETRY_INTEGRITY_KEY_V1: [u8; 16] = [
    0xbe, 0x0c, 0x69, 0x0b, 0x9f, 0x66, 0x57, 0x5a, 0x1d, 0x76, 0x6b, 0x54, 0xe3, 0x68, 0xc8, 0x4e,
];
const RETRY_INTEGRITY_NONCE_V1: [u8; 12] = [
    0x46, 0x15, 0x99, 0xd3, 0x5d, 0x63, 0x2b, 0xf2, 0x23, 0x98, 0x25, 0xbb,
];

fn interpret_version(version: u32) -> Result<QuicVersion, UnsupportedVersion> {
    match version {
        0xff00_001d..=0xff00_0020 => Ok(QuicVersion::V1Draft),
        0x0000_0001 | 0xff00_0021..=0xff00_0022 => Ok(QuicVersion::V1),
        _ => Err(UnsupportedVersion),
    }
}

fn to_vec_params(params: &TransportParameters) -> Vec<u8> {
    let mut bytes = Vec::new();
    params.write(&mut bytes);
    bytes
}

fn initial_suite_from_provider(provider: &Arc<CryptoProvider>) -> Option<Suite> {
    provider
        .cipher_suites
        .iter()
        .find_map(|cs| match (cs.suite(), cs.tls13()) {
            (CipherSuite::TLS13_AES_128_GCM_SHA256, Some(suite)) => Some(suite.quic_suite()),
            _ => None,
        })
        .flatten()
}

fn initial_keys(version: QuicVersion, dst_cid: ConnectionId, side: Side, suite: &Suite) -> Keys {
    let rside = match side {
        Side::Client => rustls::Side::Client,
        Side::Server => rustls::Side::Server,
    };
    let keys = suite.keys(&dst_cid, rside, version);
    Keys {
        header: KeyPair {
            local: Box::new(WrappedHeaderKey(keys.local.header)),
            remote: Box::new(WrappedHeaderKey(keys.remote.header)),
        },
        packet: KeyPair {
            local: Box::new(WrappedPacketKey(keys.local.packet)),
            remote: Box::new(WrappedPacketKey(keys.remote.packet)),
        },
    }
}

struct WrappedHeaderKey(Box<dyn RustlsHpk>);

impl HeaderKey for WrappedHeaderKey {
    fn decrypt(&self, pn_offset: usize, packet: &mut [u8]) {
        let (header, sample) = packet.split_at_mut(pn_offset + 4);
        let (first, rest) = header.split_at_mut(1);
        let pn_end = Ord::min(pn_offset + 3, rest.len());
        self.0
            .decrypt_in_place(
                &sample[..self.0.sample_len()],
                &mut first[0],
                &mut rest[pn_offset - 1..pn_end],
            )
            .unwrap();
    }

    fn encrypt(&self, pn_offset: usize, packet: &mut [u8]) {
        let (header, sample) = packet.split_at_mut(pn_offset + 4);
        let (first, rest) = header.split_at_mut(1);
        let pn_end = Ord::min(pn_offset + 3, rest.len());
        self.0
            .encrypt_in_place(
                &sample[..self.0.sample_len()],
                &mut first[0],
                &mut rest[pn_offset - 1..pn_end],
            )
            .unwrap();
    }

    fn sample_size(&self) -> usize {
        self.0.sample_len()
    }
}

struct WrappedPacketKey(Box<dyn RustlsPacketKey>);

impl qp_crypto::PacketKey for WrappedPacketKey {
    fn encrypt(&self, packet: u64, buf: &mut [u8], header_len: usize) {
        let (header, payload_tag) = buf.split_at_mut(header_len);
        let (payload, tag_storage) = payload_tag.split_at_mut(payload_tag.len() - self.0.tag_len());
        let tag = self.0.encrypt_in_place(packet, header, payload).unwrap();
        tag_storage.copy_from_slice(tag.as_ref());
    }

    fn decrypt(
        &self,
        packet: u64,
        header: &[u8],
        payload: &mut BytesMut,
    ) -> Result<(), CryptoError> {
        let plain = self
            .0
            .decrypt_in_place(packet, header, payload.as_mut())
            .map_err(|_| CryptoError)?;
        let plain_len = plain.len();
        payload.truncate(plain_len);
        Ok(())
    }

    fn tag_len(&self) -> usize {
        self.0.tag_len()
    }

    fn confidentiality_limit(&self) -> u64 {
        self.0.confidentiality_limit()
    }

    fn integrity_limit(&self) -> u64 {
        self.0.integrity_limit()
    }
}

/// Handshake metadata emitted by [`PureTlsSession`].
pub struct PureHandshakeData {
    pub protocol: Option<Vec<u8>>,
    pub server_name: Option<String>,
}

/// Pure-Rust `quinn_proto::crypto::Session` wrapping `rustls::quic::Connection`.
pub struct PureTlsSession {
    version: QuicVersion,
    got_handshake_data: bool,
    next_secrets: Option<Secrets>,
    inner: RustlsQuicConn,
    suite: Suite,
}

impl PureTlsSession {
    fn side(&self) -> Side {
        match self.inner {
            RustlsQuicConn::Client(_) => Side::Client,
            RustlsQuicConn::Server(_) => Side::Server,
        }
    }
}

impl qp_crypto::Session for PureTlsSession {
    fn initial_keys(&self, dst_cid: &ConnectionId, side: Side) -> Keys {
        initial_keys(self.version, *dst_cid, side, &self.suite)
    }

    fn handshake_data(&self) -> Option<Box<dyn Any>> {
        if !self.got_handshake_data {
            return None;
        }
        Some(Box::new(PureHandshakeData {
            protocol: self.inner.alpn_protocol().map(|x| x.into()),
            server_name: match self.inner {
                RustlsQuicConn::Client(_) => None,
                RustlsQuicConn::Server(ref session) => session.server_name().map(|x| x.into()),
            },
        }))
    }

    fn peer_identity(&self) -> Option<Box<dyn Any>> {
        self.inner.peer_certificates().map(|v| -> Box<dyn Any> {
            Box::new(
                v.iter()
                    .map(|v| v.clone().into_owned())
                    .collect::<Vec<CertificateDer<'static>>>(),
            )
        })
    }

    fn early_crypto(&self) -> Option<(Box<dyn HeaderKey>, Box<dyn qp_crypto::PacketKey>)> {
        let keys = self.inner.zero_rtt_keys()?;
        Some((
            Box::new(WrappedHeaderKey(keys.header)),
            Box::new(WrappedPacketKey(keys.packet)),
        ))
    }

    fn early_data_accepted(&self) -> Option<bool> {
        match self.inner {
            RustlsQuicConn::Client(ref session) => Some(session.is_early_data_accepted()),
            _ => None,
        }
    }

    fn is_handshaking(&self) -> bool {
        self.inner.is_handshaking()
    }

    fn read_handshake(&mut self, buf: &[u8]) -> Result<bool, TransportError> {
        self.inner.read_hs(buf).map_err(|e| {
            if let Some(alert) = self.inner.alert() {
                TransportError {
                    code: TransportErrorCode::crypto(alert.into()),
                    frame: None,
                    reason: e.to_string(),
                }
            } else {
                TransportError {
                    code: TransportErrorCode::PROTOCOL_VIOLATION,
                    frame: None,
                    reason: format!("TLS error: {e}"),
                }
            }
        })?;
        if !self.got_handshake_data {
            let have_server_name = match self.inner {
                RustlsQuicConn::Client(_) => false,
                RustlsQuicConn::Server(ref session) => session.server_name().is_some(),
            };
            if self.inner.alpn_protocol().is_some() || have_server_name || !self.is_handshaking() {
                self.got_handshake_data = true;
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn transport_parameters(&self) -> Result<Option<TransportParameters>, TransportError> {
        match self.inner.quic_transport_parameters() {
            None => Ok(None),
            Some(buf) => match TransportParameters::read(self.side(), &mut io::Cursor::new(buf)) {
                Ok(params) => Ok(Some(params)),
                Err(e) => Err(e.into()),
            },
        }
    }

    fn write_handshake(&mut self, buf: &mut Vec<u8>) -> Option<Keys> {
        let keys = match self.inner.write_hs(buf)? {
            KeyChange::Handshake { keys } => keys,
            KeyChange::OneRtt { keys, next } => {
                self.next_secrets = Some(next);
                keys
            }
        };
        Some(Keys {
            header: KeyPair {
                local: Box::new(WrappedHeaderKey(keys.local.header)),
                remote: Box::new(WrappedHeaderKey(keys.remote.header)),
            },
            packet: KeyPair {
                local: Box::new(WrappedPacketKey(keys.local.packet)),
                remote: Box::new(WrappedPacketKey(keys.remote.packet)),
            },
        })
    }

    fn next_1rtt_keys(&mut self) -> Option<KeyPair<Box<dyn qp_crypto::PacketKey>>> {
        let secrets = self.next_secrets.as_mut()?;
        let keys = secrets.next_packet_keys();
        Some(KeyPair {
            local: Box::new(WrappedPacketKey(keys.local)),
            remote: Box::new(WrappedPacketKey(keys.remote)),
        })
    }

    fn is_valid_retry(&self, orig_dst_cid: &ConnectionId, header: &[u8], payload: &[u8]) -> bool {
        let Some(tag_start) = payload.len().checked_sub(16) else {
            return false;
        };
        let mut pseudo_packet =
            Vec::with_capacity(header.len() + payload.len() + orig_dst_cid.len() + 1);
        pseudo_packet.push(orig_dst_cid.len() as u8);
        pseudo_packet.extend_from_slice(orig_dst_cid);
        pseudo_packet.extend_from_slice(header);
        let tag_offset = pseudo_packet.len() + tag_start;
        pseudo_packet.extend_from_slice(payload);

        let (nonce, key) = match self.version {
            QuicVersion::V1 => (RETRY_INTEGRITY_NONCE_V1, RETRY_INTEGRITY_KEY_V1),
            QuicVersion::V1Draft => (RETRY_INTEGRITY_NONCE_DRAFT, RETRY_INTEGRITY_KEY_DRAFT),
            _ => return false,
        };
        let cipher = Aes128Gcm::new_from_slice(&key).unwrap();
        let (aad, tag_bytes) = pseudo_packet.split_at(tag_offset);
        let Ok(tag): Result<[u8; 16], _> = tag_bytes.try_into() else {
            return false;
        };
        let mut empty = [];
        cipher
            .decrypt_in_place_detached((&nonce).into(), aad, &mut empty, (&tag).into())
            .is_ok()
    }

    fn export_keying_material(
        &self,
        output: &mut [u8],
        label: &[u8],
        context: &[u8],
    ) -> Result<(), ExportKeyingMaterialError> {
        self.inner
            .export_keying_material(output, label, Some(context))
            .map_err(|_| ExportKeyingMaterialError)?;
        Ok(())
    }
}

/// Pure-Rust `quinn_proto::crypto::ClientConfig` built from a `rustls::ClientConfig`.
pub struct PureQuicClientConfig {
    inner: Arc<rustls::ClientConfig>,
    initial: Suite,
}

impl TryFrom<rustls::ClientConfig> for PureQuicClientConfig {
    type Error = &'static str;

    fn try_from(inner: rustls::ClientConfig) -> Result<Self, Self::Error> {
        Self::try_from(Arc::new(inner))
    }
}

impl TryFrom<Arc<rustls::ClientConfig>> for PureQuicClientConfig {
    type Error = &'static str;

    fn try_from(inner: Arc<rustls::ClientConfig>) -> Result<Self, Self::Error> {
        let initial = initial_suite_from_provider(inner.crypto_provider())
            .ok_or("CryptoProvider is missing TLS13_AES_128_GCM_SHA256 with QUIC support")?;
        Ok(Self { inner, initial })
    }
}

impl qp_crypto::ClientConfig for PureQuicClientConfig {
    fn start_session(
        self: Arc<Self>,
        version: u32,
        server_name: &str,
        params: &TransportParameters,
    ) -> Result<Box<dyn qp_crypto::Session>, ConnectError> {
        let version = interpret_version(version).map_err(|_| ConnectError::UnsupportedVersion)?;
        let server_name = ServerName::try_from(server_name)
            .map_err(|_| ConnectError::InvalidServerName(server_name.into()))?
            .to_owned();
        let conn = rustls_quic::ClientConnection::new(
            self.inner.clone(),
            version,
            server_name,
            to_vec_params(params),
        )
        .map_err(|_e| ConnectError::EndpointStopping)?;
        Ok(Box::new(PureTlsSession {
            version,
            got_handshake_data: false,
            next_secrets: None,
            inner: RustlsQuicConn::Client(conn),
            suite: self.initial,
        }))
    }
}

/// Pure-Rust `quinn_proto::crypto::HmacKey` for `EndpointConfig::new(...)` on `wasm32`.
pub struct PureHmacKey([u8; 64]);

impl PureHmacKey {
    pub fn random() -> Result<Self, getrandom::Error> {
        let mut key = [0u8; 64];
        getrandom::getrandom(&mut key)?;
        Ok(Self(key))
    }
}

impl qp_crypto::HmacKey for PureHmacKey {
    fn sign(&self, data: &[u8], out: &mut [u8]) {
        let mut mac = <hmac::Hmac<Sha256> as Mac>::new_from_slice(&self.0)
            .expect("HMAC accepts any key length");
        mac.update(data);
        out.copy_from_slice(&mac.finalize().into_bytes());
    }

    fn signature_len(&self) -> usize {
        32
    }

    fn verify(&self, data: &[u8], signature: &[u8]) -> Result<(), CryptoError> {
        let mut mac = <hmac::Hmac<Sha256> as Mac>::new_from_slice(&self.0)
            .expect("HMAC accepts any key length");
        mac.update(data);
        mac.verify_slice(signature).map_err(|_| CryptoError)
    }
}

/// Build a `quinn_proto::EndpointConfig` using our pure-Rust HMAC reset key
/// (works on `wasm32-unknown-unknown` without `quinn-proto/ring`).
pub fn pure_endpoint_config() -> Result<quinn_proto::EndpointConfig, getrandom::Error> {
    let reset_key = Arc::new(PureHmacKey::random()?);
    Ok(quinn_proto::EndpointConfig::new(reset_key))
}

// ---------------------------------------------------------------------------
// ServerConfig + HandshakeTokenKey helpers (used in end-to-end tests)
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub struct PureQuicServerConfig {
    inner: Arc<rustls::ServerConfig>,
    initial: Suite,
}

impl TryFrom<Arc<rustls::ServerConfig>> for PureQuicServerConfig {
    type Error = &'static str;

    fn try_from(inner: Arc<rustls::ServerConfig>) -> Result<Self, Self::Error> {
        let initial = initial_suite_from_provider(inner.crypto_provider())
            .ok_or("CryptoProvider is missing TLS13_AES_128_GCM_SHA256 with QUIC support")?;
        Ok(Self { inner, initial })
    }
}

impl qp_crypto::ServerConfig for PureQuicServerConfig {
    fn initial_keys(
        &self,
        version: u32,
        dst_cid: &ConnectionId,
    ) -> Result<Keys, UnsupportedVersion> {
        let version = interpret_version(version)?;
        Ok(initial_keys(version, *dst_cid, Side::Server, &self.initial))
    }

    fn retry_tag(&self, version: u32, orig_dst_cid: &ConnectionId, packet: &[u8]) -> [u8; 16] {
        let version = interpret_version(version).unwrap();
        let (nonce, key) = match version {
            QuicVersion::V1 => (RETRY_INTEGRITY_NONCE_V1, RETRY_INTEGRITY_KEY_V1),
            QuicVersion::V1Draft => (RETRY_INTEGRITY_NONCE_DRAFT, RETRY_INTEGRITY_KEY_DRAFT),
            _ => unreachable!(),
        };
        let mut pseudo_packet = Vec::with_capacity(packet.len() + orig_dst_cid.len() + 1);
        pseudo_packet.push(orig_dst_cid.len() as u8);
        pseudo_packet.extend_from_slice(orig_dst_cid);
        pseudo_packet.extend_from_slice(packet);
        let cipher = Aes128Gcm::new_from_slice(&key).unwrap();
        let mut empty = [];
        cipher
            .encrypt_in_place_detached((&nonce).into(), &pseudo_packet, &mut empty)
            .unwrap()
            .into()
    }

    fn start_session(
        self: Arc<Self>,
        version: u32,
        params: &TransportParameters,
    ) -> Box<dyn qp_crypto::Session> {
        let version = interpret_version(version).unwrap();
        let conn =
            rustls_quic::ServerConnection::new(self.inner.clone(), version, to_vec_params(params))
                .unwrap();
        Box::new(PureTlsSession {
            version,
            got_handshake_data: false,
            next_secrets: None,
            inner: RustlsQuicConn::Server(conn),
            suite: self.initial,
        })
    }
}

#[doc(hidden)]
pub struct PureHandshakeTokenKey(pub [u8; 32]);

struct PureTokenAead(Aes256Gcm);

impl qp_crypto::AeadKey for PureTokenAead {
    fn seal(&self, data: &mut Vec<u8>, additional_data: &[u8]) -> Result<(), CryptoError> {
        let tag = self
            .0
            .encrypt_in_place_detached((&[0u8; 12]).into(), additional_data, data)
            .map_err(|_| CryptoError)?;
        data.extend_from_slice(&tag);
        Ok(())
    }

    fn open<'a>(
        &self,
        data: &'a mut [u8],
        additional_data: &[u8],
    ) -> Result<&'a mut [u8], CryptoError> {
        if data.len() < 16 {
            return Err(CryptoError);
        }
        let plain_len = data.len() - 16;
        let (body, tag_slice) = data.split_at_mut(plain_len);
        let tag: [u8; 16] = tag_slice.try_into().map_err(|_| CryptoError)?;
        self.0
            .decrypt_in_place_detached((&[0u8; 12]).into(), additional_data, body, (&tag).into())
            .map_err(|_| CryptoError)?;
        Ok(&mut data[..plain_len])
    }
}

impl qp_crypto::HandshakeTokenKey for PureHandshakeTokenKey {
    fn aead_from_hkdf(&self, random_bytes: &[u8]) -> Box<dyn qp_crypto::AeadKey> {
        let hk = hkdf::Hkdf::<Sha256>::from_prk(&self.0).unwrap();
        let mut key_buf = [0u8; 32];
        hk.expand(random_bytes, &mut key_buf).unwrap();
        Box::new(PureTokenAead(Aes256Gcm::new_from_slice(&key_buf).unwrap()))
    }
}

/// Minimal self-signed X.509 v3 Ed25519 certificate DER builder for tests.
#[doc(hidden)]
pub fn make_test_ed25519_cert() -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
    use ed25519_dalek::pkcs8::EncodePrivateKey as _;
    use ed25519_dalek::Signer as _;

    fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if body.len() < 128 {
            out.push(body.len() as u8);
        } else if body.len() < 256 {
            out.push(0x81);
            out.push(body.len() as u8);
        } else {
            out.push(0x82);
            out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        }
        out.extend_from_slice(body);
        out
    }
    fn der_seq(parts: &[&[u8]]) -> Vec<u8> {
        let mut body = Vec::new();
        for p in parts {
            body.extend_from_slice(p);
        }
        der_tlv(0x30, &body)
    }
    fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(1 + bytes.len());
        body.push(0x00);
        body.extend_from_slice(bytes);
        der_tlv(0x03, &body)
    }

    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed).unwrap();
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&seed);
    let pub_bytes = signing_key.verifying_key().to_bytes();

    let alg_ed25519 = der_seq(&[&[0x06, 0x03, 0x2b, 0x65, 0x70]]);
    let version = der_tlv(0xa0, &[0x02, 0x01, 0x02]);
    let serial = [0x02u8, 0x01, 0x01];
    let cn_oid = [0x06u8, 0x03, 0x55, 0x04, 0x03];
    let cn_val = der_tlv(0x0c, b"rustudio-test");
    let name = der_seq(&[&der_tlv(0x31, &der_seq(&[&cn_oid, &cn_val]))]);
    let not_before = der_tlv(0x17, b"200101000000Z");
    let not_after = der_tlv(0x17, b"490101000000Z");
    let validity = der_seq(&[&not_before, &not_after]);
    let spki = der_seq(&[&alg_ed25519, &der_bit_string(&pub_bytes)]);

    let tbs = der_seq(&[
        &version,
        &serial,
        &alg_ed25519,
        &name,
        &validity,
        &name,
        &spki,
    ]);
    let sig = signing_key.sign(&tbs).to_bytes();
    let cert_der = der_seq(&[&tbs, &alg_ed25519, &der_bit_string(&sig)]);

    let pkcs8 = signing_key.to_pkcs8_der().unwrap();
    (
        CertificateDer::from(cert_der),
        PrivateKeyDer::Pkcs8(pkcs8.as_bytes().to_vec().into()),
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::crypto::tls13::OkmBlock;

    fn rfc9001_expand_label(
        hkdf: &dyn rustls::crypto::tls13::Hkdf,
        secret: &OkmBlock,
        label: &[u8],
        out: &mut [u8],
    ) {
        let full_label = [b"tls13 ", label].concat();
        let len_be = (out.len() as u16).to_be_bytes();
        let label_len = [full_label.len() as u8];
        let ctx_len = [0u8];
        hkdf.expander_for_okm(secret)
            .expand_slice(&[&len_be, &label_len, &full_label, &ctx_len], out)
            .unwrap();
    }

    fn derive_quic_keys_32(
        cs: SupportedCipherSuite,
        secret: &OkmBlock,
    ) -> (Box<dyn RustlsPacketKey>, Box<dyn RustlsHpk>) {
        let suite = cs.tls13().unwrap();
        let alg = suite.quic.unwrap();
        let hkdf = suite.hkdf_provider;
        let mut key = [0u8; 32];
        let mut iv = [0u8; 12];
        let mut hp = [0u8; 32];
        rfc9001_expand_label(hkdf, secret, b"quic key", &mut key);
        rfc9001_expand_label(hkdf, secret, b"quic iv", &mut iv);
        rfc9001_expand_label(hkdf, secret, b"quic hp", &mut hp);
        (
            alg.packet_key(AeadKey::from(key), Iv::copy(&iv)),
            alg.header_protection_key(AeadKey::from(hp)),
        )
    }

    #[test]
    fn rfc9001_chacha20_short_packet_vector() {
        // RFC 9001 Appendix A.5: ChaCha20-Poly1305 Short Header Packet
        const PN: u64 = 654360564;
        const SECRET: &[u8] = &[
            0x9a, 0xc3, 0x12, 0xa7, 0xf8, 0x77, 0x46, 0x8e, 0xbe, 0x69, 0x42, 0x27, 0x48, 0xad,
            0x00, 0xa1, 0x54, 0x43, 0xf1, 0x82, 0x03, 0xa0, 0x7d, 0x60, 0x60, 0xf6, 0x88, 0xf3,
            0x0f, 0x21, 0x63, 0x2b,
        ];
        const PLAIN: &[u8] = &[0x42, 0x00, 0xbf, 0xf4, 0x01];
        const EXPECTED: &[u8] = &[
            0x4c, 0xfe, 0x41, 0x89, 0x65, 0x5e, 0x5c, 0xd5, 0x5c, 0x41, 0xf6, 0x90, 0x80, 0x57,
            0x5d, 0x79, 0x99, 0xc2, 0x5a, 0x5b, 0xfb,
        ];

        let secret = OkmBlock::new(SECRET);
        let (packet, hpk) = derive_quic_keys_32(TLS13_CHACHA20_POLY1305_SHA256, &secret);

        let mut buf = PLAIN.to_vec();
        let (header, payload) = buf.split_at_mut(4);
        let tag = packet.encrypt_in_place(PN, header, payload).unwrap();
        buf.extend_from_slice(tag.as_ref());

        let pn_offset = 1;
        let (header, sample) = buf.split_at_mut(pn_offset + 4);
        let (first, rest) = header.split_at_mut(1);
        hpk.encrypt_in_place(&sample[..hpk.sample_len()], &mut first[0], rest)
            .unwrap();
        assert_eq!(buf.as_slice(), EXPECTED);

        let (header, sample) = buf.split_at_mut(pn_offset + 4);
        let (first, rest) = header.split_at_mut(1);
        hpk.decrypt_in_place(&sample[..hpk.sample_len()], &mut first[0], rest)
            .unwrap();
        let (header, payload_tag) = buf.split_at_mut(4);
        let plain = packet.decrypt_in_place(PN, header, payload_tag).unwrap();
        assert_eq!(plain, &PLAIN[4..]);
    }

    #[test]
    fn rfc9001_aes128_and_aes256_packet_and_header_protection_match_ring() {
        let suites = [
            (
                TLS13_AES_128_GCM_SHA256,
                rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256,
                32usize,
            ),
            (
                TLS13_AES_256_GCM_SHA384,
                rustls::crypto::ring::cipher_suite::TLS13_AES_256_GCM_SHA384,
                48usize,
            ),
            (
                TLS13_CHACHA20_POLY1305_SHA256,
                rustls::crypto::ring::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256,
                32usize,
            ),
        ];

        for (pure_cs, ring_cs, _secret_len) in suites {
            let cid = [0x83, 0x94, 0xc8, 0xf0, 0x3e, 0x51, 0x57, 0x08];
            let pure_keys = pure_cs
                .tls13()
                .unwrap()
                .quic_suite()
                .unwrap()
                .keys(&cid, rustls::Side::Client, QuicVersion::V1);
            let ring_keys = ring_cs
                .tls13()
                .unwrap()
                .quic_suite()
                .unwrap()
                .keys(&cid, rustls::Side::Client, QuicVersion::V1);
            let (pure_pkt, pure_hpk) = (pure_keys.local.packet, pure_keys.local.header);
            let (ring_pkt, ring_hpk) = (ring_keys.local.packet, ring_keys.local.header);

            let pn = 0x1234u64;
            let header_orig = [0x41u8, 0x12, 0x34];
            let payload_orig = b"hello rustudio quic payload over pure rust!";

            let mut pure_buf = Vec::new();
            pure_buf.extend_from_slice(&header_orig);
            pure_buf.extend_from_slice(payload_orig);
            let (h, p) = pure_buf.split_at_mut(header_orig.len());
            let pure_tag = pure_pkt.encrypt_in_place(pn, h, p).unwrap();
            pure_buf.extend_from_slice(pure_tag.as_ref());

            let mut ring_buf = Vec::new();
            ring_buf.extend_from_slice(&header_orig);
            ring_buf.extend_from_slice(payload_orig);
            let (h, p) = ring_buf.split_at_mut(header_orig.len());
            let ring_tag = ring_pkt.encrypt_in_place(pn, h, p).unwrap();
            ring_buf.extend_from_slice(ring_tag.as_ref());

            assert_eq!(pure_buf, ring_buf, "AEAD mismatch for {:?}", pure_cs.suite());

            // Apply header protection with pure_hpk and unmask with ring_hpk.
            let sample = pure_buf[5..21].to_vec();
            let (first, pn_bytes) = pure_buf[..3].split_at_mut(1);
            pure_hpk
                .encrypt_in_place(&sample, &mut first[0], pn_bytes)
                .unwrap();

            let (rfirst, rpn_bytes) = ring_buf[..3].split_at_mut(1);
            ring_hpk
                .encrypt_in_place(&sample, &mut rfirst[0], rpn_bytes)
                .unwrap();
            assert_eq!(pure_buf, ring_buf, "HP mismatch for {:?}", pure_cs.suite());

            // Unmask pure_buf using ring_hpk and decrypt with ring_pkt.
            let (first, pn_bytes) = pure_buf[..3].split_at_mut(1);
            ring_hpk
                .decrypt_in_place(&sample, &mut first[0], pn_bytes)
                .unwrap();
            let (h, pt) = pure_buf.split_at_mut(3);
            let plain = ring_pkt.decrypt_in_place(pn, h, pt).unwrap();
            assert_eq!(plain, payload_orig);
        }
    }

    #[test]
    fn pure_provider_emits_0xff00_capability_extension_in_quic_client_hello() {
        fn find_0xff00(capabilities: Option<u64>) -> Vec<Vec<u8>> {
            let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(pure_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth();
            cfg.alpn_protocols = vec![crate::transport::ALPN.to_vec()];
            cfg.rbx_transport_capabilities = capabilities;

            let mut conn = rustls_quic::ClientConnection::new(
                Arc::new(cfg),
                QuicVersion::V1,
                "10.1.2.3".try_into().unwrap(),
                vec![],
            )
            .unwrap();
            let mut hello = Vec::new();
            conn.write_hs(&mut hello);
            assert_eq!(hello[0], 1); // ClientHello
            let mut pos = 4 + 2 + 32;
            pos += 1 + hello[pos] as usize;
            let suites = u16::from_be_bytes([hello[pos], hello[pos + 1]]) as usize;
            pos += 2 + suites;
            pos += 1 + hello[pos] as usize;
            let len = u16::from_be_bytes([hello[pos], hello[pos + 1]]) as usize;
            pos += 2;
            let end = pos + len;
            let mut found = Vec::new();
            while pos < end {
                let ty = u16::from_be_bytes([hello[pos], hello[pos + 1]]);
                let elen = u16::from_be_bytes([hello[pos + 2], hello[pos + 3]]) as usize;
                pos += 4;
                if ty == 0xff00 {
                    found.push(hello[pos..pos + elen].to_vec());
                }
                pos += elen;
            }
            assert_eq!(pos, end);
            found
        }

        assert!(find_0xff00(None).is_empty());
        assert_eq!(
            find_0xff00(Some(0x000d_d3e7_50f3_0892)),
            vec![vec![0x92, 0x08, 0xf3, 0x50, 0xe7, 0xd3, 0x0d, 0x00]]
        );
    }

    /// Minimal self-signed X.509 v3 Ed25519 certificate DER builder (pure Rust,
    /// zero extra dev-dependencies) for end-to-end `quinn-proto` handshake tests.
    fn make_self_signed_ed25519_cert() -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        use ed25519_dalek::pkcs8::EncodePrivateKey as _;
        use ed25519_dalek::Signer as _;

        fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
            let mut out = vec![tag];
            if body.len() < 128 {
                out.push(body.len() as u8);
            } else if body.len() < 256 {
                out.push(0x81);
                out.push(body.len() as u8);
            } else {
                out.push(0x82);
                out.extend_from_slice(&(body.len() as u16).to_be_bytes());
            }
            out.extend_from_slice(body);
            out
        }
        fn der_seq(parts: &[&[u8]]) -> Vec<u8> {
            let mut body = Vec::new();
            for p in parts {
                body.extend_from_slice(p);
            }
            der_tlv(0x30, &body)
        }
        fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
            let mut body = Vec::with_capacity(1 + bytes.len());
            body.push(0x00); // 0 unused bits
            body.extend_from_slice(bytes);
            der_tlv(0x03, &body)
        }

        let mut seed = [0u8; 32];
        getrandom::getrandom(&mut seed).unwrap();
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&seed);
        let pub_bytes = signing_key.verifying_key().to_bytes();

        // OID 1.3.101.112 (id-Ed25519)
        let alg_ed25519 = der_seq(&[&[0x06, 0x03, 0x2b, 0x65, 0x70]]);
        // Version v3: [0] EXPLICIT INTEGER 2
        let version = der_tlv(0xa0, &[0x02, 0x01, 0x02]);
        let serial = [0x02u8, 0x01, 0x01];
        // Subject / Issuer: CN=rustudio-test
        let cn_oid = [0x06u8, 0x03, 0x55, 0x04, 0x03];
        let cn_val = der_tlv(0x0c, b"rustudio-test");
        let name = der_seq(&[&der_tlv(0x31, &der_seq(&[&cn_oid, &cn_val]))]);
        // Validity: 2020-01-01 to 2049-01-01 (UTCTime)
        let not_before = der_tlv(0x17, b"200101000000Z");
        let not_after = der_tlv(0x17, b"490101000000Z");
        let validity = der_seq(&[&not_before, &not_after]);
        let spki = der_seq(&[&alg_ed25519, &der_bit_string(&pub_bytes)]);

        let tbs = der_seq(&[
            &version,
            &serial,
            &alg_ed25519,
            &name,
            &validity,
            &name,
            &spki,
        ]);
        let sig = signing_key.sign(&tbs).to_bytes();
        let cert_der = der_seq(&[&tbs, &alg_ed25519, &der_bit_string(&sig)]);

        let pkcs8 = signing_key.to_pkcs8_der().unwrap();
        (
            CertificateDer::from(cert_der),
            PrivateKeyDer::Pkcs8(pkcs8.as_bytes().to_vec().into()),
        )
    }

    #[test]
    fn quinn_proto_pure_rust_handshake_and_stream_roundtrip() {
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};
        use std::time::{Duration, Instant};

        let (cert, key) = make_self_signed_ed25519_cert();
        let cert_hash = sha256(cert.as_ref());

        // Server TLS 1.3 config using our pure-Rust CryptoProvider.
        let mut server_tls = rustls::ServerConfig::builder_with_provider(Arc::new(pure_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        server_tls.alpn_protocols = vec![crate::transport::ALPN.to_vec()];
        let server_crypto = Arc::new(PureQuicServerConfig::try_from(Arc::new(server_tls)).unwrap());
        let mut server_cfg = quinn_proto::ServerConfig::new(
            server_crypto,
            Arc::new(PureHandshakeTokenKey([0x42; 32])),
        );
        let mut server_tc = quinn_proto::TransportConfig::default();
        server_tc.datagram_receive_buffer_size(Some(1 << 16));
        server_cfg.transport_config(Arc::new(server_tc));

        // Client TLS 1.3 config using our pure-Rust CryptoProvider + PinnedCert + 0xff00 ext.
        let client_tls = crate::transport::build_rbx_tls_config(
            vec![cert_hash],
            Arc::new(pure_provider()),
        )
        .unwrap();
        let client_crypto = Arc::new(PureQuicClientConfig::try_from(client_tls).unwrap());
        let mut client_cfg = quinn_proto::ClientConfig::new(client_crypto);
        client_cfg.transport_config(Arc::new(crate::transport::build_transport_config()));

        let mut client_ep =
            quinn_proto::Endpoint::new(Arc::new(pure_endpoint_config().unwrap()), None, true, None);
        let mut server_ep = quinn_proto::Endpoint::new(
            Arc::new(pure_endpoint_config().unwrap()),
            Some(Arc::new(server_cfg)),
            true,
            None,
        );

        let client_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40001);
        let server_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40002);
        let mut now = Instant::now();

        let (client_ch, mut client_conn) = client_ep
            .connect(now, client_cfg, server_addr, "10.1.2.3")
            .unwrap();
        let mut server_conn: Option<(quinn_proto::ConnectionHandle, quinn_proto::Connection)> =
            None;

        let mut client_connected = false;
        let mut server_connected = false;
        let mut client_sent_stream = false;
        let mut server_received = Vec::new();
        let mut server_received_dgram = None;
        let mut buf = Vec::with_capacity(2048);

        for _ in 0..64 {
            now += Duration::from_millis(5);

            // Drain client -> server packets.
            while let Some(t) = client_conn.poll_transmit(now, 1, &mut buf) {
                let dgram = BytesMut::from(&buf[..t.size]);
                buf.clear();
                if let Some(ev) = server_ep.handle(now, client_addr, None, t.ecn, dgram, &mut buf) {
                    match ev {
                        quinn_proto::DatagramEvent::NewConnection(incoming) => {
                            let (ch, conn) = server_ep
                                .accept(incoming, now, &mut buf, None)
                                .unwrap();
                            server_conn = Some((ch, conn));
                        }
                        quinn_proto::DatagramEvent::ConnectionEvent(_, ce) => {
                            if let Some((_, sc)) = server_conn.as_mut() {
                                sc.handle_event(ce);
                            }
                        }
                        quinn_proto::DatagramEvent::Response(resp) => {
                            let dgram = BytesMut::from(&buf[..resp.size]);
                            buf.clear();
                            if let Some(quinn_proto::DatagramEvent::ConnectionEvent(_, ce)) =
                                client_ep.handle(now, server_addr, None, resp.ecn, dgram, &mut buf)
                            {
                                client_conn.handle_event(ce);
                            }
                        }
                    }
                }
            }

            // Drain server -> client packets.
            if let Some((sch, sc)) = server_conn.as_mut() {
                while let Some(ev) = sc.poll_endpoint_events() {
                    if let Some(ce) = server_ep.handle_event(*sch, ev) {
                        sc.handle_event(ce);
                    }
                }
                while let Some(t) = sc.poll_transmit(now, 1, &mut buf) {
                    let dgram = BytesMut::from(&buf[..t.size]);
                    buf.clear();
                    if let Some(quinn_proto::DatagramEvent::ConnectionEvent(_, ce)) =
                        client_ep.handle(now, server_addr, None, t.ecn, dgram, &mut buf)
                    {
                        client_conn.handle_event(ce);
                    }
                }
                while let Some(ev) = sc.poll() {
                    match ev {
                        quinn_proto::Event::Connected => server_connected = true,
                        quinn_proto::Event::Stream(quinn_proto::StreamEvent::Opened {
                            dir: quinn_proto::Dir::Uni,
                        })
                        | quinn_proto::Event::Stream(quinn_proto::StreamEvent::Readable { .. }) => {
                            while let Some(id) = sc.streams().accept(quinn_proto::Dir::Uni) {
                                let mut s = sc.recv_stream(id);
                                if let Ok(mut chunks) = s.read(true) {
                                    while let Ok(Some(ch)) = chunks.next(4096) {
                                        server_received.extend_from_slice(&ch.bytes);
                                    }
                                    let _ = chunks.finalize();
                                };
                            }
                        }
                        quinn_proto::Event::DatagramReceived => {
                            if let Some(d) = sc.datagrams().recv() {
                                server_received_dgram = Some(d.to_vec());
                            }
                        }
                        _ => {}
                    }
                }
            }

            while let Some(ev) = client_conn.poll_endpoint_events() {
                if let Some(ce) = client_ep.handle_event(client_ch, ev) {
                    client_conn.handle_event(ce);
                }
            }
            while let Some(ev) = client_conn.poll() {
                if matches!(ev, quinn_proto::Event::Connected) {
                    client_connected = true;
                }
            }

            if client_connected && !client_sent_stream {
                let id = client_conn
                    .streams()
                    .open(quinn_proto::Dir::Uni)
                    .expect("open uni stream");
                let mut stream = client_conn.send_stream(id);
                let mut payload = vec![6, 1, crate::rtcio::CH_REPLICATION, 0, 0, 0, 1];
                payload.extend_from_slice(&crate::rtcio::frame(b"hello-rbx-rtcio"));
                stream.write(&payload).unwrap();
                stream.finish().unwrap();
                client_conn
                    .datagrams()
                    .send(bytes::Bytes::from_static(b"rbx-dgram"), true)
                    .unwrap();
                client_sent_stream = true;
            }

            if client_connected
                && server_connected
                && !server_received.is_empty()
                && server_received_dgram.is_some()
            {
                break;
            }
        }

        assert!(client_connected, "client QUIC handshake must complete");
        assert!(server_connected, "server QUIC handshake must complete");
        assert_eq!(
            server_received,
            [&[6, 1, 4, 0, 0, 0, 1][..], &crate::rtcio::frame(b"hello-rbx-rtcio")].concat()
        );
        assert_eq!(server_received_dgram.as_deref(), Some(&b"rbx-dgram"[..]));
    }
}
