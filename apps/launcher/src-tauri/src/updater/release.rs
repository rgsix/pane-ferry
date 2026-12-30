//! GitHub release policy. No browser-provided URL, path or digest is used.
use super::curl::{Request, Transport};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(super) const CURRENT: &str = env!("CARGO_PKG_VERSION");
pub(super) const API: &str = "https://api.github.com/repos/rgsix/pane-ferry/releases/latest";
pub(super) const RELEASES: &str = "https://github.com/rgsix/pane-ferry/releases";
pub(super) const MAX_PACKAGE: u64 = 256 * 1024 * 1024;
pub(super) const INVALID_URL: &str = "更新地址不属于受信任的 GitHub 主机。";

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Identifier<'a> {
    Number(u64),
    Text(&'a str),
}

// Variant order gives numeric identifiers lower precedence than text, and
// every prerelease lower precedence than the corresponding stable version.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Channel<'a> {
    Prerelease(Vec<Identifier<'a>>),
    Stable,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct SemVer<'a>([u64; 3], Channel<'a>);

impl<'a> SemVer<'a> {
    pub(super) fn parse(version: &'a str) -> Option<Self> {
        fn number(s: &str) -> Option<u64> {
            if !s.bytes().all(|c| c.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
                return None;
            }
            s.parse().ok()
        }
        let (core, channel) = match version.split_once('-') {
            None => (version, Channel::Stable),
            Some((core, pre)) => {
                let mut ids = Vec::new();
                for s in pre.split('.') {
                    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
                        return None;
                    }
                    ids.push(if s.bytes().all(|c| c.is_ascii_digit()) {
                        Identifier::Number(number(s)?)
                    } else {
                        Identifier::Text(s)
                    });
                }
                (core, Channel::Prerelease(ids))
            }
        };
        let mut parts = core.split('.');
        let numbers = [
            number(parts.next()?)?,
            number(parts.next()?)?,
            number(parts.next()?)?,
        ];
        parts.next().is_none().then_some(Self(numbers, channel))
    }
}

pub(super) fn validate_https_url(url: &str) -> Result<(), String> {
    let rest = url.strip_prefix("https://").ok_or(INVALID_URL)?;
    let authority = rest.split(['/', '?', '#']).next().ok_or(INVALID_URL)?;
    let parsed = tauri::Url::parse(url).map_err(|_| INVALID_URL)?;
    let host = parsed.host_str().ok_or(INVALID_URL)?;
    if url.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\')
        || !authority
            .strip_suffix(":443")
            .unwrap_or(authority)
            .eq_ignore_ascii_case(host)
        || host.split('.').any(|label| {
            label.is_empty()
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || !(matches!(host, "api.github.com" | "github.com")
            || host.ends_with(".githubusercontent.com"))
    {
        return Err(INVALID_URL.into());
    }
    Ok(())
}

fn safe_filename(name: &str) -> bool {
    // Restrict to portable release names. This also rules out NTFS streams,
    // control characters, path separators and shell metacharacters.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    name.len() <= 200
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
        && !name.contains("..")
        && !name.ends_with('.')
        && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4
            && stem.ends_with(|c: char| c.is_ascii_digit())
            && (stem.starts_with("COM") || stem.starts_with("LPT")))
}

pub(super) fn digest(hex: &str) -> Option<String> {
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| hex.to_ascii_lowercase())
}

type Hashes = BTreeMap<String, String>;
fn record(hashes: &mut Hashes, name: &str, hex: &str) {
    if let Some(hash) = digest(hex).filter(|_| safe_filename(name)) {
        // An ambiguous manifest must never select a digest by line order.
        hashes
            .entry(name.into())
            .and_modify(|old| {
                if old != &hash {
                    old.clear();
                }
            })
            .or_insert(hash);
    }
}

pub(super) fn parse_sha256sums(text: &str) -> Hashes {
    let mut hashes = Hashes::new();
    for line in text.lines() {
        if let Some((hex, name)) = line.split_once("  ").or_else(|| line.split_once(" *")) {
            record(&mut hashes, name, hex);
        }
    }
    hashes
}

