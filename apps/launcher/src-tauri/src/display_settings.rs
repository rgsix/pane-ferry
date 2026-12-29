//! Shared by manual launches, resumed sessions and automatic takeover.
use crate::{
    runtime::{blocking, MutexExt},
    settings,
};
use paneferry_protocol::ColorMode;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Mutex};
use tauri::Manager;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PictureMode {
    #[default]
    Adapt,
    Source,
}
impl PictureMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Adapt => "adapt",
            Self::Source => "source",
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(try_from = "ColorMode", into = "ColorMode")]
pub enum VideoColor {
    #[default]
    Compatible,
    Full,
}
// The launcher stores a two-way preference. Newer atlas layouts are
// negotiated by the native receiver, never selected through this command.
impl TryFrom<ColorMode> for VideoColor {
    type Error = &'static str;
    fn try_from(mode: ColorMode) -> Result<Self, Self::Error> {
        match mode {
            ColorMode::Compatible => Ok(Self::Compatible),
            ColorMode::Full => Ok(Self::Full),
            ColorMode::FullAligned | ColorMode::FullLuma => Err("不支持的色彩设置。"),
        }
    }
}
impl From<VideoColor> for ColorMode {
    fn from(mode: VideoColor) -> Self {
        match mode {
            VideoColor::Compatible => Self::Compatible,
            VideoColor::Full => Self::Full,
        }
    }
}
impl VideoColor {
    #[cfg(not(windows))]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compatible => "420",
            Self::Full => "444-atlas-v1",
        }
    }
}
pub struct Service {
    path: PathBuf,
    writes: Mutex<()>,
    mode: Mutex<PictureMode>,
    color: Mutex<VideoColor>,
}
impl Service {
    pub fn open(path: PathBuf) -> Self {
        Self {
            mode: Mutex::new(settings::load(&path)),
            color: Mutex::new(settings::load(
                &path.with_file_name("display-video-color.json"),
            )),
            writes: Mutex::new(()),
            path,
        }
    }
    pub fn mode(&self) -> PictureMode {
        *self.mode.lock_recover()
    }
    pub fn color(&self) -> VideoColor {
        *self.color.lock_recover()
    }
    fn set_color(&self, mode: VideoColor) -> Result<(), String> {
        let _write = self.writes.lock_recover();
        settings::save(&self.path.with_file_name("display-video-color.json"), &mode)
            .map_err(|_| "色彩设置保存失败，请重试。")?;
        *self.color.lock_recover() = mode;
        Ok(())
    }
    fn set(&self, mode: PictureMode) -> Result<(), String> {
        let _write = self.writes.lock_recover();
        settings::save(&self.path, &mode).map_err(|_| "画面尺寸设置保存失败，请重试。")?;
        *self.mode.lock_recover() = mode;
        Ok(())
    }
}
#[tauri::command]
pub fn picture_mode(app: tauri::AppHandle) -> PictureMode {
    app.state::<Service>().mode()
}
#[tauri::command]
pub async fn set_picture_mode(app: tauri::AppHandle, mode: PictureMode) -> Result<(), String> {
    blocking(move || app.state::<Service>().set(mode)).await
}

#[tauri::command]
pub fn video_color(app: tauri::AppHandle) -> VideoColor {
    app.state::<Service>().color()
}
#[tauri::command]
pub async fn set_video_color(app: tauri::AppHandle, mode: VideoColor) -> Result<(), String> {
    blocking(move || app.state::<Service>().set_color(mode)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn launcher_colors_are_a_stable_subset_of_the_wire_protocol() {
        for (preference, wire) in [
            (VideoColor::Compatible, "420"),
            (VideoColor::Full, "444-atlas-v1"),
        ] {
            let value = serde_json::to_value(preference).unwrap();
            assert_eq!(value, wire);
            assert_eq!(
                serde_json::from_value::<ColorMode>(value.clone()).unwrap(),
                ColorMode::from(preference)
            );
            assert_eq!(
                serde_json::from_value::<VideoColor>(value).unwrap(),
                preference
            );
            #[cfg(not(windows))]
            assert_eq!(preference.as_str(), wire);
        }
        for wire in ["444-atlas-v2", "444-atlas-v3", "unsupported"] {
            assert!(serde_json::from_value::<VideoColor>(serde_json::json!(wire)).is_err());
        }
    }
    #[test]
    fn color_save_failure_preserves_current_preference() {
        let dir = tempfile::tempdir().unwrap();
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
        let service = Service::open(dir.path().join("display.json"));
        std::fs::create_dir(dir.path().join("display-video-color.json")).unwrap();
        assert!(service.set_color(VideoColor::Full).is_err());
        assert_eq!(service.color(), VideoColor::Compatible);
    }
    #[test]
    fn defaults_and_persists_both_modes() {
        let directory = std::env::temp_dir().join(format!("pf-display-{}", uuid::Uuid::new_v4()));
        let path = directory.join("display.json");
        let service = Service::open(path.clone());
        assert_eq!(service.mode(), PictureMode::Adapt);
        for mode in [PictureMode::Source, PictureMode::Adapt] {
            service.set(mode).unwrap();
            assert_eq!(Service::open(path.clone()).mode(), mode);
        }
        assert_eq!(service.color(), VideoColor::Compatible);
        for color in [VideoColor::Full, VideoColor::Compatible] {
            service.set_color(color).unwrap();
            assert_eq!(Service::open(path.clone()).color(), color);
            assert_eq!(Service::open(path.clone()).mode(), PictureMode::Adapt);
        }
        fs::write(&path, b"\"unsupported\"").unwrap();
        assert_eq!(Service::open(path).mode(), PictureMode::Adapt);
        fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn failed_save_does_not_change_active_mode() {
        let directory = std::env::temp_dir().join(format!("pf-display-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let service = Service::open(directory.clone());
        assert!(service.set(PictureMode::Source).is_err());
        assert_eq!(service.mode(), PictureMode::Adapt);
        fs::remove_dir_all(directory).unwrap();
    }
}
