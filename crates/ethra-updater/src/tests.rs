use super::*;
use ed25519_dalek::{Signer, SigningKey};

fn fixture(change: impl FnOnce(&mut Metadata)) -> (Channel, Vec<u8>) {
    let key = SigningKey::from_bytes(&[42; 32]);
    let channel = Channel::new(
        "https://example.invalid/releases",
        &STANDARD.encode(key.verifying_key().to_bytes()),
    )
    .unwrap();
    let mut data = Metadata {
        version: "1.10.0".into(),
        target: TARGET.into(),
        date: "2026-12-01T12:00:00Z".into(),
        size: 3,
        sha256: format!("{:x}", Sha256::digest(b"abc")),
    };
    change(&mut data);
    let bytes = serde_json::to_vec(&data).unwrap();
    let envelope = Envelope {
        payload: STANDARD.encode(&bytes),
        signature: STANDARD.encode(key.sign(&bytes).to_bytes()),
    };
    (channel, serde_json::to_vec(&envelope).unwrap())
}

#[test]
fn only_trusted_https_channels() {
    let (channel, _) = fixture(|_| {});
    let key = STANDARD.encode(channel.key.to_bytes());
    for url in [
        "http://example.invalid",
        "https://u:p@example.invalid",
        "https://example.invalid/?token=bad",
        "",
    ] {
        assert!(Channel::new(url, &key).is_err());
    }
    assert!(Channel::new(channel.base.as_str(), "").is_err());
}

#[test]
fn verify_before_parsing_metadata() {
    let (channel, bytes) = fixture(|_| {});
    let mut envelope: Envelope = serde_json::from_slice(&bytes).unwrap();
    envelope.payload = STANDARD.encode("not json");
    assert_eq!(
        channel
            .authenticate(&serde_json::to_vec(&envelope).unwrap())
            .err()
            .unwrap(),
        "Invalid update signature"
    );
    assert!(channel
        .authenticate(&vec![0; MAX_MANIFEST as usize + 1])
        .is_err());
}

#[test]
fn reject_invalid_signed_fields() {
    for (channel, bytes) in [
        fixture(|m| m.target = "linux".into()),
        fixture(|m| m.version = "1.0.0-beta".into()),
        fixture(|m| m.size = MAX_INSTALLER + 1),
        fixture(|m| m.date = "invalid".into()),
        fixture(|m| m.sha256 = "invalid".into()),
    ] {
        assert!(channel.authenticate(&bytes).is_err());
    }
}

#[test]
fn semver_and_stream_validation() {
    let (channel, bytes) = fixture(|_| {});
    let read = || channel.authenticate(&bytes).unwrap();
    assert!(newer(read(), "2.0.0").is_err());
    assert!(newer(read(), "1.10.0").unwrap().is_none());
    let release = newer(read(), "1.9.0").unwrap().unwrap();
    assert_eq!(release.installer(), "Ethra_1.10.0_x64-setup.exe");
    release.verify(&b"abc"[..]).unwrap();
    for input in ["ab", "abd", "abcd"] {
        assert!(release.verify(input.as_bytes()).is_err());
    }
    struct Timeout;
    impl Read for Timeout {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
    assert!(release.verify(Timeout).is_err());
}
