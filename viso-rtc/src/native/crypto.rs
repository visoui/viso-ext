//! The call's crypto where the system has none the stack takes: pure Rust,
//! with DTLS from the stack's own DTLS crate, SRTP's ciphers and hashes
//! from RustCrypto, and the call's certificate made here.

use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use aes_gcm::aead::consts::{U12, U16};
use aes_gcm::aead::{AeadInOut, Nonce, Tag};
use aes_gcm::{Aes128Gcm, Aes256Gcm};
use ctr::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, Mac};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::EncodePrivateKey;
use sha1::{Digest, Sha1};
use sha2::Sha256;
use str0m::config::{CryptoProvider, DtlsCert};
use str0m::crypto::dtls::{
    DtlsImplError, DtlsInstance, DtlsOutput, DtlsProvider, DtlsVersion, ProtocolVersion,
};
use str0m::crypto::{
    AeadAes128GcmCipher, AeadAes256GcmCipher, Aes128CmSha1_80Cipher, CryptoError, Sha1HmacProvider,
    Sha1Provider, Sha256Provider, SrtpProvider, SupportedAeadAes128Gcm, SupportedAeadAes256Gcm,
    SupportedAes128CmSha1_80,
};

/// The provider the call's stack takes.
pub(super) fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: std::sync::OnceLock<Arc<CryptoProvider>> = std::sync::OnceLock::new();
    PROVIDER
        .get_or_init(|| {
            Arc::new(CryptoProvider {
                srtp_provider: &Srtp,
                sha1_hmac_provider: &Hashes,
                sha1_provider: &Hashes,
                sha256_provider: &Hashes,
                dtls_provider: &Dtls,
            })
        })
        .clone()
}

#[derive(Debug)]
struct Hashes;

impl Sha1Provider for Hashes {
    fn sha1(&self, data: &[u8]) -> [u8; 20] {
        Sha1::digest(data).into()
    }
}

impl Sha256Provider for Hashes {
    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        Sha256::digest(data).into()
    }
}

impl Sha1HmacProvider for Hashes {
    fn sha1_hmac(&self, key: &[u8], payloads: &[&[u8]]) -> [u8; 20] {
        let mut mac =
            <Hmac<Sha1> as KeyInit>::new_from_slice(key).expect("HMAC takes a key of any length");
        for payload in payloads {
            mac.update(payload);
        }
        mac.finalize().into_bytes().into()
    }
}

#[derive(Debug)]
struct Srtp;

impl SrtpProvider for Srtp {
    fn aes_128_cm_sha1_80(&self) -> &'static dyn SupportedAes128CmSha1_80 {
        &Srtp
    }

    fn aead_aes_128_gcm(&self) -> &'static dyn SupportedAeadAes128Gcm {
        &Srtp
    }

    fn aead_aes_256_gcm(&self) -> &'static dyn SupportedAeadAes256Gcm {
        &Srtp
    }

    fn srtp_aes_128_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        let cipher = aes::Aes128::new_from_slice(key).expect("an AES-128 key");
        ecb_round(&cipher, input, output);
    }

    fn srtp_aes_256_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        let cipher = aes::Aes256::new_from_slice(key).expect("an AES-256 key");
        ecb_round(&cipher, input, output);
    }
}

/// `input`'s one block enciphered, then the block a padded ECB pass ends
/// with: what the stack takes from a block cipher.
fn ecb_round(cipher: &impl BlockCipherEncrypt<BlockSize = U16>, input: &[u8], output: &mut [u8]) {
    let mut block = Array::try_from(&input[..16]).expect("an AES block");
    cipher.encrypt_block(&mut block);
    output[..16].copy_from_slice(&block);
    let mut padding = Array::from([0x10u8; 16]);
    cipher.encrypt_block(&mut padding);
    output[16..32].copy_from_slice(&padding);
}

impl SupportedAes128CmSha1_80 for Srtp {
    fn create_cipher(&self, key: [u8; 16], _encrypt: bool) -> Box<dyn Aes128CmSha1_80Cipher> {
        Box::new(CounterMode { key })
    }
}

impl SupportedAeadAes128Gcm for Srtp {
    fn create_cipher(&self, key: [u8; 16], _encrypt: bool) -> Box<dyn AeadAes128GcmCipher> {
        Box::new(Gcm(Aes128Gcm::new(&key.into())))
    }
}

impl SupportedAeadAes256Gcm for Srtp {
    fn create_cipher(&self, key: [u8; 32], _encrypt: bool) -> Box<dyn AeadAes256GcmCipher> {
        Box::new(Gcm(Aes256Gcm::new(&key.into())))
    }
}

