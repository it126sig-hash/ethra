//! Offline release signing and verification. Supply the signing seed only to the
//! built executable, never through a command-line argument or build variable.
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, SecondsFormat, Utc};
use ed25519_dalek::{Signer, SigningKey};
use ethra_updater::{Channel, Envelope, Metadata, Release, MANIFEST, TARGET};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::SystemTime;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const OFFLINE: &str = "https://offline.invalid/";
const USAGE: &str = "Usage: ethra-update sign <directory> | verify <directory> | verify-channel";

fn required(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("Missing {name}"))
}

fn sign(
    key: &SigningKey,
    public: &str,
    installer: impl Read,
    date: String,
) -> Result<Vec<u8>, String> {
    if STANDARD.encode(key.verifying_key().to_bytes()) != public {
        return Err("Signing key does not match the configured public key".into());
    }
    let mut hash = Sha256::new();
    let size = io::copy(&mut installer.take(256 * 1024 * 1024 + 1), &mut hash)
        .map_err(|e| e.to_string())?;
    let payload = serde_json::to_vec(&Metadata {
        version: VERSION.into(),
        target: TARGET.into(),
        date,
        size,
        sha256: format!("{:x}", hash.finalize()),
    })
    .map_err(|e| e.to_string())?;
    let envelope = Envelope {
        signature: STANDARD.encode(key.sign(&payload).to_bytes()),
        payload: STANDARD.encode(payload),
    };
    serde_json::to_vec(&envelope).map_err(|e| e.to_string())
}

fn exact(release: &Release) -> Result<(), String> {
    if release.metadata().version != VERSION {
        return Err(format!("Expected Ethra {VERSION}"));
    }
    Ok(())
}

fn verify_disk(channel: &Channel, dir: &Path, manifest: &[u8]) -> Result<(), String> {
    let release = channel.authenticate(manifest)?;
    exact(&release)?;
    let installer = File::open(dir.join(release.installer())).map_err(|e| e.to_string())?;
    release.verify(installer)
}

fn offline(command: &str, dir: &Path, public: &str) -> Result<(), String> {
    let channel = Channel::new(OFFLINE, public)?;
    let path = dir.join(MANIFEST);
    if command == "sign" {
        let key_bytes: [u8; 32] = STANDARD
            .decode(required("ETHRA_UPDATE_SIGNING_KEY")?)
            .map_err(|_| "Signing seed must be base64")?
            .try_into()
            .map_err(|_| "Expected a 32-byte signing seed")?;
        let key = SigningKey::from_bytes(&key_bytes);
        let file = File::open(dir.join(format!("Ethra_{VERSION}_x64-setup.exe")))
            .map_err(|e| e.to_string())?;
        let date =
            DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Secs, true);
        let bytes = sign(&key, public, file, date)?;
        verify_disk(&channel, dir, &bytes)?;
        File::create_new(path)
            .and_then(|mut f| f.write_all(&bytes))
            .map_err(|e| e.to_string())?;
    } else {
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|file| file.take(32769).read_to_end(&mut bytes))
            .map_err(|e| e.to_string())?;
        verify_disk(&channel, dir, &bytes)?;
    }
    Ok(())
}

fn main() -> Result<(), String> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [command, dir] if command == "sign" || command == "verify" => {
            offline(
                command.to_str().unwrap(),
                Path::new(dir),
                &required("ETHRA_UPDATE_PUBLIC_KEY")?,
            )?;
        }
        [command] if command == "verify-channel" => {
            let channel = Channel::new(
                &required("ETHRA_UPDATE_BASE_URL")?,
                &required("ETHRA_UPDATE_PUBLIC_KEY")?,
            )?;
            let release = channel.latest()?;
            exact(&release)?;
            channel.download(&release, io::sink())?;
        }
        _ => return Err(USAGE.into()),
    }
    println!("Verified Ethra {VERSION} for {TARGET}.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_roundtrip_and_mismatched_keys() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = STANDARD.encode(key.verifying_key().to_bytes());
        let date = "2026-12-22T12:00:00Z";
        let bytes = sign(&key, &public, &b"installer"[..], date.into()).unwrap();
        let channel = Channel::new(OFFLINE, &public).unwrap();
        let release = channel.authenticate(&bytes).unwrap();
        exact(&release).unwrap();
        release.verify(&b"installer"[..]).unwrap();
        assert!(release.verify(&b"tampering"[..]).is_err());
        let other = SigningKey::from_bytes(&[8; 32]);
        assert!(sign(&other, &public, &b"installer"[..], date.into()).is_err());
    }
}
