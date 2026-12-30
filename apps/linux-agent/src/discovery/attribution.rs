//! Catalog metadata only. A match never changes the OS identity used for attachment.
use super::{is_receiver, DesktopApp};
use crate::{process_identity, process_with_parent, ProcessIdentity};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

pub(crate) fn attribute_windows<W>(
    apps: &[DesktopApp],
    windows: impl IntoIterator<Item = W>,
    info: impl Fn(&W) -> (u32, &str),
) -> Vec<(W, ProcessIdentity, Option<&DesktopApp>)> {
    let pinned = windows.into_iter().filter_map(|window| {
        let identity = process_identity(info(&window).0).ok()?;
        (!is_receiver(&identity)).then_some((window, identity))
    });
    match_windows(
        apps,
        pinned,
        |w| info(w).1,
        |pid| process_with_parent(pid).ok(),
    )
}

fn match_windows<W>(
    apps: &[DesktopApp],
    windows: impl IntoIterator<Item = (W, ProcessIdentity)>,
    class: impl Fn(&W) -> &str,
    read: impl Fn(u32) -> Option<(ProcessIdentity, u32)>,
) -> Vec<(W, ProcessIdentity, Option<&DesktopApp>)> {
    // Resolve catalog symlinks once per inventory, never once per window or ancestor.
    let mut resolved = HashMap::new();
    for app in apps {
        if Path::new(&app.executable).is_absolute() {
            if let Ok(path) = fs::canonicalize(&app.executable) {
                resolved.entry(path).or_insert(app);
            }
        }
    }
    let by_executable = |path: &Path| {
        resolved.get(path).copied().or_else(|| {
            let name = path.file_name()?;
            apps.iter()
                .find(|app| Path::new(&app.executable).file_name() == Some(name))
        })
    };

    // Enumeration order is arbitrary. Only direct, unambiguous matches can
    // identify an ancestor. Never propagate a guess through another helper.
    let mut direct = HashMap::new();
    let mut result = Vec::new();
    for (window, identity) in windows {
        let id = class(&window);
        let app = apps
            .iter()
            .find(|app| {
                !id.is_empty()
                    && (app.desktop_id.eq_ignore_ascii_case(id)
                        || app
                            .desktop_id
                            .trim_end_matches(".desktop")
                            .eq_ignore_ascii_case(id)
                        || app.startup_class.eq_ignore_ascii_case(id))
            })
            .or_else(|| by_executable(&identity.executable));
        if let Some(app) = app {
            direct
                .entry(identity.clone())
                .and_modify(|known: &mut Option<&DesktopApp>| {
                    if known.is_some_and(|other| other.id != app.id) {
                        *known = None;
                    }
                })
                .or_insert(Some(app));
        }
        result.push((window, identity, app));
    }

    let lookup = |parent: &ProcessIdentity| {
        direct
            .get(parent)
            .copied()
            .unwrap_or_else(|| by_executable(&parent.executable))
    };
    for (window, identity, app) in &mut result {
        if app.is_none() && !apps.is_empty() {
            *app = ancestor_app(identity, class(window), &read, lookup);
        }
    }
    result
}

fn ancestor_app<'a>(
    child: &ProcessIdentity,
    class: &str,
    read: impl Fn(u32) -> Option<(ProcessIdentity, u32)>,
    lookup: impl Fn(&ProcessIdentity) -> Option<&'a DesktopApp>,
) -> Option<&'a DesktopApp> {
    let mut current = child.clone();
    let mut seen = HashSet::from([child.pid]);
    for _ in 0..32 {
        let (actual, parent) = read(current.pid)?;
        if actual != current || parent <= 1 || !seen.insert(parent) {
            return None;
        }
        let (ancestor, _) = read(parent)?;
        if ancestor.started > current.started {
            return None;
        }
        if let Some(app) = lookup(&ancestor) {
            // Shells, IDEs and launchers are also ancestors. Require evidence
            // linking the original child to this particular application.
            if (child.executable == ancestor.executable
                || same_install(&child.executable, &ancestor.executable)
                || class_token(class, app))
                && read(parent)?.0 == ancestor
            {
                return Some(app);
            }
        }
        current = ancestor;
    }
    None
}

