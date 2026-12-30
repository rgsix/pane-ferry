//! Manual updates only. Nothing in Service::new performs I/O or starts a task.
mod curl;
mod release;

use crate::runtime::MutexExt;
use curl::{Curl, Request, Transport};
use paneferry_platform::storage;
use release::{digest, Kind, Package, UpdateInfo, CURRENT, MAX_PACKAGE, RELEASES};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{Emitter, Manager};
use tokio::{
    io::AsyncReadExt,
    sync::{oneshot, Mutex as AsyncMutex, OwnedMutexGuard},
};

const BUSY: &str = "已有更新操作正在进行，请稍后重试。";
const CACHE_ERROR: &str = "无法写入更新缓存，请检查目录权限和磁盘空间。";
const INVALID_FILE: &str = "安装包已丢失或被替换，请重新下载。";
const MISMATCH: &str = "SHA-256 校验失败，安装包可能已损坏，请重新下载。";

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Phase {
    #[default]
    Idle,
    Downloading,
    Verifying,
    Ready,
    Error,
    Cancelled,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadStatus {
    // Event and IPC replies can arrive in either order.
    revision: u64,
    state: Phase,
    version: String,
    kind: Option<Kind>,
    downloaded_bytes: u64,
    total_bytes: u64,
    verified_path: Option<PathBuf>,
    sha256: Option<String>,
    install_command: Option<String>,
    platform_hint: String,
    error: Option<String>,
}

impl DownloadStatus {
    fn ready(&mut self, path: PathBuf) {
        self.state = Phase::Ready;
        self.downloaded_bytes = self.total_bytes;
        self.install_command = match self.kind {
            Some(Kind::Deb | Kind::TarGz) => {
                let command = if self.kind == Some(Kind::Deb) {
                    "sudo apt install"
                } else {
                    "tar -xzf"
                };
                let escaped = path.to_string_lossy().replace('\'', "'\\''");
                Some(format!("{command} '{escaped}'"))
            }
            _ => None,
        };
        self.verified_path = Some(path);
    }

    fn fail(&mut self, message: String) {
        self.state = Phase::Error;
        self.error = Some(message);
        self.verified_path = None;
        self.install_command = None;
    }
}

#[derive(Default)]
struct State {
    checked: Option<UpdateInfo>,
    status: DownloadStatus,
    cancel: Option<oneshot::Sender<()>>,
}

pub struct Service {
    cache: Option<PathBuf>,
    state: Mutex<State>,
    // Protect the check -> download -> handoff association, without holding a
    // synchronous lock during network or file I/O. Reads and cancel stay live.
    operation: Arc<AsyncMutex<()>>,
}

struct Download {
    _operation: OwnedMutexGuard<()>,
    package: Package,
    path: PathBuf,
    cancel: oneshot::Receiver<()>,
}

struct PartialFile(PathBuf);
impl Drop for PartialFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

async fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<tokio::fs::File, String> {
    let expected = digest(expected_hex).ok_or(MISMATCH)?;
    let meta = fs::symlink_metadata(path).map_err(|_| INVALID_FILE)?;
    if !meta.is_file() || storage::is_reparse(&meta) || meta.len() > MAX_PACKAGE {
        return Err(INVALID_FILE.into());
    }
    let mut options = storage::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Hold a read-only share through CreateProcess, denying replacement.
        options.share_mode(1); // FILE_SHARE_READ
    }
    let file = options.read(true).open(path).map_err(|_| INVALID_FILE)?;
    let opened = file.metadata().map_err(|_| INVALID_FILE)?;
    if !opened.is_file() || storage::is_reparse(&opened) || opened.len() > MAX_PACKAGE {
        return Err(INVALID_FILE.into());
    }
    let mut reader = tokio::fs::File::from_std(file).take(MAX_PACKAGE + 1);
    let mut hash = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    loop {
        let read = reader.read(&mut buf).await.map_err(|_| INVALID_FILE)?;
        if read == 0 {
            break;
        }
        hash.update(&buf[..read]);
    }
    if reader.limit() == 0 || format!("{:x}", hash.finalize()) != expected {
        return Err(MISMATCH.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let after = fs::symlink_metadata(path).map_err(|_| INVALID_FILE)?;
        if (
            opened.dev(),
            opened.ino(),
            opened.ctime(),
            opened.ctime_nsec(),
        ) != (after.dev(), after.ino(), after.ctime(), after.ctime_nsec())
        {
            return Err(INVALID_FILE.into());
        }
    }
    Ok(reader.into_inner())
}

impl Service {
    pub fn new(cache: Option<PathBuf>) -> Self {
        Self {
            cache,
            state: Mutex::default(),
            operation: Arc::default(),
        }
    }

    fn status(&self) -> DownloadStatus {
        self.state.lock_recover().status.clone()
    }

    fn publish(&self, status: &mut DownloadStatus, emit: &impl Fn(&DownloadStatus)) {
        let mut state = self.state.lock_recover();
        status.revision = state.status.revision + 1;
        state.status = status.clone();
        drop(state);
        emit(status);
    }

    async fn check(
        &self,
        client: &impl Transport,
        os: &str,
        arch: &str,
        has_dpkg: bool,
    ) -> Result<UpdateInfo, String> {
        let _guard = self.operation.try_lock().map_err(|_| BUSY)?;
        let result = release::check(client, os, arch, has_dpkg).await;
        let mut state = self.state.lock_recover();
        state.checked = result.as_ref().ok().cloned();
        state.status = DownloadStatus {
            revision: state.status.revision + 1,
            ..Default::default()
        };
        result
    }

    async fn prepare(&self, emit: &impl Fn(&DownloadStatus)) -> Result<Option<Download>, String> {
        let operation = self.operation.clone().try_lock_owned().map_err(|_| BUSY)?;
        let info = self
            .state
            .lock_recover()
            .checked
            .clone()
            .ok_or("请先检查更新。")?;
        let package = info
            .asset
            .filter(|_| info.can_download && info.update_available)
            .ok_or("没有可校验的更新安装包，请查看发布页。")?;
        let hash = package.sha256.as_deref().ok_or(MISMATCH)?;
        let updates = self.cache.as_ref().ok_or(CACHE_ERROR)?.join("updates");
        let directory = updates.join(&info.latest_version);
        storage::private_directory(&updates).map_err(|_| CACHE_ERROR)?;
        storage::private_directory(&directory).map_err(|_| CACHE_ERROR)?;
        let mut path = directory.join(&package.name);
        let mut status = DownloadStatus {
            version: info.latest_version,
            kind: Some(package.kind),
            total_bytes: package.size,
            sha256: package.sha256.clone(),
            platform_hint: info.platform_hint,
            ..Default::default()
        };
        if let Some(previous) = self.status().verified_path {
            path = previous;
        }
        if fs::symlink_metadata(&path).is_ok() {
            status.state = Phase::Verifying;
            self.publish(&mut status, emit);
            if verify_file_sha256(&path, hash).await.is_ok() {
                status.ready(path);
                self.publish(&mut status, emit);
                return Ok(None);
            }
            // Preserve unrelated or modified files, including dangling links.
            path = directory.join(format!("{}-{}", uuid::Uuid::new_v4(), package.name));
        }
        let (sender, cancel) = oneshot::channel();
        self.state.lock_recover().cancel = Some(sender);
        status.state = Phase::Downloading;
        self.publish(&mut status, emit);
        Ok(Some(Download {
            _operation: operation,
            package,
            path,
            cancel,
        }))
    }

    async fn run(
        &self,
        mut job: Download,
        client: &impl Transport,
        emit: impl Fn(&DownloadStatus),
    ) {
        let mut status = self.status();
        // Dropping the fetch future kills curl (kill_on_drop) and the part
        // guard unlinks the file before the terminal status becomes visible.
        let outcome = tokio::select! {
            biased;
            _ = &mut job.cancel => None,
            result = self.transfer(client, &job.package, &job.path, &mut status, &emit) => Some(result),
        };
        self.state.lock_recover().cancel = None;
        match outcome {
            None => status.state = Phase::Cancelled,
            Some(Err(message)) => status.fail(message),
            Some(Ok(())) => status.ready(job.path),
        }
        self.publish(&mut status, &emit);
    }

    async fn transfer(
        &self,
        client: &impl Transport,
        package: &Package,
        path: &Path,
        status: &mut DownloadStatus,
        emit: &impl Fn(&DownloadStatus),
    ) -> Result<(), String> {
        let temporary = path.with_file_name(format!(".{}.part", uuid::Uuid::new_v4()));
        let file = storage::options()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| CACHE_ERROR)?;
        let part = PartialFile(temporary);
        let mut output = tokio::fs::File::from_std(file);
        {
            let fetch = client.fetch(
                &package.download_url,
                Request::Package(package.size),
                &mut output,
            );
            tokio::pin!(fetch);
            let mut interval = tokio::time::interval(Duration::from_millis(200));
            loop {
                tokio::select! {
                    result = &mut fetch => { result?; break; }
                    _ = interval.tick() => {
                        let size = fs::metadata(&part.0).map_err(|_| CACHE_ERROR)?.len();
                        if size > package.size { return Err(MISMATCH.into()); }
                        if size != status.downloaded_bytes {
                            status.downloaded_bytes = size;
                            self.publish(status, emit);
                        }
                    }
                }
            }
        }
        output.sync_all().await.map_err(|_| CACHE_ERROR)?;
        drop(output);
        if fs::metadata(&part.0).map_err(|_| INVALID_FILE)?.len() != package.size {
            return Err(MISMATCH.into());
        }
        status.state = Phase::Verifying;
        status.downloaded_bytes = package.size;
        self.publish(status, emit);
        verify_file_sha256(&part.0, package.sha256.as_deref().ok_or(MISMATCH)?).await?;
        // Atomic no-replace publication. Unlike rename on Unix this cannot
        // clobber a destination created by another process during the download.
        fs::hard_link(&part.0, path).map_err(|_| CACHE_ERROR)?;
        Ok(())
    }

    pub async fn cancel(&self) -> DownloadStatus {
        let sender = self.state.lock_recover().cancel.take();
        if let Some(sender) = sender {
            let _ = sender.send(());
            // The worker owns the operation until curl and the part file are gone.
            let _guard = self.operation.lock().await;
        }
        self.status()
    }

    async fn open(
        &self,
        handoff: impl FnOnce(&Path, Kind, &DownloadStatus) -> Result<String, String>,
    ) -> Result<String, String> {
        let _guard = self.operation.try_lock().map_err(|_| BUSY)?;
        let mut status = self.status();
        if status.state != Phase::Ready {
            return Err("请先下载并校验安装包。".into());
        }
        let path = status.verified_path.as_deref().ok_or(INVALID_FILE)?;
        let kind = status.kind.ok_or(INVALID_FILE)?;
        match verify_file_sha256(path, status.sha256.as_deref().ok_or(MISMATCH)?).await {
            Ok(_verified_file) => handoff(path, kind, &status),
            Err(error) => {
                status.fail(error.clone());
                self.publish(&mut status, &|_| {});
                Err(error)
            }
        }
    }

    fn release_page(&self) -> Result<String, String> {
        let state = self.state.lock_recover();
        let url = state
            .checked
            .as_ref()
            .map(|info| info.release_url.clone())
            .unwrap_or_else(|| format!("{RELEASES}/latest"));
        release::validate_https_url(&url)?;
        if !url.starts_with(&format!("{RELEASES}/")) {
            return Err(release::INVALID_URL.into());
        }
        Ok(url)
    }
}