/// AES-128 in counter mode: the same both ways.
struct CounterMode {
    key: [u8; 16],
}

impl std::fmt::Debug for CounterMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CounterMode").finish_non_exhaustive()
    }
}

impl Aes128CmSha1_80Cipher for CounterMode {
    fn encrypt(
        &mut self,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        let out = &mut output[..input.len()];
        out.copy_from_slice(input);
        ctr::Ctr128BE::<aes::Aes128>::new(&self.key.into(), iv.into()).apply_keystream(out);
        Ok(())
    }

    fn decrypt(
        &mut self,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        self.encrypt(iv, input, output)
    }
}

/// AES-GCM, in place in the output: the tag follows what it seals.
struct Gcm<C>(C);

impl<C> std::fmt::Debug for Gcm<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gcm").finish_non_exhaustive()
    }
}

const TAG: usize = 16;

impl<C: AeadInOut<NonceSize = U12, TagSize = U16>> Gcm<C> {
    fn seal(
        &self,
        iv: &[u8; 12],
        aad: &[u8],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        let (body, rest) = output.split_at_mut(input.len());
        body.copy_from_slice(input);
        let tag = self
            .0
            .encrypt_inout_detached(&Nonce::<C>::from(*iv), aad, body.into())
            .map_err(|_| CryptoError::Other("AES-GCM sealing failed".into()))?;
        rest[..TAG].copy_from_slice(&tag);
        Ok(())
    }

    fn open(
        &self,
        iv: &[u8; 12],
        aads: &[&[u8]],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<usize, CryptoError> {
        let Some(len) = input.len().checked_sub(TAG) else {
            return Err(CryptoError::Other(
                "AES-GCM input shorter than its tag".into(),
            ));
        };
        let (body, tag) = input.split_at(len);
        let out = &mut output[..len];
        out.copy_from_slice(body);
        let joined;
        let aad = match aads {
            [one] => *one,
            many => {
                joined = many.concat();
                &joined[..]
            }
        };
        let tag = Tag::<C>::try_from(tag).expect("a GCM tag");
        self.0
            .decrypt_inout_detached(&Nonce::<C>::from(*iv), aad, out.into(), &tag)
            .map_err(|_| CryptoError::Other("AES-GCM opening failed".into()))?;
        Ok(len)
    }
}

impl AeadAes128GcmCipher for Gcm<Aes128Gcm> {
    fn encrypt(
        &mut self,
        iv: &[u8; 12],
        aad: &[u8],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        self.seal(iv, aad, input, output)
    }

    fn decrypt(
        &mut self,
        iv: &[u8; 12],
        aads: &[&[u8]],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<usize, CryptoError> {
        self.open(iv, aads, input, output)
    }
}

impl AeadAes256GcmCipher for Gcm<Aes256Gcm> {
    fn encrypt(
        &mut self,
        iv: &[u8; 12],
        aad: &[u8],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        self.seal(iv, aad, input, output)
    }

    fn decrypt(
        &mut self,
        iv: &[u8; 12],
        aads: &[&[u8]],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<usize, CryptoError> {
        self.open(iv, aads, input, output)
    }
}

#[derive(Debug)]
struct Dtls;

impl DtlsProvider for Dtls {
    fn generate_certificate(&self) -> Option<DtlsCert> {
        certificate()
    }

    fn new_dtls(
        &self,
        cert: &DtlsCert,
        now: Instant,
        version: DtlsVersion,
        mtu: Option<usize>,
    ) -> Result<Box<dyn DtlsInstance>, CryptoError> {
        // ICE has already shown the path goes both ways: no cookie needed.
        let mut builder = dimpl::Config::builder().use_server_cookie(false);
        if let Some(mtu) = mtu {
            builder = builder.mtu(mtu);
        }
        let config = Arc::new(
            builder
                .build()
                .map_err(|e| CryptoError::Other(format!("DTLS setup failed: {e}")))?,
        );
        let cert = cert.clone();
        let dtls = match version {
            DtlsVersion::Dtls12 => dimpl::Dtls::new_12(config, cert, now),
            DtlsVersion::Dtls13 => dimpl::Dtls::new_13(config, cert, now),
            DtlsVersion::Auto => dimpl::Dtls::new_auto(config, cert, now),
            other => return Err(CryptoError::Other(format!("no DTLS {other}"))),
        };
        Ok(Box::new(Session(dtls)))
    }
}

/// A call's DTLS session.
struct Session(dimpl::Dtls);

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

impl DtlsInstance for Session {
    fn set_active(&mut self, active: bool) {
        self.0.set_active(active);
    }

    fn handle_packet(&mut self, packet: &[u8]) -> Result<(), DtlsImplError> {
        self.0.handle_packet(packet)
    }