fn same_install(child: &Path, ancestor: &Path) -> bool {
    let (Some(child), Some(ancestor)) = (child.parent(), ancestor.parent()) else {
        return false;
    };
    // Require two shared directory components below a private install root.
    // In particular /usr/bin, /usr/local/bin, ~/.local/bin and /tmp never qualify.
    let home = std::env::home_dir();
    let mut roots = ["/opt", "/snap", "/app", "/usr/lib", "/usr/share"]
        .into_iter()
        .map(Path::new)
        .chain(
            home.as_deref()
                .filter(|p| p.is_absolute() && p.parent().is_some()),
        );
    roots.any(|root| {
        let (Ok(a), Ok(b)) = (child.strip_prefix(root), ancestor.strip_prefix(root)) else {
            return false;
        };
        if a.starts_with(".local/bin") || a.starts_with("bin") {
            return false;
        }
        let depth = if a.starts_with(".local") { 3 } else { 2 };
        a.components()
            .zip(b.components())
            .take_while(|(a, b)| a == b)
            .count()
            >= depth
    })
}

fn class_token(class: &str, app: &DesktopApp) -> bool {
    let class = class.trim_end_matches(".desktop").to_ascii_lowercase();
    if class.chars().count() < 3
        || matches!(
            class.as_str(),
            "python"
                | "python3"
                | "java"
                | "electron"
                | "app"
                | "window"
                | "main"
                | "helper"
                | "gtk"
                | "com"
                | "org"
                | "net"
                | "gnome"
                | "desktop"
        )
    {
        return false;
    }
    [
        app.desktop_id.trim_end_matches(".desktop"),
        &app.startup_class,
    ]
    .into_iter()
    .flat_map(|s| s.split(['-', '.', '_']))
    .any(|token| token.eq_ignore_ascii_case(&class))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::{symlink, MetadataExt};

    fn app(desktop: &str, executable: &str) -> DesktopApp {
        serde_json::from_value(json!({
            "id": format!("desktop-{desktop}"), "desktop_id": desktop, "name": "飞书",
            "description": "", "startup_class": "", "executable": executable,
            "icon_png": "fixture-icon", "argv": []
        }))
        .unwrap()
    }
    fn process(pid: u32, path: &str) -> ProcessIdentity {
        ProcessIdentity {
            pid,
            started: u64::from(pid),
            executable: path.into(),
        }
    }

    #[test]
    fn feishu_preview_before_its_main_window_inherits_catalog_metadata_through_a_helper() {
        let apps = [app(
            "bytedance-feishu.desktop",
            "/usr/bin/bytedance-feishu-stable",
        )];
        let main = process(10, "/opt/bytedance/feishu/feishu");
        let helper = process(11, "/usr/bin/zygote");
        for (class, path) in [
            ("feishu", "/opt/bytedance/feishu/feishu"),
            ("", "/opt/bytedance/feishu/helpers/preview"),
            ("FeiShu", "/tmp/standalone-viewer"),
        ] {
            let preview = process(12, path);
            let windows = [(class, preview.clone()), ("bytedance-feishu", main.clone())];
            let matched = match_windows(
                &apps,
                windows,
                |id| id,
                |pid| match pid {
                    12 => Some((preview.clone(), 11)),
                    11 => Some((helper.clone(), 10)),
                    10 => Some((main.clone(), 1)),
                    _ => None,
                },
            );
            let (_, identity, catalog) = &matched[0];
            assert_eq!(identity, &preview);
            let catalog = catalog.unwrap();
            assert_eq!(catalog.desktop_id, "bytedance-feishu.desktop");
            assert_eq!(catalog.name, "飞书");
            assert_eq!(catalog.icon_png.as_deref(), Some("fixture-icon"));
            assert_eq!(
                super::super::application_key(Some(&catalog.id), &identity.executable),
                apps[0].id
            );
        }
    }

    #[test]
    fn executable_only_parent_can_match_but_direct_window_identity_wins() {
        let mut editor = app("org.example.Editor.desktop", "/usr/bin/editor");
        editor.startup_class = "Vendor_Image-Viewer".into();
        let apps = [editor, app("photo.desktop", "/usr/bin/photos")];
        let viewer = process(12, "/tmp/picture");
        let windows = [
            "image",
            "org.example.Editor.desktop",
            "vendor_image-viewer",
            "photo",
        ]
        .map(|class| (class, viewer.clone()));
        let matched = match_windows(
            &apps,
            windows,
            |id| id,
            |pid| match pid {
                12 => Some((viewer.clone(), 10)),
                10 => Some((process(10, "/usr/bin/editor"), 1)),
                _ => None,
            },
        );
        for (_, _, found) in &matched[..3] {
            assert_eq!(found.unwrap().id, apps[0].id);
        }
        assert_eq!(matched[3].2.unwrap().id, apps[1].id);
    }

    #[test]
    fn symlinked_desktop_command_matches_the_resolved_executable_without_ancestry() {
        let link = std::env::temp_dir().join(crate::random_id().unwrap());
        let exe = fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        symlink(&exe, &link).unwrap();
        let apps = [app("editor.desktop", link.to_str().unwrap())];
        let identity = ProcessIdentity {
            pid: 42,
            started: 10,
            executable: exe,
        };
        let result = match_windows(
            &apps,
            [("", identity)],
            |id| id,
            |_| panic!("unexpected ancestor lookup"),
        );
        fs::remove_file(link).unwrap();
        assert_eq!(result[0].2.unwrap().id, apps[0].id);
    }

    #[test]
    fn shells_launchers_and_ides_do_not_claim_arbitrary_gui_children() {
        for (id, executable) in [
            ("org.gnome.Terminal.desktop", "/usr/bin/gnome-terminal"),
            ("utools.desktop", "/opt/vendor/utools/utools"),
            ("t3-code.desktop", "/usr/local/bin/t3"),
            ("shell.desktop", "/bin/sh"),
        ] {
            let apps = [app(id, executable)];
            for path in [
                "/tmp/mytool",
                "/usr/bin/python3",
                "/usr/local/bin/gui",
                "/bin/gui",
                "/opt/vendor/other/gui",
            ] {
                let child = process(12, path);
                let matched = match_windows(
                    &apps,
                    [("mytool", child.clone())],
                    |id| id,
                    |pid| match pid {
                        12 => Some((child.clone(), 10)),
                        10 => Some((process(10, executable), 1)),
                        _ => None,
                    },
                );
                assert!(matched[0].2.is_none(), "{id} -> {path}");
            }
        }
        let generic = app("org.python.python3-java_electron.app.window.xy.desktop", "");
        for class in [
            "", "python", "python3", "java", "electron", "App", "window", "xy", "lect", "org",
        ] {
            assert!(!class_token(class, &generic), "{class}");
        }
    }

    #[test]
    fn live_same_user_chain_rejects_foreign_uid_newer_parent_reuse_and_cycles() {
        let dir = std::env::temp_dir().join(crate::random_id().unwrap());
        fs::create_dir(&dir).unwrap();
        let uid = fs::metadata(&dir).unwrap().uid();
        for (pid, parent) in [(12, 10), (10, 1)] {
            let root = dir.join(pid.to_string());
            fs::create_dir(&root).unwrap();
            fs::write(
                root.join("stat"),
                format!("{pid} (test) S {parent} {}{pid}", "0 ".repeat(17)),
            )
            .unwrap();
            symlink("/tmp/renderer", root.join("exe")).unwrap();
        }
        let child = crate::read_process(&dir, 12, uid).unwrap().0;
        let desktop = app("renderer.desktop", "/usr/bin/other");
        let lookup = |_: &ProcessIdentity| Some(&desktop);
        let read = |pid| crate::read_process(&dir, pid, uid).ok();
        assert!(ancestor_app(&child, "", read, lookup).is_some());
        let foreign =
            |pid| crate::read_process(&dir, pid, if pid == 10 { uid ^ 1 } else { uid }).ok();
        assert!(ancestor_app(&child, "", foreign, lookup).is_none());
        let inverted = |pid| {
            let (mut actual, parent) = read(pid)?;
            if pid == 10 {
                actual.started = child.started + 1;
            }
            Some((actual, parent))
        };
        assert!(ancestor_app(&child, "", inverted, lookup).is_none());
        let mut stale = child.clone();
        stale.started -= 1;
        assert!(ancestor_app(&stale, "", read, lookup).is_none());
        assert!(ancestor_app(&child, "", |_| Some((child.clone(), 12)), lookup).is_none());
        fs::remove_dir_all(dir).unwrap();
    }
}
