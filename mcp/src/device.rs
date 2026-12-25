//! This machine's device key: what a server that signs in through an OpenID
//! Connect provider approves once, since `crisp-mcp` has no browser to log
//! in at the provider with.
//!
//! The key is made on first need and kept in a file only its owner can read.
//! It is no identity: it signs nothing but sign-ins, and removing the device
//! in the web app makes it worthless.

use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crisp_core::sign::{IdentitySeed, SEED_LEN, SecretKeySet};
use tracing::{debug, info};
use zeroize::Zeroizing;

use crate::config::DeviceConfig;
use crate::signer::{SignerError, open_private, unreadable};

/// The variable naming the device key file, as it appears in error messages.
const KEY_FILE: &str = "CRISP_DEVICE_KEY_FILE";

/// This machine, as servers know it.
pub struct Device {
    name: String,
    key_file: Option<PathBuf>,
    loaded: Mutex<Option<Arc<SecretKeySet>>>,
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Device")
            .field("name", &self.name)
            .field("key_file", &self.key_file)
            .finish_non_exhaustive()
    }
}

impl Device {
    /// The device `config` describes. Its key is read, or made, on first use.
    #[must_use]
    pub fn new(config: DeviceConfig) -> Self {
        Self {
            name: config.name,
            key_file: config.key_file,
            loaded: Mutex::new(None),
        }
    }

    /// What the owner is shown this device as.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The device key, reading its file on the first call and making that
    /// file when there is none.
    ///
    /// # Errors
    ///
    /// Returns a [`SignerError`] when no path is configured, or the file
    /// cannot be made or read, holds no key, or (on Unix) is readable or
    /// writable by group or other. A failure is not cached.
    pub fn key(&self) -> Result<Arc<SecretKeySet>, SignerError> {
        let mut slot = self
            .loaded
            .lock()
            .map_err(|_| SignerError("the device key lock was poisoned".into()))?;
        if let Some(key) = slot.as_ref() {
            return Ok(Arc::clone(key));
        }
        let path = self
            .key_file
            .as_deref()
            .ok_or_else(|| SignerError(format!("set {KEY_FILE} (no HOME to default it from)")))?;
        create(path)?;
        let key = Arc::new(read(path)?.keyset());
        info!(path = %path.display(), "device key ready");
        *slot = Some(Arc::clone(&key));
        Ok(key)
    }
}

/// Makes a key file at `path`, unless something is there already: another
/// process's key is as good, and an existing one is never overwritten.
///
/// The key is written to a private file beside `path` and only then moved
/// there, so no process ever reads half a key and an interrupted write leaves
/// `path` free for the next attempt.
fn create(path: &Path) -> Result<(), SignerError> {
    if path.exists() {
        return Ok(());
    }
    let failed = |e: &dyn std::fmt::Display| {
        SignerError(format!(
            "could not create {KEY_FILE} {}: {e}",
            path.display()
        ))
    };
    let dir = path.parent().unwrap_or(Path::new(""));
    std::fs::create_dir_all(dir).map_err(|e| failed(&e))?;
    let seed = IdentitySeed::generate().map_err(|e| failed(&e))?;
    let mut line = Zeroizing::new(hex::encode(seed.as_bytes()));
    line.push('\n');
    // On Unix a temporary file is readable and writable by its owner only.
    let mut file = tempfile::Builder::new()
        .prefix(".device-key-")
        .tempfile_in(dir)
        .map_err(|e| failed(&e))?;
    file.write_all(line.as_bytes())
        .and_then(|()| file.as_file().sync_all())
        .map_err(|e| failed(&e))?;
    match file.persist_noclobber(path) {
        Ok(_) => info!(path = %path.display(), "made a device key"),
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {
            debug!(path = %path.display(), "another process made the device key first");
        }
        Err(e) => return Err(failed(&e.error)),
    }
    Ok(())
}