pub(super) fn parse_build_info_hashes(json: &str) -> Hashes {
    let mut hashes = Hashes::new();
    if let Ok(info) = serde_json::from_str::<serde_json::Value>(json) {
        if let Some(builds) = info["builds"].as_object() {
            for build in builds.values() {
                for package in build["packages"].as_array().into_iter().flatten() {
                    if let (Some(name), Some(hex)) =
                        (package["name"].as_str(), package["sha256"].as_str())
                    {
                        record(&mut hashes, name, hex);
                    }
                }
            }
        }
    }
    hashes
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    name: Option<String>,
    body: Option<String>,
    published_at: Option<String>,
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Asset {
    pub name: String,
    pub size: u64,
    pub browser_download_url: String,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Zip,
    Exe,
    Msi,
    Deb,
    #[serde(rename = "tar.gz")]
    TarGz,
}

pub(super) fn select_asset<'a>(
    assets: &'a [Asset],
    os: &str,
    arch: &str,
    has_dpkg: bool,
) -> Option<(&'a Asset, Kind)> {
    let find = |suffix: &str| {
        assets
            .iter()
            .find(|a| safe_filename(&a.name) && a.name.ends_with(suffix))
    };
    match (os, arch) {
        ("macos", "aarch64" | "x86_64") => {
            let target = if arch == "aarch64" {
                "macos-arm64"
            } else {
                "macos-x86_64"
            };
            assets
                .iter()
                .find(|a| {
                    safe_filename(&a.name) && a.name.contains(target) && a.name.ends_with(".zip")
                })
                .map(|a| (a, Kind::Zip))
        }
        ("windows", "x86_64") => {
            let fallback = |suffix: &str| {
                assets.iter().find(|a| {
                    safe_filename(&a.name)
                        && a.name.ends_with(suffix)
                        && !["arm64", "aarch64", "i686", "i386", "x86-", "x86."]
                            .iter()
                            .any(|arch| a.name.to_ascii_lowercase().contains(arch))
                })
            };
            find("windows-x86_64-setup.exe")
                .or_else(|| fallback("-setup.exe"))
                .map(|a| (a, Kind::Exe))
                .or_else(|| fallback(".msi").map(|a| (a, Kind::Msi)))
        }
        ("linux", "x86_64") => {
            if has_dpkg {
                if let Some(a) = find("_amd64.deb") {
                    return Some((a, Kind::Deb));
                }
            }
            find("linux-x86_64.tar.gz").map(|a| (a, Kind::TarGz))
        }
        _ => None,
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Package {
    pub name: String,
    pub size: u64,
    pub sha256: Option<String>,
    pub download_url: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub(super) current_version: &'static str,
    pub(super) latest_version: String,
    pub(super) update_available: bool,
    release_name: String,
    release_notes: String,
    pub(super) release_url: String,
    published_at: Option<String>,
    pub(super) asset: Option<Package>,
    pub(super) can_download: bool,
    pub(super) platform_hint: String,
}

pub(super) const MAC_HINT: &str = "解压后，将「窗渡 PaneFerry.app」拖入「应用程序」。签名身份变化时，macOS 可能需要重新授予屏幕录制和辅助功能权限（TCC）。";

async fn metadata(client: &impl Transport, url: &str, request: Request) -> Result<String, String> {
    let mut data = Vec::new();
    client.fetch(url, request, &mut data).await?;
    String::from_utf8(data).map_err(|_| "发布信息编码无效。".into())
}

async fn expected_hash(
    client: &impl Transport,
    assets: &[Asset],
    name: &str,
) -> Result<Option<String>, String> {
    for (file, request) in [
        ("SHA256SUMS", Request::Sums),
        ("BUILD-INFO.json", Request::Build),
    ] {
        let Some(manifest) = assets.iter().find(|a| a.name == file) else {
            continue;
        };
        if manifest.size > request.limit() {
            return Ok(None);
        }
        validate_https_url(&manifest.browser_download_url)?;
        let text = metadata(client, &manifest.browser_download_url, request).await?;
        let mut hashes = if matches!(request, Request::Sums) {
            parse_sha256sums(&text)
        } else {
            parse_build_info_hashes(&text)
        };
        if let Some(hash) = hashes.remove(name) {
            return Ok(digest(&hash));
        }
    }
    Ok(None)
}

pub(super) async fn check(
    client: &impl Transport,
    os: &str,
    arch: &str,
    has_dpkg: bool,
) -> Result<UpdateInfo, String> {
    #[cfg(test)]
    let override_url = std::env::var("PANEFERRY_UPDATE_API_URL").ok();
    #[cfg(test)]
    let endpoint = override_url.as_deref().unwrap_or(API);
    #[cfg(not(test))]
    let endpoint = API;
    let json = metadata(client, endpoint, Request::Api).await?;
    let release: Release = serde_json::from_str(&json).map_err(|_| "无法解析 GitHub 发布信息。")?;
    let tag = &release.tag_name;
    let version = tag.strip_prefix('v').unwrap_or(tag);
    let mut info = UpdateInfo {
        current_version: CURRENT,
        latest_version: CURRENT.into(),
        update_available: false,
        release_name: String::new(),
        release_notes: String::new(),
        release_url: format!("{RELEASES}/latest"),
        published_at: None,
        asset: None,
        can_download: false,
        platform_hint: String::new(),
    };
    if release.draft || release.prerelease {
        return Ok(info);
    }
    let latest = SemVer::parse(version).ok_or("发布版本号格式无效。")?;
    if latest.1 != Channel::Stable {
        return Ok(info);
    }
    info.latest_version = version.into();
    info.release_name = release.name.unwrap_or_else(|| tag.clone());
    info.release_notes = release.body.unwrap_or_default();
    info.published_at = release.published_at;
    // Reconstruct the page from the strict tag, never trust html_url from JSON.
    info.release_url = format!("{RELEASES}/tag/{tag}");
    info.update_available = latest > SemVer::parse(CURRENT).ok_or("当前版本号格式无效。")?;
    if !info.update_available {
        return Ok(info);
    }
    let Some((asset, kind)) = select_asset(&release.assets, os, arch, has_dpkg) else {
        info.platform_hint = if (os, arch) == ("macos", "x86_64") {
            "此版本没有适用于 Intel Mac 的安装包，请查看发布页。".into()
        } else {
            format!("此版本没有适用于 {os}（{arch}）的安装包，请查看发布页。")
        };
        return Ok(info);
    };
    validate_https_url(&asset.browser_download_url)?;
    let valid_size = (1..=MAX_PACKAGE).contains(&asset.size);
    let sha256 = if valid_size {
        expected_hash(client, &release.assets, &asset.name).await?
    } else {
        None
    };
    info.can_download = sha256.is_some();
    info.platform_hint = match kind {
        _ if !valid_size => "安装包大小无效或超过 256 MiB，请查看发布页。".into(),
        _ if !info.can_download => "发布页未提供此安装包的有效 SHA-256，无法在应用内下载。".into(),
        Kind::Zip => MAC_HINT.into(),
        Kind::Exe | Kind::Msi => "校验通过后，可手动启动 Windows 安装程序。".into(),
        Kind::Deb => match select_asset(&release.assets, os, arch, false) {
            Some((archive, _)) => format!(
                "已选择 Debian 软件包。此前用脚本安装的设备请从发布页下载 {}，避免混装。",
                archive.name
            ),
            None => "请在终端中运行安装命令。".into(),
        },
        Kind::TarGz => "请在终端中解压，并按发布说明安装。".into(),
    };
    info.asset = Some(Package {
        name: asset.name.clone(),
        size: asset.size,
        sha256,
        download_url: asset.browser_download_url.clone(),
        kind,
    });
    Ok(info)
}
