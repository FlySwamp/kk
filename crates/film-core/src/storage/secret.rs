//! Master key, encryption at rest, and a string type that never prints itself.

use std::fmt;
use std::path::Path;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};

use crate::error::{Code, Error, Result};

const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;

/// A value that must never reach a log, an error or a response.
/// `Debug` hides it, and it has neither `Display` nor `Serialize`.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Compares without leaking, through timing, how many characters are right.
    pub fn matches(&self, other: &str) -> bool {
        let (a, b) = (self.0.as_bytes(), other.as_bytes());
        a.len() == b.len() && a.iter().zip(b).fold(0, |diff, (x, y)| diff | (x ^ y)) == 0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// Encrypts and decrypts what is stored. `context` ties a blob to its place:
/// a blob copied to another row or column does not open.
#[derive(Clone)]
pub struct Vault {
    cipher: XChaCha20Poly1305,
}

impl fmt::Debug for Vault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Vault(***)")
    }
}

impl Vault {
    pub fn from_key(key: &[u8; KEY_LEN]) -> Self {
        Self {
            cipher: XChaCha20Poly1305::new(key.into()),
        }
    }

    /// The key of a data folder: from its private file when there is one, otherwise from the system
    /// vault. A key is only created for a folder without a database: a new key could not open the
    /// old one, and would hide that the real key is just out of reach for the moment.
    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_with(dir, system_key)
    }

    fn open_with(dir: &Path, system: impl Fn(bool) -> SystemKey) -> Result<Self> {
        let key_file = dir.join("master.key");
        if key_file.exists() {
            return Ok(Self::from_key(&read_key_file(&key_file)?));
        }
        let new = !crate::storage::db::exists(dir);
        match system(new) {
            Ok(key) => Ok(Self::from_key(&key)),
            Err(reason) if new => {
                tracing::info!(%reason, "no system vault, using a private key file");
                Self::create_key_file(&key_file)
            }
            Err(reason) => Err(Error::new(
                Code::KeyUnavailable,
                format!("the system vault does not give the key of this database: {reason}"),
            )),
        }
    }

    pub fn create_key_file(key_file: &Path) -> Result<Self> {
        let key = rand::random();
        write_key_file(key_file, &key)?;
        Ok(Self::from_key(&key))
    }

    pub fn seal(&self, context: &str, plain: &[u8]) -> Result<Vec<u8>> {
        let nonce: [u8; NONCE_LEN] = rand::random();
        let payload = Payload {
            msg: plain,
            aad: context.as_bytes(),
        };
        let sealed = self
            .cipher
            .encrypt(&XNonce::from(nonce), payload)
            .map_err(|_| Error::new(Code::Internal, "encryption failed"))?;
        Ok([nonce.as_slice(), &sealed].concat())
    }

    pub fn unseal(&self, context: &str, blob: &[u8]) -> Result<Vec<u8>> {
        let wrong = || {
            Error::new(
                Code::KeyUnavailable,
                "a stored secret does not open with the current master key",
            )
        };
        let (nonce, sealed) = blob.split_first_chunk::<NONCE_LEN>().ok_or_else(wrong)?;
        let payload = Payload {
            msg: sealed,
            aad: context.as_bytes(),
        };
        self.cipher
            .decrypt(&XNonce::from(*nonce), payload)
            .map_err(|_| wrong())
    }

    pub fn unseal_text(&self, context: &str, blob: &[u8]) -> Result<Secret> {
        String::from_utf8(self.unseal(context, blob)?)
            .map(Secret)
            .map_err(|_| Error::new(Code::Internal, "a stored secret is not text"))
    }

    pub fn seal_json<T: Serialize>(&self, context: &str, value: &T) -> Result<Vec<u8>> {
        self.seal(context, &serde_json::to_vec(value)?)
    }

    pub fn unseal_json<T: for<'de> Deserialize<'de>>(
        &self,
        context: &str,
        blob: &[u8],
    ) -> Result<T> {
        Ok(serde_json::from_slice(&self.unseal(context, blob)?)?)
    }
}

type SystemKey = Result<[u8; KEY_LEN], keyring_core::Error>;

