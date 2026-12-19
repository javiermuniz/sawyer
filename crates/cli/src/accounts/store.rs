//! Account metadata is separate from credentials. One lock protects rotating tokens.
#[cfg(test)]
use super::Kind;
use super::{Account, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

const STORE_ERROR: &str =
    "Cannot access Sawyer accounts. Check your private configuration directory.";
const LOCKED: &str =
    "Credential store unavailable. Unlock the system keyring or use an environment key.";
const INVALID: &str = "Invalid or damaged Sawyer account data. No credentials were sent.";

#[derive(Serialize, Deserialize, Default)]
pub(super) struct Accounts {
    pub active: Option<String>,
    pub host: Option<Uuid>,
    pub entries: BTreeMap<String, Account>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Secret {
    pub access: String,
    pub refresh: Option<String>,
    pub expires: Option<u64>,
    pub scope: Option<String>,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(super) enum Storage {
    Environment,
    Keyring,
    File,
    Anonymous,
    SignedOut,
}

pub(super) struct Store {
    path: PathBuf,
    _lock: File,
    pub data: Accounts,
}

pub(super) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Random generator unavailable.")?;
    Ok(bytes)
}

fn location() -> Option<PathBuf> {
    crate::config::paths::user_config_dir()
        .filter(|p| p.is_absolute())
        .map(|p| p.join("accounts"))
}

fn check_path(path: &Path, dir: bool) -> Result<()> {
    let meta = fs::symlink_metadata(path).map_err(|_| STORE_ERROR)?;
    if meta.is_symlink() || (if dir { !meta.is_dir() } else { !meta.is_file() }) {
        return Err(STORE_ERROR.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no arguments or preconditions.
        if meta.mode() & 0o077 != 0
            || meta.uid() != unsafe { libc::geteuid() }
            || (!dir && meta.nlink() != 1)
        {
            return Err(
                "Sawyer accounts must be private to the current user (0700 directory, 0600 files, no shared hard links)."
                    .into(),
            );
        }
    }
    Ok(())
}

fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or(STORE_ERROR)?)
        .map_err(|_| STORE_ERROR)?;
    file.write_all(bytes)
        .and_then(|_| file.as_file().sync_all())
        .map_err(|_| STORE_ERROR)?;
    file.persist(path).map_err(|_| STORE_ERROR)?;
    Ok(())
}

fn load(path: &Path) -> Result<Accounts> {
    let index = path.join("accounts.json");
    if !index.try_exists().map_err(|_| STORE_ERROR)? {
        return Ok(Accounts::default());
    }
    check_path(path, true)?;
    check_path(&index, false)?;
    let data: Accounts =
        serde_json::from_slice(&fs::read(index).map_err(|_| STORE_ERROR)?).map_err(|_| INVALID)?;
    for (name, account) in &data.entries {
        if !super::valid_name(name) || name != &account.name {
            return Err(INVALID.into());
        }
        account.validate()?;
    }
    if data
        .active
        .as_ref()
        .is_some_and(|n| !data.entries.contains_key(n))
    {
        return Err(INVALID.into());
    }
    Ok(data)
}

pub(super) fn accounts() -> Result<Accounts> {
    location().map_or_else(|| Ok(Accounts::default()), |p| load(&p))
}

pub(super) fn active() -> Result<Option<Account>> {
    let mut data = accounts()?;
    Ok(data.active.and_then(|n| data.entries.remove(&n)))
}

impl Store {
    pub async fn lock() -> Result<Self> {
        Self::at(location().ok_or(STORE_ERROR)?).await
    }
    async fn at(path: PathBuf) -> Result<Self> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .recursive(true)
            .create(&path)
            .map_err(|_| STORE_ERROR)?;
        check_path(&path, true)?;
        let mut options = File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let lock = path.join("accounts.lock");
        let file = options
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock)
            .map_err(|_| STORE_ERROR)?;
        check_path(&lock, false)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(35);
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock)
                    if tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await
                }
                _ => return Err(
                    "Sawyer accounts are busy. Retry after the other login or refresh finishes."
                        .into(),
                ),
            }
        }
        let data = load(&path)?;
        Ok(Self {
            path,
            _lock: file,
            data,
        })
    }
    pub fn save(&self) -> Result<()> {
        atomic(
            &self.path.join("accounts.json"),
            &serde_json::to_vec_pretty(&self.data).map_err(|_| INVALID)?,
        )
    }
    pub fn host(&mut self) -> Result<String> {
        let id = *self.data.host.get_or_insert_with(Uuid::new_v4);
        self.save()?;
        Ok(format!("urn:uuid:{id}"))
    }
    fn file(&self, a: &Account) -> PathBuf {
        self.path.join(format!("{}.credential", a.id))
    }
    pub fn read(&self, a: &Account) -> Result<Secret> {
        let file = self.file(a);
        check_path(&file, false)?;
        let mut raw = fs::read(file).map_err(|_| STORE_ERROR)?;
        let plaintext = match a.storage {
            Storage::Keyring => {
                if raw.len() < 12 {
                    return Err(INVALID.into());
                }
                let nonce =
                    aead::Nonce::try_assume_unique_for_key(&raw[..12]).map_err(|_| INVALID)?;
                let key = entry(a)?.get_password().map_err(|_| LOCKED)?;
                cipher(&STANDARD.decode(key).map_err(|_| INVALID)?)?
                    .open_in_place(nonce, aad(a), &mut raw[12..])
                    .map_err(|_| INVALID)?
            }
            Storage::File if file_allowed() => raw.as_slice(),
            _ => return Err(LOCKED.into()),
        };
        serde_json::from_slice(plaintext).map_err(|_| INVALID.into())
    }
    pub fn write(&self, a: &Account, secret: &Secret) -> Result<()> {
        let mut raw = serde_json::to_vec(secret).map_err(|_| INVALID)?;
        let file = self.file(a);
        match a.storage {
            Storage::Keyring => {
                // Store only a wrapping key in the OS vault. Windows limits credential size.
                let entry = entry(a)?;
                let key = if file.try_exists().map_err(|_| STORE_ERROR)? {
                    STANDARD
                        .decode(entry.get_password().map_err(|_| LOCKED)?)
                        .map_err(|_| INVALID)?
                } else {
                    let key = random::<32>()?;
                    entry
                        .set_password(&STANDARD.encode(key))
                        .map_err(|_| LOCKED)?;
                    key.to_vec()
                };
                let nonce = random::<12>()?;
                cipher(&key)?
                    .seal_in_place_append_tag(
                        aead::Nonce::assume_unique_for_key(nonce),
                        aad(a),
                        &mut raw,
                    )
                    .map_err(|_| INVALID)?;
                atomic(&file, &[nonce.as_slice(), &raw].concat())
            }
            Storage::File if file_allowed() => atomic(&file, &raw),
            _ => Err(LOCKED.into()),
        }
    }
    pub fn remove(&self, a: &Account) -> Result<()> {
        if matches!(a.storage, Storage::Keyring | Storage::File) {
            let file = self.file(a);
            if file.try_exists().map_err(|_| STORE_ERROR)? {
                fs::remove_file(file).map_err(|_| STORE_ERROR)?;
            }
            if a.storage == Storage::Keyring {
                match entry(a)?.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => (),
                    Err(_) => return Err(LOCKED.into()),
                }
            }
        }
        Ok(())
    }
}
fn file_allowed() -> bool {
    cfg!(unix) && std::env::var("SAWYER_CREDENTIAL_STORE").as_deref() == Ok("file")
}
pub(super) fn storage() -> Storage {
    if file_allowed() {
        Storage::File
    } else {
        Storage::Keyring
    }
}
fn entry(a: &Account) -> Result<keyring::Entry> {
    keyring::Entry::new("build.sawyer.cli", &a.id.to_string()).map_err(|_| LOCKED.into())
}
fn cipher(key: &[u8]) -> Result<aead::LessSafeKey> {
    aead::UnboundKey::new(&aead::AES_256_GCM, key)
        .map(aead::LessSafeKey::new)
        .map_err(|_| INVALID.into())
}
fn aad(a: &Account) -> aead::Aad<Vec<u8>> {
    aead::Aad::from(format!("{}:{}:{}", a.id, a.name, a.kind.label()).into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[tokio::test]
    async fn platform_rejects_shared_account_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("accounts");
        let mut store = Store::at(path.clone()).await.unwrap();
        store.host().unwrap();
        drop(store);
        for name in ["accounts.lock", "accounts.json"] {
            let alias = root.path().join(name);
            fs::hard_link(path.join(name), &alias).unwrap();
            assert!(Store::at(path.clone()).await.is_err());
            fs::remove_file(alias).unwrap();
            assert!(Store::at(path.clone()).await.is_ok());
        }
    }

    #[tokio::test]
    async fn platform_serializes_session_changes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("accounts");
        let mut one = Store::at(path.clone()).await.unwrap();
        let id = one.host().unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), Store::at(path.clone()))
                .await
                .is_err()
        );
        drop(one);
        let mut two = Store::at(path).await.unwrap();
        assert_eq!(two.host().unwrap(), id);
    }
    #[test]
    fn credential_binding_rejects_account_swap() {
        let mut account = Account::new("one", Kind::Chatgpt);
        let key = cipher(&random::<32>().unwrap()).unwrap();
        let mut bytes = b"example".to_vec();
        let nonce = random::<12>().unwrap();
        key.seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aad(&account),
            &mut bytes,
        )
        .unwrap();
        account.kind = Kind::Openrouter;
        assert!(key
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce),
                aad(&account),
                &mut bytes
            )
            .is_err());
    }
}