fn spawn(command: &mut Command) -> Result<(), String> {
    let mut child = command
        .spawn()
        .map_err(|_| "无法打开，请检查系统默认应用后重试。")?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn handoff(path: &Path, kind: Kind, status: &DownloadStatus) -> Result<String, String> {
    #[cfg(windows)]
    {
        let _ = status;
        match kind {
            Kind::Exe => spawn(&mut Command::new(path))?,
            Kind::Msi => spawn(Command::new("msiexec.exe").arg("/i").arg(path))?,
            _ => return Err(INVALID_FILE.into()),
        }
        Ok("已启动安装程序，请按提示完成更新。".into())
    }
    #[cfg(target_os = "macos")]
    {
        if kind != Kind::Zip {
            return Err(INVALID_FILE.into());
        }
        spawn(Command::new("/usr/bin/open").arg("-R").arg(path))?;
        Ok(status.platform_hint.clone())
    }
    #[cfg(target_os = "linux")]
    {
        if !matches!(kind, Kind::Deb | Kind::TarGz) {
            return Err(INVALID_FILE.into());
        }
        spawn(Command::new("xdg-open").arg(path.parent().ok_or(INVALID_FILE)?))?;
        status
            .install_command
            .clone()
            .ok_or_else(|| INVALID_FILE.into())
    }
}

#[tauri::command]
pub fn app_version() -> String {
    CURRENT.into()
}

#[tauri::command]
pub async fn check_for_updates(app: tauri::AppHandle) -> Result<UpdateInfo, String> {
    let has_dpkg = cfg!(target_os = "linux") && Path::new("/usr/bin/dpkg").is_file();
    app.state::<Service>()
        .check(
            &Curl,
            std::env::consts::OS,
            std::env::consts::ARCH,
            has_dpkg,
        )
        .await
}

fn progress(app: &tauri::AppHandle, status: &DownloadStatus) {
    let _ = app.emit_to("main", "update-progress", status);
}

#[tauri::command]
pub async fn download_update(app: tauri::AppHandle) -> Result<DownloadStatus, String> {
    let service = app.state::<Service>();
    if let Some(job) = service.prepare(&|status| progress(&app, status)).await? {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            handle
                .state::<Service>()
                .run(job, &Curl, |status| progress(&handle, status))
                .await;
        });
    }
    Ok(service.status())
}