fn system_key(may_create: bool) -> SystemKey {
    #[cfg(windows)]
    keyring_core::set_default_store(windows_native_keyring_store::Store::new()?);
    #[cfg(target_os = "linux")]
    keyring_core::set_default_store(dbus_secret_service_keyring_store::Store::new()?);

    let entry = keyring_core::Entry::new("film", "master-key")?;
    match entry.get_secret() {
        Ok(bytes) => bytes
            .as_slice()
            .try_into()
            .map_err(|_| keyring_core::Error::BadEncoding(Vec::new())),
        Err(keyring_core::Error::NoEntry) if may_create => {
            let key: [u8; KEY_LEN] = rand::random();
            entry.set_secret(&key)?;
            Ok(key)
        }
        Err(error) => Err(error),
    }
}

fn read_key_file(path: &Path) -> Result<[u8; KEY_LEN]> {
    let bytes = std::fs::read(path).map_err(|e| key_file_error(path, &e))?;
    bytes.as_slice().try_into().map_err(|_| {
        Error::new(
            Code::KeyUnavailable,
            format!("the key file {} is damaged", path.display()),
        )
    })
}

fn write_key_file(path: &Path, key: &[u8; KEY_LEN]) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)
        .and_then(|mut file| file.write_all(key).and_then(|()| file.sync_all()))
        .map_err(|e| key_file_error(path, &e))
}

fn key_file_error(path: &Path, error: &std::io::Error) -> Error {
    Error::new(
        Code::KeyUnavailable,
        format!("key file {}: {error}", path.display()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_prints_itself() {
        let text = format!("{:?}", Some(Secret::new("hunter2")));
        assert_eq!(text, "Some(***)");
    }

    #[test]
    fn matches_only_the_exact_value() {
        let secret = Secret::new("abc");
        assert!(secret.matches("abc"));
        assert!(!secret.matches("abd"));
        assert!(!secret.matches("ab"));
        assert!(!secret.matches(""));
    }

    #[test]
    fn sealed_data_opens_only_with_its_key_and_context() {
        let vault = Vault::from_key(&[1; 32]);
        let plain = b"https://x/KEY/manifest.json";
        let blob = vault.seal("addon:1", plain).unwrap();
        assert!(!blob.windows(3).any(|w| w == b"KEY"));
        assert_eq!(vault.unseal("addon:1", &blob).unwrap(), plain);
        assert!(vault.unseal("addon:2", &blob).is_err());
        assert!(Vault::from_key(&[2; 32]).unseal("addon:1", &blob).is_err());
        assert!(vault.unseal("addon:1", &blob[..10]).is_err());
        let mut damaged = blob.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(vault.unseal("addon:1", &damaged).is_err());
    }

    #[test]
    fn the_key_file_is_private_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        let no_vault = |_| Err(keyring_core::Error::NoEntry);
        let blob = Vault::open_with(dir.path(), no_vault)
            .unwrap()
            .seal("x", b"hello")
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let reopened = Vault::open(dir.path()).unwrap();
        assert_eq!(reopened.unseal("x", &blob).unwrap(), b"hello");
        assert!(Vault::create_key_file(&path).is_err(), "never overwritten");
        std::fs::write(&path, b"short").unwrap();
        assert_eq!(
            Vault::open(dir.path()).unwrap_err().code,
            Code::KeyUnavailable
        );
    }

    #[test]
    fn a_vault_out_of_reach_never_gets_a_second_key() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("film.db"), "data").unwrap();
        for new_key_allowed in [
            |_| Err(keyring_core::Error::NoEntry),
            |_| Err(keyring_core::Error::NoStorageAccess("locked".into())),
        ] {
            let error = Vault::open_with(dir.path(), new_key_allowed).unwrap_err();
            assert_eq!(error.code, Code::KeyUnavailable);
            assert!(!dir.path().join("master.key").exists());
        }
        // The vault is back: so is the key.
        Vault::open_with(dir.path(), |new| {
            assert!(!new);
            Ok([1; 32])
        })
        .unwrap();
    }

    /// Touches the real vault of this machine, under the name the app uses.
    #[test]
    #[ignore = "uses the system vault"]
    fn the_system_vault_keeps_the_key() {
        assert_eq!(system_key(true).unwrap(), system_key(false).unwrap());
    }
}