    fn poll_output<'a>(&mut self, buf: &'a mut [u8]) -> DtlsOutput<'a> {
        self.0.poll_output(buf)
    }

    fn handle_timeout(&mut self, now: Instant) -> Result<(), DtlsImplError> {
        self.0.handle_timeout(now)
    }

    fn send_application_data(&mut self, data: &[u8]) -> Result<usize, DtlsImplError> {
        self.0.send_application_data(data)
    }

    fn is_active(&self) -> bool {
        self.0.is_active()
    }

    fn protocol_version(&self) -> Option<ProtocolVersion> {
        self.0.protocol_version()
    }

    fn is_closing(&self) -> bool {
        self.0.is_closing()
    }

    fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    fn close(&mut self) -> Result<(), DtlsImplError> {
        self.0.close()
    }
}

/// A self-signed certificate for the call, ECDSA on P-256, valid for a
/// year: the other side trusts it by the fingerprint the description
/// carries, not by who signed it.
fn certificate() -> Option<DtlsCert> {
    let key = loop {
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).ok()?;
        if let Ok(key) = SigningKey::from_slice(&secret) {
            break key;
        }
    };
    // Unique across every certificate anywhere, as some browsers ask.
    let mut serial = [0u8; 16];
    getrandom::fill(&mut serial).ok()?;
    serial[0] = (serial[0] & 0x7f) | 0x40;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let name = der(
        0x30,
        &der(
            0x31,
            &der(
                0x30,
                &[der(0x06, &[0x55, 0x04, 0x03]), der(0x0c, b"viso")].concat(),
            ),
        ),
    );
    let algorithm = der(
        0x30,
        &der(0x06, &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]),
    );
    let point = key.verifying_key().to_sec1_point(false);
    let public_key = der(
        0x30,
        &[
            der(
                0x30,
                &[
                    der(0x06, &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]),
                    der(0x06, &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]),
                ]
                .concat(),
            ),
            bits(point.as_bytes()),
        ]
        .concat(),
    );
    let validity = der(
        0x30,
        &[
            der(0x17, utc_time(now.saturating_sub(24 * 3600)).as_bytes()),
            der(0x17, utc_time(now + 365 * 24 * 3600).as_bytes()),
        ]
        .concat(),
    );
    let tbs = der(
        0x30,
        &[
            der(0xa0, &der(0x02, &[2])),
            der(0x02, &serial),
            algorithm.clone(),
            name.clone(),
            validity,
            name,
            public_key,
        ]
        .concat(),
    );
    let signature: Signature = key.sign(&tbs);
    let certificate = der(
        0x30,
        &[tbs, algorithm, bits(signature.to_der().as_bytes())].concat(),
    );
    let private_key = key.to_pkcs8_der().ok()?.as_bytes().to_vec();
    Some(DtlsCert {
        certificate,
        private_key,
    })
}

/// A DER element: `tag`, the length, then `body`.
fn der(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = body.len();
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let skip = bytes.iter().take_while(|b| **b == 0).count();
        out.push(0x80 | (bytes.len() - skip) as u8);
        out.extend_from_slice(&bytes[skip..]);
    }
    out.extend_from_slice(body);
    out
}

/// A DER bit string of whole bytes.
fn bits(bytes: &[u8]) -> Vec<u8> {
    der(0x03, &[&[0u8][..], bytes].concat())
}

