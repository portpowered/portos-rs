//! Credential records as files in one private directory.
use super::CredentialStore;
use crate::AuthError;
use portos_types::Secret;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

/// Each record is one file in a private directory. Writes go to a temporary
/// file in the same directory, are synced, then renamed over the record.
///
/// On Unix the directory is made `0700` and each record starts `0600`. On
/// Windows the directory keeps the ACL it inherits, so it must sit under the
/// user's profile (for example `%LOCALAPPDATA%`).
/// TODO: encrypt records at rest with DPAPI on Windows and the Keychain on macOS.
pub struct FileStore {
    directory: PathBuf,
}

impl FileStore {
    /// Create (if needed) and restrict the private directory.
    ///
    /// # Errors
    /// Returns a storage error when the directory cannot be created or restricted.
    pub fn open(directory: &Path) -> Result<Self, AuthError> {
        fs::create_dir_all(directory).map_err(|_| AuthError::Storage)?;
        restrict_directory(directory)?;
        Ok(Self {
            directory: directory.to_path_buf(),
        })
    }

    /// The directory this store keeps its records in.
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn path(&self, name: &str) -> Result<PathBuf, AuthError> {
        let plain = !name.is_empty()
            && name != "."
            && name != ".."
            && !name.contains(['/', '\\', ':'])
            && !name.chars().any(char::is_control);
        if !plain {
            return Err(AuthError::Storage);
        }
        Ok(self.directory.join(name))
    }
}

impl CredentialStore for FileStore {
    fn load(&self, name: &str) -> Result<Option<Secret<Vec<u8>>>, AuthError> {
        match fs::read(self.path(name)?) {
            Ok(bytes) => Ok(Some(Secret::new(bytes))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(AuthError::Storage),
        }
    }

    fn save(&self, name: &str, bytes: &[u8]) -> Result<(), AuthError> {
        atomic_write(&self.path(name)?, bytes)
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), AuthError> {
    let parent = path.parent().ok_or(AuthError::Storage)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|_| AuthError::Storage)?;
    // NamedTempFile starts with mode 0600. Replacement never opens/truncates the old file.
    temp.write_all(bytes).map_err(|_| AuthError::Storage)?;
    temp.as_file().sync_all().map_err(|_| AuthError::Storage)?;
    temp.persist(path).map_err(|_| AuthError::Storage)?;
    #[cfg(unix)]
    fs::File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| AuthError::Storage)?;
    Ok(())
}

#[cfg(unix)]
fn restrict_directory(path: &Path) -> Result<(), AuthError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|_| AuthError::Storage)
}

/// The directory keeps its inherited ACL; it must be a directory.
/// TODO: set an owner-only DACL once a Windows ACL dependency is approved.
#[cfg(not(unix))]
fn restrict_directory(path: &Path) -> Result<(), AuthError> {
    fs::metadata(path)
        .ok()
        .filter(fs::Metadata::is_dir)
        .map(|_| ())
        .ok_or(AuthError::Storage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_and_names_stay_inside_the_directory() {
        let home = tempfile::tempdir().unwrap();
        let store = FileStore::open(&home.path().join("nested")).unwrap();
        assert!(store.load("grant.json").unwrap().is_none());
        store.save("grant.json", b"one").unwrap();
        store.save("grant.json", b"two").unwrap();
        assert_eq!(store.load("grant.json").unwrap().unwrap().expose(), b"two");
        for name in ["", ".", "..", "../grant.json", "a/b", "a\\b", "c:x", "a\nb"] {
            assert_eq!(store.save(name, b"x").err(), Some(AuthError::Storage), "{name:?}");
        }
        let names: Vec<_> = fs::read_dir(store.directory())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["grant.json"]);
    }

    #[test]
    fn a_file_in_place_of_the_directory_is_refused() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("taken");
        fs::write(&path, b"").unwrap();
        assert!(FileStore::open(&path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_directory_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let store = FileStore::open(home.path()).unwrap();
        let mode = fs::metadata(store.directory()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
