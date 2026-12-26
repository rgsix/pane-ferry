use crate::runtime::MutexExt;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const EXECUTABLE: &str = "Contents/MacOS/PaneFerryWindowHost";
const FALLBACK_ICON: &str = "Contents/Resources/PaneFerry.png";

/// Application identity must survive session IDs, window titles and code updates.
pub fn application_identity(
    endpoint: &impl serde::Serialize,
    application_key: &str,
) -> Result<String, serde_json::Error> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(1, endpoint, application_key))?)
    ))
}

fn display_name(value: Option<&str>) -> String {
    let value: String = value
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    let value = value.trim();
    if value.is_empty() {
        "Linux 应用".into()
    } else {
        value.into()
    }
}

fn filename(name: &str) -> String {
    let mut value = String::new();
    for character in name.chars() {
        let character = if matches!(character, '/' | ':' | '\\') {
            '_'
        } else {
            character
        };
        if value.len() + character.len_utf8() > 180 {
            break;
        }
        value.push(character);
    }
    let value = value.trim_matches([' ', '.']);
    format!(
        "{}.app",
        if value.is_empty() {
            "Linux 应用"
        } else {
            value
        }
    )
}

// ctime also changes when a same-size replacement restores the old mtime.
// Only cache digests, never executable bytes or a successful path lookup.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
    dev: u64,
    ino: u64,
    size: u64,
    mode: u32,
    mtime: (i64, i64),
    ctime: (i64, i64),
}
impl Fingerprint {
    fn from_metadata(info: fs::Metadata) -> io::Result<Self> {
        if !info.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self {
            dev: info.dev(),
            ino: info.ino(),
            size: info.len(),
            mode: info.mode(),
            mtime: (info.mtime(), info.mtime_nsec()),
            ctime: (info.ctime(), info.ctime_nsec()),
        })
    }
    fn at(path: &Path) -> io::Result<Self> {
        Self::from_metadata(fs::symlink_metadata(path)?)
    }
}

type Hash = [u8; 32];
static DIGESTS: LazyLock<Mutex<HashMap<PathBuf, (Fingerprint, Hash)>>> =
    LazyLock::new(Mutex::default);

fn remember(path: &Path, stamp: Fingerprint, hash: Hash) {
    let mut cache = DIGESTS.lock_recover();
    if cache.len() >= 512 {
        cache.clear();
    }
    cache.insert(path.to_owned(), (stamp, hash));
}

