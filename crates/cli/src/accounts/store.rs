//! Account metadata is separate from credentials. One lock protects rotating tokens.
#[cfg(test)]
use super::Kind;
use super::{Account, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
use keyring_core as keyring;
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
    const SERVICE: &str = "build.sawyer.cli";
    let user = a.id.to_string();
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
    let result = {
        let store: std::sync::Arc<keyring::CredentialStore> =
            zbus_secret_service_keyring_store::Store::new().map_err(|_| LOCKED)?;
        // Keyring 3 used an explicit target. Do not match items from other collections.
        keyring::Entry::new_in_store_with_modifiers(
            &store,
            SERVICE,
            &user,
            &std::collections::HashMap::from([("target", "default")]),
        )
    };
    #[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd")))]
    let result = keyring::Entry::new(SERVICE, &user);
    result.map_err(|_| LOCKED.into())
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
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn platform_secret_service_round_trip() {
        // Never connect to the developer's keyring. Use a private process for the missing bus.
        let Some(root) = std::env::var_os("SAWYER_TEST_KEYRING_HOME") else {
            let home = tempfile::tempdir().unwrap();
            let exe = std::env::current_exe().unwrap();
            let status = sawyer_tools::native_env::subprocess_command(exe, None)
                .env_clear()
                .env("HOME", home.path())
                .env("SAWYER_TEST_KEYRING_HOME", home.path())
                .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/dev/null")
                .args([
                    "--exact",
                    "accounts::store::tests::platform_secret_service_round_trip",
                ])
                .status()
                .unwrap();
            assert!(status.success());
            assert!(home.path().join(".sawyer/accounts/accounts.lock").is_file());
            return;
        };
        assert_eq!(std::env::var_os("HOME").unwrap(), root);
        let store = Store::at(PathBuf::from(root).join(".sawyer/accounts"))
            .await
            .unwrap();
        let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
        if bus == "unix:path=/dev/null" {
            let account = Account::new("keyring-test", Kind::Openrouter);
            let result = store.write(&account, &Secret::key("synthetic-keyring-value".into()));
            assert_eq!(result.unwrap_err(), LOCKED);
            assert!(!store.file(&account).exists());
            return;
        }
        // The isolated login driver supplies the account for the successful path.
        let account = &store.data.entries["keyring-test"];
        assert!(account.storage == Storage::Keyring);
        assert!(store.read(account).unwrap().access == "synthetic-keyring-value");
        let file = store.file(account);
        let before = fs::read(&file).unwrap();
        let rotated = Secret::key("synthetic-rotation".into());
        store.write(account, &rotated).unwrap();
        let after = fs::read(&file).unwrap();
        assert_ne!(before, after);
        assert!(!String::from_utf8_lossy(&after).contains(&rotated.access));
        assert!(store.read(account).unwrap().access == rotated.access);
        store.remove(account).unwrap();
        assert!(!file.exists());
        assert!(matches!(
            entry(account).unwrap().get_password(),
            Err(keyring::Error::NoEntry)
        ));
        store.remove(account).unwrap();
    }

    #[test]
    fn credential_binding_rejects_account_swap() {
        let mut account = Account::new("one", Kind::Grok);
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

    #[tokio::test]
    async fn platform_file_store_round_trip_keeps_rotated_refresh_tokens() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("accounts");
        let store = Store::at(path).await.unwrap();
        let mut account = Account::new("plan", Kind::Grok);
        account.storage = Storage::File;
        account.registration = Some(super::super::oauth::Registration {
            client: "sawyer-test-client".into(),
            subject: "user".into(),
        });
        account.validate().unwrap();
        // File storage is opt-in. This test writes the same JSON shape the store uses.
        let first = Secret {
            access: "access-one".into(),
            refresh: Some("refresh-one".into()),
            expires: Some(10),
            scope: Some("offline_access".into()),
        };
        let file = store.file(&account);
        std::fs::write(&file, serde_json::to_vec(&first).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let loaded: Secret = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(loaded.refresh.as_deref(), Some("refresh-one"));
        let rotated = Secret {
            access: "access-two".into(),
            refresh: Some("refresh-two".into()),
            expires: Some(20),
            scope: Some("offline_access".into()),
        };
        std::fs::write(&file, serde_json::to_vec(&rotated).unwrap()).unwrap();
        let loaded: Secret = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(loaded.access, "access-two");
        assert_eq!(loaded.refresh.as_deref(), Some("refresh-two"));
        let index = serde_json::to_string(&account).unwrap();
        assert!(!index.contains("access-two"));
        assert!(!index.contains("refresh-two"));
    }
}
