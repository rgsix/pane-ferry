//! Current interactive desktop and locally discovered applications. No service desktop or elevation.
use anyhow::Result;
use serde::{Deserialize, Serialize};

pub mod color;
pub mod extension;
#[cfg(any(windows, test))]
mod icon;
pub mod input;
pub mod metrics;
mod placement;
pub use placement::{MoveMode, Placement, Rect};
#[cfg(windows)]
mod native;
#[cfg(all(test, not(windows)))]
mod native {
    mod blend;
    mod composition;
    mod parsec_vdd;
}
#[cfg(any(windows, test))]
mod pixels;
#[cfg(windows)]
pub use native::PublishingDesktop;
#[cfg(windows)]
pub use native::{CaptureRuntime, Desktop};

pub type FrameTask =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<VideoFrame>>> + Send>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Application {
    pub id: String,
    pub name: String,
    pub description: String,
    pub icon_png: Option<String>,
    pub unavailable_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// Explicit full-monitor authorization; never inferred from a window ID.
    pub monitor: Option<String>,
    pub id: String,
    pub handle: usize,
    pub pid: u32,
    pub started: u64,
    pub generation: usize,
    pub name: String,
    /// Preference identity only; never used to authorize a window attachment.
    pub application_key: String,
    pub auto_connectable: bool,
    /// Optional catalog artwork, never part of capture or authorization.
    pub icon_png: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Monitor {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

#[cfg(any(windows, test))]
fn application_key(executable: &str) -> String {
    use sha2::{Digest, Sha256};
    let path = executable.replace('/', "\\").to_lowercase();
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    format!("exe-{:x}", Sha256::digest(path.as_bytes()))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Geometry {
    #[serde(default)]
    pub content_revision: u64,
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub visible: bool,
    #[serde(default)]
    pub minimized: bool,
    #[serde(default)]
    pub focused: bool,
}

pub struct VideoFrame {
    pub content_revision: u64,
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub stream_id: u64,
    pub key_frame: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    Pointer {
        x: i32,
        y: i32,
        button: u8,
        pressed: bool,
    },
    Key {
        virtual_key: u16,
        pressed: bool,
    },
    Text(String),
    Focus,
    Resize {
        width: u32,
        height: u32,
    },
    Close,
}

/// Each instance stays on its creating thread. Capture implementations may own
/// additional workers and expose owned frame tasks without moving COM objects.
pub trait WindowSystem {
    fn dynamic_virtual_display_available(&mut self) -> bool {
        false
    }
    /// Create a new, dedicated output. Dropping the returned lease removes it.
    fn plug_virtual_display(
        &mut self,
        _requested: Option<extension::Mode>,
        _excluded_ids: &std::collections::HashSet<String>,
    ) -> Result<extension::Display> {
        anyhow::bail!("display_extension_unavailable")
    }
    fn outputs(&mut self) -> Result<Vec<extension::Output>> {
        Ok(vec![])
    }
    fn check_output(&mut self, output: &extension::Output) -> Result<()> {
        let outputs = self.outputs()?;
        anyhow::ensure!(
            extension::select(&outputs, |d| d == output).is_some(),
            "display_extension_unavailable"
        );
        Ok(())
    }
    fn activate_extension(
        &mut self,
        output: &extension::Output,
        _mode: extension::Mode,
    ) -> Result<extension::Display> {
        self.check_output(output)?;
        Ok(extension::Display::new(output.clone(), None))
    }
    /// Independent of window/capture input state so management can revoke immediately.
    fn extension_pointer(&mut self, _output: &extension::Output, _input: Input) -> Result<()> {
        anyhow::bail!("input_unsupported")
    }
    fn monitors(&mut self) -> Result<Vec<Monitor>> {
        Ok(Vec::new())
    }
    fn monitor_target(&mut self, _id: &str) -> Result<Target> {
        anyhow::bail!("desktop_monitor_unavailable")
    }
    fn applications(&mut self) -> Result<Vec<Application>> {
        Ok(Vec::new())
    }
    /// Recheck the live catalog without requiring artwork to be available.
    fn application_approved(&mut self, id: &str) -> Result<bool> {
        Ok(self
            .applications()?
            .iter()
            .any(|a| a.id == id && a.unavailable_reason.is_none()))
    }
    /// Resolve the local catalog again; false polls/reuses without launching a
    /// second process after an interrupted request with the same request ID.
    fn launch_application(&mut self, _id: &str, _start: bool) -> Result<Target> {
        anyhow::bail!("app_not_approved")
    }
    /// Ask the shell to show a new application without foreground activation.
    fn launch_isolated_application(&mut self, _id: &str, _start: bool) -> Result<Target> {
        anyhow::bail!("launch_mode_unavailable")
    }
    fn windows(&mut self) -> Result<Vec<Target>>;
    /// Enumerate the same approved targets without resolving artwork.
    fn window_metadata(&mut self) -> Result<Vec<Target>> {
        let mut targets = self.windows()?;
        for target in &mut targets {
            target.icon_png = None;
        }
        Ok(targets)
    }
    fn geometry(&mut self, target: &Target) -> Result<Geometry>;
    /// Only an authorized desktop attachment may restore into the foreground.
    fn restore_for_attach(&mut self, _target: &Target) -> Result<()> {
        anyhow::bail!("window_unavailable")
    }
    /// Both methods must revalidate the local window and its process, even
    /// during crash recovery without an attached capture worker.
    fn placement(&mut self, _target: &Target) -> Result<Placement> {
        anyhow::bail!("input_unsupported")
    }
    fn place(&mut self, _target: &Target, _rect: Rect) -> Result<()> {
        anyhow::bail!("input_unsupported")
    }
    /// Cross-monitor moves are reserved for a server-selected isolation or recovery output.
    fn move_to(
        &mut self,
        target: &Target,
        output: &extension::Output,
        rect: Rect,
        mode: MoveMode,
    ) -> Result<()> {
        anyhow::ensure!(mode == MoveMode::MoveOnly, "input_unsupported");
        self.place(target, rect.bounded(output.work))
    }
    fn isolated_input(&mut self, _target: &Target, _input: Input, _activate: bool) -> Result<()> {
        anyhow::bail!("input_unsupported")
    }
    fn yield_if_unfocused(&mut self) {}
    fn attach(&mut self, target: &Target, fps: u32) -> Result<()>;
    fn set_video_color(&mut self, mode: color::ColorMode) -> Result<()> {
        anyhow::ensure!(
            mode == color::ColorMode::Compatible,
            "color_mode_unavailable"
        );
        Ok(())
    }
    fn set_video_fps(&mut self, _fps: u32) -> Result<()> {
        Ok(())
    }
    fn set_video_quality(&mut self, _per_mille: u32) -> Result<()> {
        Ok(())
    }
    fn keyframe(&mut self, target: &Target) -> Result<()>;
    fn frame(&mut self, target: &Target) -> Result<Option<VideoFrame>>;
    /// An owned task allows control input to run while the capture thread works.
    /// Backends without a worker retain the synchronous implementation.
    fn begin_frame(&mut self, target: &Target) -> Result<FrameTask> {
        let result = self.frame(target);
        Ok(Box::pin(async move { result }))
    }
    fn input(&mut self, target: &Target, input: Input) -> Result<()>;
    fn detach(&mut self);
}

#[cfg(test)]
mod application_tests {
    use super::application_key;

    #[test]
    fn preferences_follow_the_executable_not_its_spelling_or_basename() {
        let key = application_key(r"C:\Apps\Editor.exe");
        assert_eq!(key, application_key("c:/apps/editor.exe"));
        assert_eq!(key, application_key(r"\\?\C:\Apps\Editor.exe"));
        assert_ne!(key, application_key(r"D:\Other\Editor.exe"));
        assert_eq!(key.len(), 68);
        assert!(key.starts_with("exe-"));
    }
}