#[tauri::command]
pub fn update_download_status(app: tauri::AppHandle) -> DownloadStatus {
    app.state::<Service>().status()
}

#[tauri::command]
pub async fn cancel_update_download(app: tauri::AppHandle) -> DownloadStatus {
    app.state::<Service>().cancel().await
}

#[tauri::command]
pub async fn open_downloaded_update(app: tauri::AppHandle) -> Result<String, String> {
    let service = app.state::<Service>();
    let result = service.open(handoff).await;
    progress(&app, &service.status());
    result
}

#[tauri::command]
pub fn open_release_page(app: tauri::AppHandle) -> Result<(), String> {
    let url = app.state::<Service>().release_page()?;
    #[cfg(windows)]
    let browser = "explorer.exe";
    #[cfg(target_os = "macos")]
    let browser = "/usr/bin/open";
    #[cfg(target_os = "linux")]
    let browser = "xdg-open";
    spawn(Command::new(browser).arg(url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use release::{
        parse_build_info_hashes, parse_sha256sums, select_asset, validate_https_url, Asset, SemVer,
        API,
    };
    use serde_json::{json, Value};
    use tokio::io::{AsyncWrite, AsyncWriteExt};

    const MAC: &str = "paneferry-v0.2.0-macos-arm64.zip";
    const WIN: &str = "paneferry-v0.2.0-windows-x86_64-setup.exe";
    const DEB: &str = "paneferry_0.2.0-1_amd64.deb";
    const TAR: &str = "paneferry-v0.2.0-linux-x86_64.tar.gz";
    const APK: &str = "paneferry-v0.2.0-android-arm64-v8a.apk";
    const MAC_HASH: &str = "bad30b20e5f37133c264b9fd23ab01d684129c20f14864834ba4c20f61604a83";
    const WIN_HASH: &str = "21e31a9d96eb0914417b9c5508854ed596b3338737cf8d99f4c1188de5115456";

    #[test]
    fn semver_precedence_and_invalid_identifiers() {
        let versions = [
            "0.2.0",
            "0.2.1",
            "0.3.0-1",
            "0.3.0-beta",
            "0.3.0-rc.1",
            "0.3.0-rc.10",
            "0.3.0",
            "1.0.0",
        ];
        assert!(versions
            .map(|s| SemVer::parse(s).unwrap())
            .windows(2)
            .all(|v| v[0] < v[1]));
        for invalid in [
            "",
            "1.2",
            "1.0.0.0",
            "v1.2.3",
            "1.02.0",
            "0.2.-1",
            " 1.2.3",
            "1.2.3-",
            "1.2.3-a..b",
            "1.2.3-rc.01",
            "1.2.3-rc/3",
            "+1.2.3",
        ] {
            assert!(SemVer::parse(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn manifests_use_exact_filenames_and_normalized_sha256() {
        let sums = format!(
            "{MAC_HASH}  {MAC}\n{}  {WIN}\r\n{MAC_HASH}  ../x\nabc  {TAR}\n",
            WIN_HASH.to_uppercase()
        );
        let hashes = parse_sha256sums(&sums);
        assert_eq!(hashes.len(), 2);
        assert_eq!(hashes[WIN], WIN_HASH);
        assert_eq!(hashes[MAC], MAC_HASH);
        let build = json!({"version":"0.2.0", "builds":{
            "macos":{"packages":[{"name":MAC, "size":6616512, "sha256":MAC_HASH}]},
            "windows":{"packages":[{"name":WIN, "size":4666163, "sha256":WIN_HASH}]},
            "linux":{"packages":[{"name":DEB, "size":1, "sha256":"x".repeat(64)}]},
            "android":{"packages":[{"name":APK, "size":1, "sha256":"0".repeat(63)}]}
        }});
        assert_eq!(parse_build_info_hashes(&build.to_string()), hashes);
        assert!(parse_build_info_hashes("not json").is_empty());
        assert!(digest(&format!("{MAC_HASH}0")).is_none());
        assert!(parse_sha256sums(&format!("{MAC_HASH}  {MAC}\n{WIN_HASH}  {MAC}"))[MAC].is_empty());
    }

    fn asset(name: &str) -> Asset {
        Asset {
            name: name.into(),
            size: 3,
            browser_download_url: format!("{RELEASES}/download/v0.2.0/{name}"),
        }
    }

    #[test]
    fn chooses_only_platform_compatible_packages_and_portable_names() {
        let intel = "paneferry-v0.2.0-macos-x86_64.zip";
        let assets = ["app.msi", "app-setup.exe", TAR, WIN, MAC, intel, DEB, APK].map(asset);
        for (os, arch, dpkg, name, kind) in [
            ("macos", "aarch64", false, MAC, Kind::Zip),
            ("macos", "x86_64", false, intel, Kind::Zip),
            ("windows", "x86_64", false, WIN, Kind::Exe),
            ("linux", "x86_64", true, DEB, Kind::Deb),
            ("linux", "x86_64", false, TAR, Kind::TarGz),
        ] {
            let (selected, actual) = select_asset(&assets, os, arch, dpkg).unwrap();
            assert_eq!((selected.name.as_str(), actual), (name, kind));
        }
        for (os, arch) in [
            ("android", "aarch64"),
            ("windows", "aarch64"),
            ("linux", "aarch64"),
            ("macos", "x86"),
        ] {
            assert!(select_asset(&assets, os, arch, true).is_none());
        }
        assert!(select_asset(&[asset(MAC)], "macos", "x86_64", false).is_none());
        assert_eq!(
            select_asset(&assets[..2], "windows", "x86_64", false)
                .unwrap()
                .1,
            Kind::Exe
        );
        assert_eq!(
            select_asset(&assets[..1], "windows", "x86_64", false)
                .unwrap()
                .1,
            Kind::Msi
        );
        assert_eq!(
            select_asset(&[asset(TAR)], "linux", "x86_64", true)
                .unwrap()
                .1,
            Kind::TarGz
        );
        for name in [
            "../evil.exe",
            "../evil-setup.exe",
            "a\\b-setup.exe",
            "a/b-setup.exe",
            "a..b-setup.exe",
            "x\0-setup.exe",
            "x\r-setup.exe",
            "x:ads.msi",
            "NUL.msi",
            "windows-arm64-setup.exe",
        ] {
            assert!(
                select_asset(&[asset(name)], "windows", "x86_64", false).is_none(),
                "{name:?}"
            );
        }
    }

    #[test]
    fn strict_url_authority_and_curl_arguments() {
        for url in [
            API,
            "https://github.com/rgsix/pane-ferry",
            "https://objects.githubusercontent.com/x",
            "https://release-assets.githubusercontent.com/x?x=123",
            "https://a.b.githubusercontent.com/x",
        ] {
            validate_https_url(url).unwrap();
        }
        for url in [
            "http://github.com/x",
            "file:///tmp/setup",
            "https://evil.com/",
            "https://evilgithubusercontent.com",
            "https://github.com.evil.com",
            "https://user:pass@github.com",
            "https://@github.com/a",
            "https://github.com:4444",
            "https://github.com/a b",
            "https://github.com/\nx",
            "https://github.com\\@evil.com",
            "https://127.0.0.1/",
        ] {
            assert!(validate_https_url(url).is_err(), "{url:?}");
            assert!(curl::command(url, Request::Api).is_err());
        }
        assert!(curl::command("http://127.0.0.1:8080/test", Request::Api).is_ok());
        assert!(curl::command("http://127.0.0.1:8080/test", Request::Package(1)).is_err());
        for request in [
            Request::Api,
            Request::Sums,
            Request::Build,
            Request::Package(123),
        ] {
            let cmd = curl::command(API, request).unwrap();
            let args = cmd
                .get_args()
                .map(|a| a.to_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(args[0], "--disable");
            for arg in [
                "--globoff",
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--tlsv1.2",
            ] {
                assert!(args.contains(&arg));
            }
            for pair in [
                ["--proto", "=https"],
                ["--proto-redir", "=https"],
                ["--max-redirs", "5"],
                ["--connect-timeout", "10"],
                [
                    "--max-time",
                    if matches!(request, Request::Package(_)) {
                        "600"
                    } else {
                        "30"
                    },
                ],
                ["--max-filesize", &request.limit().to_string()],
                ["-H", &format!("User-Agent: PaneFerry/{CURRENT}")],
                ["--", API],
            ] {
                assert!(args.windows(2).any(|a| a == pair));
            }
            assert_eq!(
                args.contains(&"Accept: application/vnd.github+json"),
                request == Request::Api
            );
        }
        assert_eq!(Request::Sums.limit(), 65536);
        assert_eq!(Request::Build.limit(), 262144);
    }

    const NAME: &str = "paneferry-v1.0.0-macos-arm64.zip";
    const DATA: &[u8] = b"verified installer";
    struct Fake {
        release: Value,
        sums: String,
        build: String,
        data: Vec<u8>,
        requests: Mutex<Vec<Request>>,
        stall: bool,
        error: bool,
    }

    impl Fake {
        fn new() -> Self {
            let hash = format!("{:x}", Sha256::digest(DATA));
            let files = [NAME, "SHA256SUMS", "BUILD-INFO.json"].map(|name| {
                json!({
                    "name": name, "size": DATA.len(),
                    "browser_download_url":format!("{RELEASES}/download/v1.0.0/{name}")
                })
            });
            Self {
                release: json!({"tag_name":"v1.0.0", "draft":false, "prerelease":false, "assets":files,
                    "name":"PaneFerry 1.0", "body":"notes", "html_url":"https://evil.com/"}),
                sums: format!("{hash}  {NAME}"),
                build: json!({"version":"1.0.0","builds":{"macos":{"packages":[{"name":NAME, "size":DATA.len(), "sha256":hash}]}}}).to_string(),
                data: DATA.to_vec(), requests: Mutex::default(), stall: false, error: false,
            }
        }

        async fn check(&self, service: &Service) -> UpdateInfo {
            service
                .check(self, "macos", "aarch64", false)
                .await
                .unwrap()
        }
    }

    impl Transport for Fake {
        async fn fetch(
            &self,
            url: &str,
            request: Request,
            output: &mut (impl AsyncWrite + Unpin + Send),
        ) -> Result<(), String> {
            self.requests.lock_recover().push(request);
            let bytes = match request {
                Request::Api => self.release.to_string().into_bytes(),
                Request::Sums => self.sums.as_bytes().to_vec(),
                Request::Build => self.build.as_bytes().to_vec(),
                Request::Package(size) => {
                    assert_eq!(url, format!("{RELEASES}/download/v1.0.0/{NAME}"));
                    assert_eq!(size, DATA.len() as u64);
                    self.data.clone()
                }
            };
            output.write_all(&bytes).await.unwrap();
            output.flush().await.unwrap();
            if matches!(request, Request::Package(_)) {
                if self.stall {
                    std::future::pending::<()>().await;
                }
                if self.error {
                    return Err("连接 GitHub 超时".into());
                }
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn stable_only_with_browser_fallback_and_bounded_metadata() {
        let service = Service::new(None);
        let mut fake = Fake::new();
        assert!(fake.requests.lock_recover().is_empty());
        assert_eq!(
            service.release_page().unwrap(),
            format!("{RELEASES}/latest")
        );
        for (tag, draft, prerelease) in [
            (CURRENT, false, false),
            ("v1.0.0", true, false),
            ("v1.0.0", false, true),
            ("v2.0.0-rc.1", false, false),
        ] {
            fake.release["tag_name"] = json!(tag);
            fake.release["draft"] = json!(draft);
            fake.release["prerelease"] = json!(prerelease);
            assert!(!fake.check(&service).await.update_available);
        }
        assert_eq!(*fake.requests.lock_recover(), [Request::Api; 4]);
        let mut fake = Fake::new();
        let intel = service
            .check(&fake, "macos", "x86_64", false)
            .await
            .unwrap();
        assert!(
            intel.update_available && !intel.can_download && intel.platform_hint.contains("Intel")
        );
        fake.sums = format!("{MAC_HASH}  {MAC}");
        assert!(fake.check(&service).await.can_download);
        assert_eq!(
            *fake.requests.lock_recover(),
            [Request::Api, Request::Api, Request::Sums, Request::Build]
        );
        fake.build = "{}".into();
        assert!(!fake.check(&service).await.can_download);
        assert!(service.prepare(&|_| {}).await.is_err());
        assert_eq!(
            service.release_page().unwrap(),
            format!("{RELEASES}/tag/v1.0.0")
        );
        fake.requests.lock_recover().clear();
        fake.release["assets"][1]["size"] = json!(65537);
        assert!(!fake.check(&service).await.can_download);
        fake.release["assets"][0]["size"] = json!(MAX_PACKAGE + 1);
        assert!(!fake.check(&service).await.can_download);
        assert_eq!(*fake.requests.lock_recover(), [Request::Api; 2]);
        fake.release["assets"][0]["browser_download_url"] = json!("https://evil.com/file");
        assert!(service
            .check(&fake, "macos", "aarch64", false)
            .await
            .is_err());
        assert!(service.prepare(&|_| {}).await.is_err());
    }

    #[tokio::test]
    async fn missing_sums_uses_build_info_or_keeps_only_the_release_link() {
        let service = Service::new(None);
        let mut fake = Fake::new();
        fake.release["assets"].as_array_mut().unwrap().remove(1);
        assert!(fake.check(&service).await.can_download);
        fake.release["assets"][1]["size"] = json!(262145);
        assert!(!fake.check(&service).await.can_download);
        fake.release["assets"].as_array_mut().unwrap().pop();
        assert!(!fake.check(&service).await.can_download);
        assert_eq!(
            *fake.requests.lock_recover(),
            [Request::Api, Request::Build, Request::Api, Request::Api]
        );
        assert!(service.prepare(&|_| {}).await.is_err());
        assert_eq!(
            service.release_page().unwrap(),
            format!("{RELEASES}/tag/v1.0.0")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn never_follow_cache_or_installer_symlinks() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let service = Service::new(Some(root.path().into()));
        let fake = Fake::new();
        fake.check(&service).await;
        let updates = root.path().join("updates");
        symlink(outside.path(), &updates).unwrap();
        assert!(service.prepare(&|_| {}).await.is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        fs::remove_file(updates).unwrap();
        let job = service.prepare(&|_| {}).await.unwrap().unwrap();
        let path = job.path.clone();
        service.run(job, &fake, |_| {}).await;
        let other = outside.path().join(NAME);
        fs::rename(&path, &other).unwrap();
        symlink(other, path).unwrap();
        assert!(service.open(|_, _, _| panic!("link opened")).await.is_err());
    }

    #[tokio::test]
    async fn verified_download_reuses_cache_and_rechecks_before_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::new(Some(dir.path().into()));
        let fake = Fake::new();
        assert!(service.prepare(&|_| {}).await.is_err());
        let info = fake.check(&service).await;
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(json["currentVersion"], CURRENT);
        assert_eq!(json["asset"]["kind"], "zip");
        assert_eq!(json["releaseNotes"], "notes");
        assert_eq!(json["canDownload"], true);
        assert_eq!(*fake.requests.lock_recover(), [Request::Api, Request::Sums]);
        let job = service.prepare(&|_| {}).await.unwrap().unwrap();
        assert_eq!(service.status().state, Phase::Downloading);
        assert!(service.prepare(&|_| {}).await.is_err());
        assert!(service
            .check(&fake, "macos", "aarch64", false)
            .await
            .is_err());
        let events = Mutex::new(Vec::new());
        service
            .run(job, &fake, |s| events.lock_recover().push(s.state))
            .await;
        assert!(events
            .lock_recover()
            .ends_with(&[Phase::Verifying, Phase::Ready]));
        let status = service.status();
        let path = status.verified_path.unwrap();
        assert_eq!(fs::read(&path).unwrap(), DATA);
        assert_eq!(status.downloaded_bytes, status.total_bytes);
        verify_file_sha256(&path, &status.sha256.unwrap().to_uppercase())
            .await
            .unwrap();
        assert!(service.prepare(&|_| {}).await.unwrap().is_none());
        assert_eq!(fake.requests.lock_recover().len(), 3);
        assert_eq!(
            service
                .open(|actual, kind, _| {
                    assert_eq!(actual, path);
                    assert_eq!(kind, Kind::Zip);
                    Ok("revealed".into())
                })
                .await
                .unwrap(),
            "revealed"
        );
        fs::write(&path, b"changed").unwrap();
        assert_eq!(
            service
                .open(|_, _, _| panic!("tampered file opened"))
                .await
                .unwrap_err(),
            MISMATCH
        );
        assert_eq!(service.status().state, Phase::Error);
        assert!(service.status().verified_path.is_none());
        let job = service.prepare(&|_| {}).await.unwrap().unwrap();
        service.run(job, &fake, |_| {}).await;
        assert_eq!(service.status().state, Phase::Ready);
        assert_eq!(fs::read(path).unwrap(), b"changed");
    }

    #[tokio::test]
    async fn mismatch_and_transfer_failure_never_leave_a_part_or_publish_a_file() {
        for error in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let service = Service::new(Some(dir.path().into()));
            let mut fake = Fake::new();
            fake.error = error;
            fake.data[0] ^= 1;
            fake.check(&service).await;
            let job = service.prepare(&|_| {}).await.unwrap().unwrap();
            let parent = job.path.parent().unwrap().to_path_buf();
            service.run(job, &fake, |_| {}).await;
            assert_eq!(service.status().state, Phase::Error);
            assert!(service.status().error.unwrap().contains(if error {
                "超时"
            } else {
                "SHA-256"
            }));
            assert_eq!(fs::read_dir(parent).unwrap().count(), 0);
            assert!(service
                .open(|_, _, _| panic!("bad file opened"))
                .await
                .is_err());
        }
    }

    #[tokio::test]
    async fn cancellation_stops_inflight_fetch_and_cleans_up_before_retry() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::new(Some(dir.path().into()));
        let mut fake = Fake::new();
        fake.stall = true;
        fake.data.truncate(3);
        fake.check(&service).await;
        let job = service.prepare(&|_| {}).await.unwrap().unwrap();
        let parent = job.path.parent().unwrap().to_path_buf();
        let progress = tokio::sync::Notify::new();
        let worker = service.run(job, &fake, |s| {
            if s.state == Phase::Downloading && s.downloaded_bytes == 3 {
                progress.notify_one();
            }
        });
        let cancel = async {
            tokio::time::timeout(Duration::from_secs(5), progress.notified())
                .await
                .unwrap();
            assert_eq!(service.cancel().await.state, Phase::Cancelled);
        };
        tokio::join!(worker, cancel);
        assert_eq!(fs::read_dir(parent).unwrap().count(), 0);
        assert_eq!(service.status().state, Phase::Cancelled);
        fake.stall = false;
        fake.data = DATA.to_vec();
        let retry = service.prepare(&|_| {}).await.unwrap().unwrap();
        service.run(retry, &fake, |_| {}).await;
        assert_eq!(service.status().state, Phase::Ready);
    }

    #[test]
    fn copyable_linux_commands_quote_paths_without_running_them() {
        for (kind, prefix) in [(Kind::Deb, "sudo apt install"), (Kind::TarGz, "tar -xzf")] {
            let mut status = DownloadStatus {
                kind: Some(kind),
                ..Default::default()
            };
            status.ready("/tmp/it's $(here)/test".into());
            assert_eq!(
                status.install_command.unwrap(),
                format!("{prefix} '/tmp/it'\\''s $(here)/test'")
            );
        }
    }
}