#[cfg(test)]
thread_local! { static CONTENT_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

fn read_regular(path: &Path, stamp: Fingerprint) -> io::Result<Vec<u8>> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if Fingerprint::from_metadata(file.metadata()?)? != stamp {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(test)]
    CONTENT_READS.with(|count| count.set(count.get() + 1));
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if bytes.len() as u64 != stamp.size || Fingerprint::at(path)? != stamp {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

struct Asset {
    stamp: Fingerprint,
    hash: Hash,
    // A cold miss already read the source. Reuse it when publishing a bundle.
    bytes: Option<Vec<u8>>,
}
impl Asset {
    fn inspect(path: &Path) -> io::Result<Self> {
        Self::inspect_at(path, Fingerprint::at(path)?)
    }
    fn inspect_at(path: &Path, stamp: Fingerprint) -> io::Result<Self> {
        if let Some((_, hash)) = DIGESTS
            .lock_recover()
            .get(path)
            .copied()
            .filter(|(old, _)| *old == stamp)
        {
            return Ok(Self {
                stamp,
                hash,
                bytes: None,
            });
        }
        let bytes = read_regular(path, stamp)?;
        let hash = Sha256::digest(&bytes).into();
        remember(path, stamp, hash);
        Ok(Self {
            stamp,
            hash,
            bytes: Some(bytes),
        })
    }
    fn materialize(self, path: &Path) -> io::Result<Vec<u8>> {
        if let Some(bytes) = self.bytes {
            return Ok(bytes);
        }
        let bytes = read_regular(path, self.stamp)?;
        if Hash::from(Sha256::digest(&bytes)) != self.hash {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    }
}

fn matches_bundle(
    generation: &Path,
    bundle: &Path,
    expected: &[(&str, u32, u64, Hash)],
) -> io::Result<bool> {
    for path in [
        generation,
        bundle,
        &bundle.join("Contents"),
        &bundle.join("Contents/MacOS"),
        &bundle.join("Contents/Resources"),
    ] {
        if !fs::symlink_metadata(path)?.is_dir() {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    for &(name, mode, size, hash) in expected {
        let path = bundle.join(name);
        let stamp = Fingerprint::at(&path)?;
        if stamp.mode & 0o7777 != mode
            || stamp.size != size
            || Asset::inspect_at(&path, stamp)?.hash != hash
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn private_directory(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;
    if !fs::symlink_metadata(path)?.file_type().is_dir() {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

fn write_new(path: &Path, data: &[u8], mode: u32) -> io::Result<Fingerprint> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    Fingerprint::from_metadata(file.metadata()?)
}

fn publish(staging: &Path, generation: &Path, repair: bool) -> io::Result<()> {
    if !repair {
        return fs::rename(staging, generation);
    }
    // Swap complete directories atomically, without writing through an old
    // executable or exposing a half-repaired bundle to another launcher.
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(staging.as_os_str().as_bytes())?;
    let to = CString::new(generation.as_os_str().as_bytes())?;
    // SAFETY: the two NUL-terminated paths live for the duration of the call.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if fs::remove_dir_all(staging).is_err() {
        eprintln!("旧窗口入口缓存清理失败。");
    }
    Ok(())
}

// A one-day grace period covers prepare→spawn and older hosts without leases.
// Running executable paths pin their entire immutable generation.
fn collect_generations(
    directory: &Path,
    current: &Path,
    running: &[PathBuf],
    now: std::time::SystemTime,
) -> std::io::Result<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.len() != 64
            || !name.bytes().all(|b| b.is_ascii_hexdigit())
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let path = entry.path();
        if path == current || running.iter().any(|binary| binary.starts_with(&path)) {
            continue;
        }
        entries.push((path, entry.metadata()?.modified()?));
    }
    entries.sort_by_key(|(_, modified)| *modified);
    let mut count = entries.len();
    for (path, modified) in entries {
        let age = now.duration_since(modified).unwrap_or_default();
        if age.as_secs() >= 86400 && (age.as_secs() > 7 * 86400 || count > 32) {
            fs::remove_dir_all(path)?;
            count -= 1;
        }
    }
    Ok(())
}
fn collection_due(last: &Mutex<Option<Instant>>, now: Instant) -> bool {
    let mut last = last.lock_recover();
    if last.is_some_and(|time| now.saturating_duration_since(time) < Duration::from_secs(300)) {
        return false;
    }
    *last = Some(now);
    true
}

fn collect_idle_generations(directory: &Path, current: &Path) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    if !collection_due(&LAST, Instant::now()) {
        return;
    }
    // Failure to inspect running processes means no deletion, never guessing.
    if let Ok(output) = std::process::Command::new("/bin/ps")
        .args(["-axo", "comm="])
        .output()
    {
        if output.status.success() {
            if let Ok(paths) = String::from_utf8(output.stdout) {
                let running: Vec<_> = paths.lines().map(|p| PathBuf::from(p.trim())).collect();
                if collect_generations(directory, current, &running, std::time::SystemTime::now())
                    .is_err()
                {
                    eprintln!("窗口入口缓存清理失败。");
                }
            }
        }
    }
}

/// Dock and application switching read bundle identity before AppKit starts.
/// Give each remote application its own immutable local bundle, without editing
/// the installed package or rewriting a running host during an application update.
pub fn prepare(
    directory: &Path,
    source: &Path,
    endpoint: &impl serde::Serialize,
    app_id: &str,
    name: Option<&str>,
) -> Result<PathBuf, String> {
    prepare_inner(directory, source, endpoint, app_id, name)
        .map_err(|_| "无法准备本机应用窗口入口，请重试连接。".into())
}

fn prepare_inner(
    directory: &Path,
    source: &Path,
    endpoint: &impl serde::Serialize,
    app_id: &str,
    name: Option<&str>,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let name = display_name(name);
    let binary = Asset::inspect(source)?;
    let source_bundle = source
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or("invalid WindowHost bundle")?;
    let icon_path = source_bundle.join(FALLBACK_ICON);
    let icon = Asset::inspect(&icon_path)?;
    let mut digest = Sha256::new();
    let application = application_identity(endpoint, app_id)?;
    digest.update(serde_json::to_vec(&(2, &application, &name))?);
    digest.update(binary.hash);
    digest.update(icon.hash);
    let identity = format!("{:x}", digest.finalize());
    let mut properties = plist::Dictionary::new();
    for (key, value) in [
        ("CFBundleName", name.as_str()),
        ("CFBundleDisplayName", name.as_str()),
        (
            "CFBundleIdentifier",
            &format!("io.lanremoteapp.host.{application}"),
        ),
        ("CFBundleExecutable", "PaneFerryWindowHost"),
        ("CFBundlePackageType", "APPL"),
        ("CFBundleInfoDictionaryVersion", "6.0"),
        ("CFBundleVersion", "1"),
        ("CFBundleShortVersionString", env!("CARGO_PKG_VERSION")),
        ("LSMinimumSystemVersion", "12.0"),
    ] {
        properties.insert(key.into(), value.into());
    }
    properties.insert("NSHighResolutionCapable".into(), true.into());
    let mut info = Vec::new();
    plist::Value::Dictionary(properties).to_writer_xml(&mut info)?;

    private_directory(directory)?;
    let lock_path = directory.join(".bundles.lock");
    if lock_path.is_symlink() {
        return Err("invalid bundle lock".into());
    }
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(lock_path)?;
    lock.lock()?;
    let generation = directory.join(&identity);
    let bundle = generation.join(filename(&name));
    let expected = [
        (EXECUTABLE, 0o700, binary.stamp.size, binary.hash),
        (FALLBACK_ICON, 0o600, icon.stamp.size, icon.hash),
        (
            "Contents/Info.plist",
            0o600,
            info.len() as u64,
            Sha256::digest(&info).into(),
        ),
    ];
    let repair = match matches_bundle(&generation, &bundle, &expected) {
        Ok(true) => {
            fs::File::open(&generation)?.set_modified(std::time::SystemTime::now())?;
            collect_idle_generations(directory, &generation);
            return Ok(bundle.join(EXECUTABLE));
        }
        Ok(false) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => generation.try_exists()?,
        Err(e) => return Err(e.into()),
    };
    let binary = binary.materialize(source)?;
    let icon = icon.materialize(&icon_path)?;
    // The lock serializes both threads and separate launchers. Publish only a
    // complete generation; existing generations and running binaries stay intact.
    let staging = directory.join(format!(
        ".building-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    fs::create_dir(&staging)?;
    let result = (|| {
        let staged = staging.join(filename(&name));
        private_directory(&staged.join("Contents/MacOS"))?;
        private_directory(&staged.join("Contents/Resources"))?;
        let mut written = Vec::new();
        for ((name, mode, _, hash), bytes) in expected.into_iter().zip([&binary, &icon, &info]) {
            let stamp = write_new(&staged.join(name), bytes, mode)?;
            written.push((bundle.join(name), stamp, hash));
        }
        publish(&staging, &generation, repair)?;
        for (path, stamp, hash) in written {
            remember(&path, stamp, hash);
        }
        collect_idle_generations(directory, &generation);
        Ok(bundle.join(EXECUTABLE))
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn process_scan_is_throttled_for_five_minutes() {
        let last = Mutex::new(None);
        let now = Instant::now();
        assert!(collection_due(&last, now));
        assert!(!collection_due(&last, now));
        assert!(!collection_due(&last, now + Duration::from_secs(299)));
        assert!(collection_due(&last, now + Duration::from_secs(300)));
        assert!(!collection_due(&last, now + Duration::from_secs(301)));
    }

    #[test]
    fn warm_bundle_skips_content_reads_and_changed_files_are_revalidated() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.app");
        let cache = root.path().join("cache");
        private_directory(&source.join("Contents/MacOS")).unwrap();
        private_directory(&source.join("Contents/Resources")).unwrap();
        fs::write(source.join(EXECUTABLE), b"fixture v1").unwrap();
        fs::write(source.join(FALLBACK_ICON), b"icon v1").unwrap();
        let prepare_host = || {
            prepare(
                &cache,
                &source.join(EXECUTABLE),
                &"device",
                "app",
                Some("Editor"),
            )
            .unwrap()
        };
        let host = prepare_host();
        let bundle = host.ancestors().nth(3).unwrap();
        let icon = bundle.join(FALLBACK_ICON);
        let info = bundle.join("Contents/Info.plist");
        let before = CONTENT_READS.with(|count| count.get());
        assert_eq!(prepare_host(), host);
        assert_eq!(CONTENT_READS.with(|count| count.get()), before);

        // Same size and mtime are not enough to trust a modified executable.
        let modified = fs::metadata(&host).unwrap().modified().unwrap();
        fs::write(&host, b"altered v1").unwrap();
        fs::File::open(&host)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(prepare_host(), host);
        assert_eq!(fs::read(&host).unwrap(), b"fixture v1");
        assert!(CONTENT_READS.with(|count| count.get()) > before);

        fs::remove_file(&icon).unwrap();
        assert_eq!(prepare_host(), host);
        assert_eq!(fs::read(&icon).unwrap(), b"icon v1");
        fs::write(&info, b"invalid").unwrap();
        assert_eq!(prepare_host(), host);
        assert!(plist::Value::from_file(&info).is_ok());
        fs::set_permissions(&host, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(prepare_host(), host);
        assert_eq!(fs::metadata(&host).unwrap().mode() & 0o777, 0o700);

        fs::write(source.join(FALLBACK_ICON), b"icon v2").unwrap();
        let next = prepare_host();
        assert_ne!(next, host);
        assert_eq!(fs::read(&icon).unwrap(), b"icon v1");
        fs::write(source.join(EXECUTABLE), b"fixture v2").unwrap();
        let updated = prepare_host();
        assert_ne!(updated, next);
        assert_eq!(fs::read(updated).unwrap(), b"fixture v2");
        assert_eq!(fs::read(&host).unwrap(), b"fixture v1");
    }

    #[test]
    fn cache_collection_preserves_current_running_and_recent_generations() {
        let root = std::env::temp_dir().join(format!("paneferry-gc-{}", std::process::id()));
        private_directory(&root).unwrap();
        let paths: Vec<_> = (1..=4).map(|n| root.join(format!("{n:064x}"))).collect();
        for path in &paths {
            private_directory(path).unwrap();
        }
        let now = std::time::SystemTime::now();
        for path in &paths[..3] {
            fs::File::open(path)
                .unwrap()
                .set_modified(now - std::time::Duration::from_secs(8 * 86400))
                .unwrap();
        }
        collect_generations(&root, &paths[0], &[paths[1].join(EXECUTABLE)], now).unwrap();
        assert!(paths[0].exists() && paths[1].exists() && !paths[2].exists() && paths[3].exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn names_are_bundle_metadata_and_safe_paths_with_isolated_immutable_generations() {
        let root = std::env::temp_dir().join(format!("paneferry-bundle-{}", std::process::id()));
        let source = root.join("source.app");
        private_directory(&source.join("Contents/MacOS")).unwrap();
        private_directory(&source.join("Contents/Resources")).unwrap();
        fs::write(source.join(EXECUTABLE), b"fixture binary v1").unwrap();
        fs::write(source.join(FALLBACK_ICON), b"fixture icon").unwrap();
        let endpoint = serde_json::json!({"transport":"quic","device_id":"device-a"});
        let cache = root.join("cache");
        let original = prepare(
            &cache,
            &source.join(EXECUTABLE),
            &endpoint,
            "app1",
            Some("../设置 & <测试>🙂"),
        )
        .unwrap();
        let bundle = original
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let info = plist::Value::from_file(bundle.join("Contents/Info.plist")).unwrap();
        assert_eq!(
            info.as_dictionary().unwrap()["CFBundleDisplayName"].as_string(),
            Some("../设置 & <测试>🙂")
        );
        assert_eq!(bundle.file_name().unwrap(), "_设置 & <测试>🙂.app");
        assert_eq!(
            prepare(
                &cache,
                &source.join(EXECUTABLE),
                &endpoint,
                "app1",
                Some("../设置 & <测试>🙂")
            )
            .unwrap(),
            original
        );
        assert_eq!(
            fs::metadata(&cache).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&original).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_ne!(
            prepare(
                &cache,
                &source.join(EXECUTABLE),
                &endpoint,
                "app2",
                Some("../设置 & <测试>🙂")
            )
            .unwrap(),
            original
        );
        let other_endpoint = serde_json::json!({"transport":"quic","device_id":"device-b"});
        assert_ne!(
            prepare(
                &cache,
                &source.join(EXECUTABLE),
                &other_endpoint,
                "app1",
                Some("../设置 & <测试>🙂")
            )
            .unwrap(),
            original
        );
        assert_ne!(
            prepare(
                &cache,
                &source.join(EXECUTABLE),
                &endpoint,
                "app1",
                Some("Firefox")
            )
            .unwrap(),
            original
        );
        let bundle_id = info.as_dictionary().unwrap()["CFBundleIdentifier"]
            .as_string()
            .unwrap();
        fs::write(source.join(EXECUTABLE), b"fixture binary v2").unwrap();
        let updated = prepare(
            &cache,
            &source.join(EXECUTABLE),
            &endpoint,
            "app1",
            Some("新窗口标题"),
        )
        .unwrap();
        assert_ne!(updated, original);
        let updated_info = plist::Value::from_file(
            updated
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("Info.plist"),
        )
        .unwrap();
        assert_eq!(
            updated_info.as_dictionary().unwrap()["CFBundleIdentifier"]
                .as_string()
                .unwrap(),
            bundle_id,
            "code and display name updates preserve Dock identity"
        );
        assert_ne!(
            application_identity(&endpoint, "app1").unwrap(),
            application_identity(&endpoint, "app2").unwrap()
        );
        assert_ne!(
            application_identity(&endpoint, "app1").unwrap(),
            application_identity(&other_endpoint, "app1").unwrap()
        );
        assert_eq!(
            fs::read(&original).unwrap(),
            b"fixture binary v1",
            "updates never overwrite a running generation"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn missing_names_are_usable_and_path_components_cannot_escape() {
        assert_eq!(display_name(None), "Linux 应用");
        assert_eq!(display_name(Some(" \n\0\t ")), "Linux 应用");
        assert_eq!(display_name(Some(" 设置\n")), "设置");
        assert_eq!(filename("../../"), "_.._.app");
        assert_eq!(
            Path::new(&filename(&"😀".repeat(100))).components().count(),
            1
        );
        assert!(filename(&"😀".repeat(100)).len() <= 184);
    }

    #[test]
    fn cached_bundles_reject_symlink_retargeting_without_writing_outside() {
        let root =
            std::env::temp_dir().join(format!("paneferry-bundle-links-{}", std::process::id()));
        let source = root.join("source.app");
        private_directory(&source.join("Contents/MacOS")).unwrap();
        private_directory(&source.join("Contents/Resources")).unwrap();
        fs::write(source.join(EXECUTABLE), b"fixture binary").unwrap();
        fs::write(source.join(FALLBACK_ICON), b"fixture icon").unwrap();
        let endpoint = serde_json::json!({"transport":"quic","device_id":"device-a"});
        let cache = root.join("cache");
        let host = prepare(
            &cache,
            &source.join(EXECUTABLE),
            &endpoint,
            "app",
            Some("设置"),
        )
        .unwrap();
        let unrelated = root.join("unrelated");
        fs::write(&unrelated, b"unrelated content").unwrap();
        fs::remove_file(&host).unwrap();
        std::os::unix::fs::symlink(&unrelated, &host).unwrap();
        assert!(prepare(
            &cache,
            &source.join(EXECUTABLE),
            &endpoint,
            "app",
            Some("设置")
        )
        .is_err());
        assert_eq!(fs::read(&unrelated).unwrap(), b"unrelated content");
        let linked_cache = root.join("linked-cache");
        std::os::unix::fs::symlink(&cache, &linked_cache).unwrap();
        assert!(prepare(
            &linked_cache,
            &source.join(EXECUTABLE),
            &endpoint,
            "app",
            Some("Firefox")
        )
        .is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