/// Reads the key file at `path`.
fn read(path: &Path) -> Result<IdentitySeed, SignerError> {
    let mut text = Zeroizing::new(String::new());
    open_private(KEY_FILE, path)?
        .read_to_string(&mut text)
        .map_err(|e| unreadable(KEY_FILE, path, &e))?;
    let mut seed = Zeroizing::new([0u8; SEED_LEN]);
    hex::decode_to_slice(text.trim(), &mut *seed).map_err(|_| {
        SignerError(format!(
            "{KEY_FILE} {} holds no device key: delete it, and a new one is made that you \
             approve in the web app",
            path.display()
        ))
    })?;
    debug!(path = %path.display(), "read the device key");
    Ok(IdentitySeed::from_bytes(*seed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(path: &Path) -> Device {
        Device::new(DeviceConfig {
            key_file: Some(path.to_owned()),
            name: "laptop".into(),
        })
    }

    fn id(device: &Device) -> String {
        match device.key() {
            Ok(key) => key.user_id().expect("uid").0,
            Err(e) => panic!("expected a key: {e}"),
        }
    }

    fn refused(device: &Device) -> String {
        match device.key() {
            Ok(_) => panic!("expected a refusal"),
            Err(e) => e.0,
        }
    }

    #[test]
    fn a_key_is_made_once_for_its_owner_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("new/dir/device.key");
        let first = device(&path);
        assert!(!path.exists(), "nothing is made before it is needed");
        let made = id(&first);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("file").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(id(&device(&path)), made, "another process shares it");
        std::fs::remove_file(&path).expect("remove");
        assert_eq!(id(&first), made, "a process keeps its key");
        assert_ne!(id(&device(&path)), made, "a new file is a new device");
    }

    #[test]
    fn processes_starting_together_agree_on_one_key() {
        const PROCESSES: usize = 4;
        let dir = tempfile::tempdir().expect("tempdir");
        for round in 0..100 {
            let path = dir.path().join(format!("{round}/device.key"));
            let start = std::sync::Barrier::new(PROCESSES);
            let seeds: Vec<[u8; SEED_LEN]> = std::thread::scope(|scope| {
                let started: Vec<_> = (0..PROCESSES)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            create(&path).expect("made or left alone");
                            *read(&path).expect("a whole key").as_bytes()
                        })
                    })
                    .collect();
                let ended = started.into_iter().map(|p| p.join().expect("no panic"));
                ended.collect()
            });
            assert!(seeds.iter().all(|seed| *seed == seeds[0]), "round {round}");
            let left = std::fs::read_dir(path.parent().expect("parent")).expect("dir");
            assert_eq!(left.count(), 1, "only the key file is left");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_key_others_can_read_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("device.key");
        let device = device(&path);
        create(&path).expect("made");
        for mode in [0o640, 0o604, 0o620] {
            let loose = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&path, loose).expect("chmod");
            let error = refused(&device);
            assert!(
                error.contains(KEY_FILE) && error.contains("chmod 600"),
                "{error}"
            );
        }
        let tight = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(&path, tight).expect("chmod");
        id(&device);
    }

    #[test]
    fn a_file_without_a_key_and_a_missing_path_are_explained() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("device.key");
        create(&path).expect("made");
        for contents in ["", "abcd", &"zz".repeat(SEED_LEN)] {
            std::fs::write(&path, contents).expect("write");
            let error = refused(&device(&path));
            assert!(error.contains("holds no device key"), "{error}");
        }
        let nowhere = Device::new(DeviceConfig {
            key_file: None,
            name: "laptop".into(),
        });
        assert!(refused(&nowhere).contains(KEY_FILE));
        // A directory cannot be made under a file.
        let error = refused(&device(&path.join("device.key")));
        assert!(error.contains("could not create"), "{error}");
        // Nor a finished key be moved to a name no file system takes.
        let error = refused(&device(&dir.path().join("x".repeat(300))));
        assert!(error.contains("could not create"), "{error}");
        assert!(format!("{nowhere:?}").contains("laptop"));
    }
}
