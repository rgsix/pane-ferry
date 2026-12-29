//! Small launcher preferences. Read legacy regular files, then replace them
//! with private files on save. Never follow a settings link or reparse point.
use paneferry_platform::storage;
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};

const LIMIT: u64 = 1024 * 1024;

fn parent(path: &Path) -> io::Result<&Path> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    match fs::symlink_metadata(dir) {
        Ok(info) if !info.is_dir() || storage::is_reparse(&info) => {
            return Err(io::ErrorKind::InvalidInput.into())
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => (),
    }
    Ok(dir)
}

fn check_file(info: &fs::Metadata) -> io::Result<()> {
    if !info.is_file() || storage::is_reparse(info) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if info.uid() != unsafe { libc::geteuid() } || info.nlink() != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

pub fn read<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    parent(path)?;
    check_file(&fs::symlink_metadata(path)?)?;
    let mut options = storage::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.read(true).open(path)?;
    check_file(&file.metadata()?)?;
    let mut bytes = Vec::new();
    file.take(LIMIT).read_to_end(&mut bytes)?;
    if bytes.len() as u64 >= LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn load<T: DeserializeOwned + Default>(path: &Path) -> T {
    read(path).unwrap_or_else(|error| {
        if error.kind() != io::ErrorKind::NotFound {
            eprintln!("本机偏好设置读取失败，已使用默认值。");
        }
        T::default()
    })
}

pub fn save(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let directory = parent(path)?;
    match fs::symlink_metadata(path) {
        Ok(info) => check_file(&info)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() as u64 >= LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    storage::private_directory(directory)?;
    let pending = directory.join(format!(".settings-{}.tmp", uuid::Uuid::new_v4()));
    let mut file = storage::options()
        .write(true)
        .create_new(true)
        .open(&pending)?;
    let result = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        storage::check_private_file(&pending)?;
        storage::replace(&pending, path)
    })();
    if result.is_err() && fs::remove_file(&pending).is_err() {
        eprintln!("临时偏好设置文件清理失败。");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_files_are_readable_and_replaced_privately() {
        let dir = tempfile::tempdir().unwrap();
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
        let path = dir.path().join("preferences.json");
        fs::write(&path, b"42").unwrap();
        assert_eq!(load::<u32>(&path), 42);
        save(&path, &43).unwrap();
        storage::check_private_file(&path).unwrap();
        assert_eq!(read::<u32>(&path).unwrap(), 43);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn settings_never_follow_links_or_reuse_predictable_temporary_files() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside");
        let dir = root.path().join("private");
        fs::create_dir(&outside).unwrap();
        fs::create_dir(&dir).unwrap();
        let other = outside.join("value.json");
        fs::write(&other, b"42").unwrap();
        let path = dir.join("value.json");
        let linked = root.path().join("linked");
        symlink(&outside, &linked).unwrap();
        symlink(&other, &path).unwrap();
        for unsafe_path in [&path, &linked.join("value.json")] {
            assert!(read::<u32>(unsafe_path).is_err());
            assert!(save(unsafe_path, &43).is_err());
        }
        fs::remove_file(&path).unwrap();
        symlink(&other, path.with_extension("tmp")).unwrap();
        save(&path, &44).unwrap();
        assert_eq!(read::<u32>(&path).unwrap(), 44);
        assert_eq!(fs::read(other).unwrap(), b"42");
    }
}
