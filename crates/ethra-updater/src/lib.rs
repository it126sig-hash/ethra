//! Signed Ethra updates. No network request is made until both trust settings exist.
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::time::Duration;
use url::Url;

pub const MANIFEST: &str = "ethra-latest.json";
pub const TARGET: &str = "x86_64-pc-windows-msvc";
const MAX_MANIFEST: u64 = 32 * 1024;
const MAX_INSTALLER: u64 = 256 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub payload: String,
    pub signature: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub version: String,
    pub target: String,
    pub date: String,
    pub size: u64,
    pub sha256: String,
}

pub struct Release(Metadata);

impl Release {
    pub fn metadata(&self) -> &Metadata {
        &self.0
    }

    pub fn installer(&self) -> String {
        format!("Ethra_{}_x64-setup.exe", self.0.version)
    }

    pub fn verify(&self, input: impl Read) -> Result<(), String> {
        self.copy_checked(input, io::sink())
    }

    fn copy_checked(&self, input: impl Read, mut output: impl Write) -> Result<(), String> {
        let mut hasher = Sha256::new();
        let mut reader = input.take(self.0.size + 1);
        let mut total = 0;
        let mut buf = [0u8; 32768];
        loop {
            let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > self.0.size {
                return Err("Oversized installer".into());
            }
            hasher.update(&buf[..n]);
            output.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        }
        if total != self.0.size || format!("{:x}", hasher.finalize()) != self.0.sha256 {
            return Err("Installer size or SHA-256 mismatch".into());
        }
        output.flush().map_err(|e| e.to_string())
    }
}

pub struct Channel {
    base: Url,
    key: VerifyingKey,
}

impl Channel {
    pub fn configured() -> Result<Self, String> {
        const MISSING: &str = "This build has no configured Ethra update channel.";
        Self::new(
            option_env!("ETHRA_UPDATE_BASE_URL").ok_or(MISSING)?,
            option_env!("ETHRA_UPDATE_PUBLIC_KEY").ok_or(MISSING)?,
        )
    }

    pub fn new(base: &str, public_key: &str) -> Result<Self, String> {
        let base = Url::parse(&format!("{}/", base.trim_end_matches('/')))
            .map_err(|_| "Invalid update URL")?;
        if base.scheme() != "https"
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err("Expected HTTPS update directory without credentials or query".into());
        }
        let raw: [u8; 32] = STANDARD
            .decode(public_key)
            .map_err(|_| "Invalid public key")?
            .try_into()
            .map_err(|_| "Invalid public key length")?;
        let key = VerifyingKey::from_bytes(&raw).map_err(|_| "Invalid public key")?;
        if key.is_weak() {
            return Err("Invalid signing key".into());
        }
        Ok(Self { base, key })
    }

    pub fn authenticate(&self, bytes: &[u8]) -> Result<Release, String> {
        if bytes.len() as u64 > MAX_MANIFEST {
            return Err("Oversized manifest".into());
        }
        let envelope: Envelope =
            serde_json::from_slice(bytes).map_err(|_| "Invalid update envelope")?;
        let payload = STANDARD
            .decode(envelope.payload)
            .map_err(|_| "Invalid payload")?;
        let sig = STANDARD
            .decode(envelope.signature)
            .map_err(|_| "Invalid signature")?;
        let sig = Signature::from_slice(&sig).map_err(|_| "Invalid signature length")?;
        self.key
            .verify_strict(&payload, &sig)
            .map_err(|_| "Invalid update signature")?;
        let meta: Metadata =
            serde_json::from_slice(&payload).map_err(|_| "Invalid signed metadata")?;
        let v = Version::parse(&meta.version).map_err(|_| "Invalid update version")?;
        if !v.pre.is_empty()
            || !v.build.is_empty()
            || meta.target != TARGET
            || !(1..=MAX_INSTALLER).contains(&meta.size)
            || meta.sha256.len() != 64
            || !meta
                .sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            || meta.date.len() != 20
            || !meta.date.ends_with('Z')
            || chrono::DateTime::parse_from_rfc3339(&meta.date).is_err()
        {
            return Err("Invalid release attributes or target".into());
        }
        Ok(Release(meta))
    }

    fn get(&self, name: &str, seconds: u64) -> Result<ureq::Body, String> {
        let url = self.base.join(name).map_err(|_| "Invalid update path")?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(4)
            .timeout_global(Some(Duration::from_secs(seconds)))
            .build()
            .into();
        let response = agent
            .get(url.as_str())
            .call()
            .map_err(|e| format!("Update request failed: {e}"))?;
        if response.status() != 200 {
            return Err("Unexpected update response".into());
        }
        Ok(response.into_body())
    }

    pub fn latest(&self) -> Result<Release, String> {
        let mut bytes = Vec::new();
        self.get(MANIFEST, 45)?
            .into_reader()
            .take(MAX_MANIFEST + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        self.authenticate(&bytes)
    }

    pub fn check(&self, installed: &str) -> Result<Option<Release>, String> {
        newer(self.latest()?, installed)
    }

    /// Use a newly created temporary file; discard it on any error.
    pub fn download(&self, release: &Release, output: impl Write) -> Result<(), String> {
        release.copy_checked(self.get(&release.installer(), 300)?.into_reader(), output)
    }
}

fn newer(release: Release, installed: &str) -> Result<Option<Release>, String> {
    let current = Version::parse(installed).map_err(|_| "Invalid installed version")?;
    let available = Version::parse(&release.0.version).map_err(|_| "Invalid update version")?;
    match available.cmp_precedence(&current) {
        std::cmp::Ordering::Less => Err("Refusing an older update".into()),
        std::cmp::Ordering::Equal => Ok(None),
        std::cmp::Ordering::Greater => Ok(Some(release)),
    }
}

#[cfg(test)]
mod tests;
