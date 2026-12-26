//! Connection profiles, encrypted at rest.
//!
//! The key is HKDF(server key, agent token), so the data directory alone cannot be decrypted, and
//! neither can a profile file with only the token. The token is never written to disk.

use std::{
    fs,
    io::{ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey},
    hkdf::{HKDF_SHA256, Salt},
    rand,
};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// RDP, authenticated with NLA only.
    Rdp,
    /// RDP without NLA (e.g. xrdp). The password goes to whichever server answers.
    RdpTls,
    Vnc,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Profile {
    pub kind: Kind,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    /// Desktop size to request. RDP only, a VNC server decides on its own.
    pub width: u16,
    pub height: u16,
}

pub struct Token([u8; 32]);

impl Token {
    pub fn random() -> Self {
        Self(random())
    }

    pub fn parse(s: &str) -> Option<Self> {
        let bytes = BASE64_URL_SAFE_NO_PAD.decode(s.trim()).ok()?;
        Some(Self(bytes.try_into().ok()?))
    }

    pub fn encode(&self) -> String {
        BASE64_URL_SAFE_NO_PAD.encode(self.0)
    }
}

pub struct Store {
    dir: PathBuf,
    server_key: [u8; 32],
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        let path = dir.join("server.key");
        let server_key = match fs::read(&path) {
            Ok(key) => key.try_into().ok().context("server.key must be 32 bytes")?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let key = random();
                write_new(&path, &key).with_context(|| format!("write {}", path.display()))?;
                key
            }
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        Ok(Self { dir, server_key })
    }

    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .filter_map(|e| Some(e.ok()?.file_name().to_str()?.strip_suffix(".enc")?.to_owned()))
            .collect();
        names.sort();
        names
    }

    /// Fails if `name` already exists.
    pub fn create(&self, token: &Token, name: &str, profile: &Profile) -> Result<()> {
        let path = self.path(name).context("name may only contain letters, digits, - and _")?;
        let mut data = serde_json::to_vec(profile)?;
        let nonce = self.key(token, name).seal_in_place_append_tag(Aad::empty(), &mut data)?;
        write_new(&path, &[nonce.as_ref(), data.as_slice()].concat()).with_context(|| format!("create {name}"))
    }

    /// `None` if the profile does not exist or `token` does not belong to it.
    pub fn open(&self, token: &Token, name: &str) -> Option<Profile> {
        let mut file = fs::read(self.path(name)?).ok()?;
        let (nonce, data) = file.split_at_mut_checked(NONCE_LEN)?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let plain = self.key(token, name).open_in_place(nonce, Aad::empty(), data).ok()?;
        serde_json::from_slice(plain).ok()
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        fs::remove_file(self.path(name).context("invalid name")?)?;
        Ok(())
    }

    /// Names come from the network, so this is the guard against path traversal.
    fn path(&self, name: &str) -> Option<PathBuf> {
        let ok =
            (1..=64).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        ok.then(|| self.dir.join(format!("{name}.enc")))
    }

    fn key(&self, token: &Token, name: &str) -> RandomizedNonceKey {
        let mut key = [0; 32];
        Salt::new(HKDF_SHA256, &self.server_key)
            .extract(&token.0)
            .expand(&[name.as_bytes()], HKDF_SHA256)
            .and_then(|okm| okm.fill(&mut key))
            .expect("32 bytes is a valid HKDF-SHA256 length");
        RandomizedNonceKey::new(&AES_256_GCM, &key).expect("32 bytes is the AES-256 key length")
    }
}

fn random() -> [u8; 32] {
    let mut bytes = [0; 32];
    rand::fill(&mut bytes).expect("system randomness");
    bytes
}

fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_both_token_and_server_key() {
        let base = std::env::temp_dir().join(format!("rdp-mcp-{}", Token::random().encode()));
        let store = Store::new(base.join("a")).unwrap();
        let token = Token::random();
        let profile = Profile {
            kind: Kind::Rdp,
            host: "host".into(),
            port: 3389,
            username: "user".into(),
            password: "hunter2".into(),
            width: 1280,
            height: 800,
        };
        store.create(&token, "pc", &profile).unwrap();

        // Survives a restart, and the token survives its text form.
        let same = Store::new(base.join("a")).unwrap();
        assert_eq!(same.open(&Token::parse(&token.encode()).unwrap(), "pc"), Some(profile.clone()));
        assert_eq!(same.names(), ["pc"]);
        // Wrong token.
        assert_eq!(store.open(&Token::random(), "pc"), None);
        // Right token, but only the file was stolen and not the server key.
        let other = Store::new(base.join("b")).unwrap();
        fs::copy(base.join("a/pc.enc"), base.join("b/pc.enc")).unwrap();
        assert_eq!(other.open(&token, "pc"), None);
        // A profile cannot be passed off as another one.
        fs::copy(base.join("a/pc.enc"), base.join("a/pc2.enc")).unwrap();
        assert_eq!(store.open(&token, "pc2"), None);

        let raw = fs::read(base.join("a/pc.enc")).unwrap();
        assert!(!raw.windows(7).any(|w| w == b"hunter2"));
        assert!(store.create(&token, "pc", &profile).is_err(), "must not overwrite");
        assert!(store.create(&token, "../pc", &profile).is_err());
        assert_eq!(store.open(&token, "../a/pc"), None);
        fs::remove_dir_all(base).unwrap();
    }
}