/// `secs` since the Unix epoch as an X.509 UTCTime, `YYMMDDHHMMSSZ`.
fn utc_time(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rest = secs % 86_400;
    // Days to a civil date, the proleptic Gregorian calendar.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{:02}{month:02}{day:02}{:02}{:02}{:02}Z",
        year % 100,
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use str0m::config::CryptoProvider;
    use str0m::crypto::{AeadAes128GcmCipher, Aes128CmSha1_80Cipher};
    use str0m::net::{Protocol, Receive};
    use str0m::{Candidate, Event, Input, Output, Rtc};

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn counter_mode_gives_the_specified_keystream() {
        let key: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
        let iv: [u8; 16] = hex("f0f1f2f3f4f5f6f7f8f9fafbfcfd0000").try_into().unwrap();
        let mut cipher = super::CounterMode { key };
        let mut out = [0u8; 48];
        cipher.encrypt(&iv, &[0u8; 48], &mut out).unwrap();
        assert_eq!(
            out[..],
            hex(
                "e03ead0935c95e80e166b16dd92b4eb4d23513162b02d0f72a43a2fe4a5f97ab41e95b3bb0a2e8dd477901e4fca894c0"
            )[..]
        );
    }

    #[test]
    fn gcm_seals_and_opens_as_specified() {
        use aes_gcm::KeyInit;
        let key: [u8; 16] = hex("feffe9928665731c6d6a8f9467308308").try_into().unwrap();
        let iv: [u8; 12] = hex("cafebabefacedbaddecaf888").try_into().unwrap();
        let aad = hex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
        let plain = hex(
            "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
        );
        let sealed = hex(
            "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e0915bc94fbc3221a5db94fae95ae7121a47",
        );
        let mut cipher = super::Gcm(aes_gcm::Aes128Gcm::new(&key.into()));
        let mut out = vec![0u8; sealed.len()];
        cipher.encrypt(&iv, &aad, &plain, &mut out).unwrap();
        assert_eq!(out, sealed);
        let mut back = vec![0u8; sealed.len()];
        let (head, tail) = aad.split_at(7);
        let n = cipher
            .decrypt(&iv, &[head, tail], &sealed, &mut back)
            .unwrap();
        assert_eq!(back[..n], plain[..]);
        let mut forged = sealed.clone();
        forged[3] ^= 1;
        assert!(cipher.decrypt(&iv, &[&aad], &forged, &mut back).is_err());
    }

    #[test]
    fn utc_time_is_the_civil_date() {
        assert_eq!(super::utc_time(0), "700101000000Z");
        assert_eq!(super::utc_time(951_782_400), "000229000000Z");
        assert_eq!(super::utc_time(1_796_615_921), "261207035841Z");
    }

    #[test]
    fn der_lengths_take_as_many_bytes_as_they_need() {
        assert_eq!(super::der(0x04, &[1, 2]), [0x04, 2, 1, 2]);
        assert_eq!(&super::der(0x04, &[0; 200])[..3], [0x04, 0x81, 200]);
        assert_eq!(&super::der(0x04, &[0; 300])[..4], [0x04, 0x82, 1, 44]);
    }

    /// A call between two stacks in memory, each with `providers`' crypto
    /// or the stack's own: DTLS through, a data channel open, a message
    /// across.
    fn call(providers: [Option<Arc<CryptoProvider>>; 2]) {
        let start = Instant::now();
        let mut now = start;
        let [left, right] = providers.map(|provider| {
            let builder = Rtc::builder();
            let builder = match provider {
                Some(provider) => builder.set_crypto_provider(provider),
                None => builder,
            };
            builder.build(start)
        });
        let mut sides = [left, right];
        let addrs = [
            "10.0.0.1:5000".parse().unwrap(),
            "10.0.0.2:5000".parse().unwrap(),
        ];
        for (side, addr) in sides.iter_mut().zip(addrs) {
            side.add_local_candidate(Candidate::host(addr, "udp").unwrap());
        }
        let mut api = sides[0].sdp_api();
        let channel = api.add_channel("pure".into());
        let (offer, pending) = api.apply().unwrap();
        let answer = sides[1].sdp_api().accept_offer(offer).unwrap();
        sides[0].sdp_api().accept_answer(pending, answer).unwrap();

        let mut sent = false;
        while now < start + Duration::from_secs(10) {
            let mut next = start + Duration::from_secs(3600);
            for at in 0..2 {
                loop {
                    match sides[at].poll_output().unwrap() {
                        Output::Timeout(when) => {
                            next = next.min(when);
                            break;
                        }
                        Output::Transmit(transmit) => {
                            let receive = Receive::new(
                                Protocol::Udp,
                                transmit.source,
                                transmit.destination,
                                &transmit.contents,
                            )
                            .unwrap();
                            sides[1 - at]
                                .handle_input(Input::Receive(now, receive))
                                .unwrap();
                        }
                        Output::Event(Event::ChannelOpen(id, _)) if at == 0 => {
                            assert_eq!(id, channel);
                            let mut open = sides[0].channel(id).unwrap();
                            assert!(open.write(false, b"across").unwrap());
                            sent = true;
                        }
                        Output::Event(Event::ChannelData(data)) => {
                            assert!(sent);
                            assert_eq!(data.data, b"across");
                            return;
                        }
                        Output::Event(_) => {}
                    }
                }
            }
            now = next.max(now);
            for side in &mut sides {
                side.handle_input(Input::Timeout(now)).unwrap();
            }
        }
        panic!("the message did not come across");
    }

    #[test]
    fn two_calls_on_the_pure_provider_carry_a_channel() {
        call([Some(super::provider()), Some(super::provider())]);
    }

    #[test]
    fn the_pure_provider_calls_another() {
        #[cfg(any(target_vendor = "apple", windows))]
        call([Some(super::provider()), None]);
        #[cfg(any(target_vendor = "apple", windows))]
        call([None, Some(super::provider())]);
    }
}
