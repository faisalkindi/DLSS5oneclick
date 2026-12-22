//! Global app settings: `%LOCALAPPDATA%\dlss5oneclick\settings.json`.
//!
//! These are **user install defaults**: saved here and applied on new Install
//! (and optionally "Apply defaults to this game"). They are distinct from
//! **Feeder built-in defaults** (`CfgWriteDefault` / static `g_cfg` in
//! DLSS5-Feeder) — use [`Settings::feeder_stock`] / the Settings UI
//! "Reset to Feeder defaults" button to restore the form to Feeder-like values.

use crate::quality_preset::{QualityChoice, QualityOverrides};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    /// Seed quality for Feeder installs.
    #[serde(default = "default_quality")]
    pub quality: String,
    /// Feeder overlay / cfg defaults written on Install.
    #[serde(default)]
    pub knobs: KnobDefaults,
    /// Soft overlay UX defaults (cfg keys the Feeder reads).
    #[serde(default)]
    pub overlay: OverlayDefaults,
    /// The Setup page opens with the advanced options shown (#77).
    #[serde(default)]
    pub advanced_open: bool,
    /// The DLSS 5 add-on takes stable builds only, skipping release candidates.
    /// Off by default since 0.14.3, when the newest-build step started taking
    /// the release candidates too; the 0.14.1 opt-in key is no longer read.
    #[serde(default)]
    pub renodx_stable_only: bool,
    /// Games page order: newest install first. Off = alphabetical.
    #[serde(default)]
    pub sort_newest: bool,
    /// Install the newest ReShade from reshade.me instead of the pinned 6.8.0.
    /// Off by default: 6.9.x stopped loading add-ons for some users (#169).
    #[serde(default)]
    pub reshade_newest: bool,
    /// The API and DLSS-path dropdowns on the Setup page, per game (the exe's
    /// path, lower-cased), so a forced choice survives closing the app (#137).
    #[serde(default)]
    pub game_overrides: std::collections::BTreeMap<String, GameOverride>,
}

/// What the Setup page's "Force ..." dropdowns were set to for one game:
/// `dx11`/`dx12` and `feeder`/`native`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GameOverride {
    #[serde(default)]
    pub api: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
}

impl Settings {
    fn override_key(exe: &std::path::Path) -> String {
        exe.to_string_lossy().to_lowercase()
    }

    pub fn game_override(&self, exe: &std::path::Path) -> GameOverride {
        self.game_overrides
            .get(&Self::override_key(exe))
            .cloned()
            .unwrap_or_default()
    }

    /// Remember a game's dropdowns; a game back on Auto/Auto is forgotten.
    pub fn set_game_override(&mut self, exe: &std::path::Path, o: GameOverride) {
        let key = Self::override_key(exe);
        if o == GameOverride::default() {
            self.game_overrides.remove(&key);
        } else {
            self.game_overrides.insert(key, o);
        }
    }
}

fn default_quality() -> String {
    "auto".into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KnobDefaults {
    pub work_resolution: Option<i32>,
    pub ofa_enabled: Option<bool>,
    pub ofa_grid: Option<i32>,
    pub ofa_perf: Option<i32>,
    pub reset_mode: Option<i32>,
    pub light_stab: Option<bool>,
    pub engine_velocity: Option<bool>,
    pub appearance_mask: Option<bool>,
    pub lighting_mask: Option<bool>,
    pub detail_mask: Option<bool>,
    pub appearance_threshold: Option<f32>,
    pub lighting_threshold: Option<f32>,
    pub detail_threshold: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverlayDefaults {
    #[serde(default = "default_log_detail")]
    pub log_detail: i32,
    #[serde(default = "default_evaluate_stride")]
    pub evaluate_stride: i32,
    #[serde(default = "default_log_frames")]
    pub log_frames: i32,
}

fn default_log_detail() -> i32 {
    1
}
fn default_evaluate_stride() -> i32 {
    1
}
fn default_log_frames() -> i32 {
    3
}

impl Default for OverlayDefaults {
    fn default() -> Self {
        Self {
            log_detail: default_log_detail(),
            evaluate_stride: default_evaluate_stride(),
            log_frames: default_log_frames(),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            quality: default_quality(),
            knobs: KnobDefaults::default(),
            overlay: OverlayDefaults::default(),
            advanced_open: false,
            renodx_stable_only: false,
            sort_newest: false,
            reshade_newest: false,
            game_overrides: Default::default(),
        }
    }
}

impl Settings {
    /// Feeder stock values (`dlss5-feed.cpp` `g_cfg` + OFA/velocity/lightstab/diag headers).
    ///
    /// Typical stock cfg / UI:
    /// - `quality` seed = Auto (oneclick only; Feeder has no quality seed file)
    /// - `work_resolution` = 100
    /// - `ofa_enabled` = off, `ofa_grid` = 2, `ofa_perf` = 10
    /// - `reset_mode` = 2 (adaptive), `light_stab` = off, `engine_velocity` = on
    /// - overlay: `log_detail` = 1, `evaluate_stride` = 1, `log_frames` = 3
    ///
    /// Residual FX mask toggles/thresholds stay unset (`None`) so Install still
    /// follows the quality preset for those axes.
    pub fn feeder_stock() -> Self {
        Self {
            quality: default_quality(),
            knobs: KnobDefaults {
                work_resolution: Some(100),
                ofa_enabled: Some(false),
                ofa_grid: Some(2),
                ofa_perf: Some(10),
                reset_mode: Some(2),
                light_stab: Some(false),
                engine_velocity: Some(true),
                appearance_mask: None,
                lighting_mask: None,
                detail_mask: None,
                appearance_threshold: None,
                lighting_threshold: None,
                detail_threshold: None,
            },
            overlay: OverlayDefaults {
                log_detail: 1,
                evaluate_stride: 1,
                log_frames: 3,
            },
            advanced_open: false,
            renodx_stable_only: false,
            sort_newest: false,
            reshade_newest: false,
            game_overrides: Default::default(),
        }
    }

    /// Restore knobs / overlay / quality seed to [`Self::feeder_stock`].
    pub fn reset_to_feeder_defaults(&mut self) {
        // Only the Feeder values: whether advanced options are shown is a
        // window preference, not a Feeder default.
        let (advanced_open, renodx_stable_only, sort_newest, reshade_newest) = (
            self.advanced_open,
            self.renodx_stable_only,
            self.sort_newest,
            self.reshade_newest,
        );
        let game_overrides = std::mem::take(&mut self.game_overrides);
        *self = Self::feeder_stock();
        self.game_overrides = game_overrides;
        self.advanced_open = advanced_open;
        self.renodx_stable_only = renodx_stable_only;
        self.sort_newest = sort_newest;
        self.reshade_newest = reshade_newest;
    }

    pub fn path() -> PathBuf {
        dirs_local_appdata()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("dlss5oneclick")
            .join("settings.json")
    }

    pub fn load() -> Self {
        let p = Self::path();
        match fs::read_to_string(&p) {
            Ok(t) => serde_json::from_str(&t).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        let p = Self::path();
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        let t = serde_json::to_string_pretty(self)?;
        fs::write(&p, t).with_context(|| format!("write {}", p.display()))?;
        Ok(())
    }

    pub fn quality_choice(&self) -> QualityChoice {
        match self.quality.to_ascii_lowercase().as_str() {
            "low" => QualityChoice::Low,
            "medium" | "med" => QualityChoice::Medium,
            "high" => QualityChoice::High,
            _ => QualityChoice::Auto,
        }
    }

    pub fn set_quality_choice(&mut self, c: QualityChoice) {
        self.quality = c.cfg_name().to_owned();
    }

    pub fn quality_overrides(&self) -> QualityOverrides {
        QualityOverrides {
            ofa_enabled: self.knobs.ofa_enabled,
            ofa_grid: self.knobs.ofa_grid,
            work_resolution: self.knobs.work_resolution,
            work_upscale: None,
            appearance_mask: self.knobs.appearance_mask,
            lighting_mask: self.knobs.lighting_mask,
            detail_mask: self.knobs.detail_mask,
            appearance_threshold: self.knobs.appearance_threshold,
            lighting_threshold: self.knobs.lighting_threshold,
            detail_threshold: self.knobs.detail_threshold,
        }
    }
}

fn dirs_local_appdata() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

/// Patch cfg text with overlay UX defaults from settings (log_detail, evaluate_stride, …).
pub fn apply_overlay_to_cfg(cfg: &str, s: &Settings) -> String {
    let mut lines: Vec<String> = cfg.lines().map(|l| l.to_string()).collect();
    let mut set = |key: &str, value: String| {
        let prefix = format!("{key}=");
        if let Some(i) = lines.iter().position(|l| {
            l.to_ascii_lowercase()
                .starts_with(&prefix.to_ascii_lowercase())
        }) {
            lines[i] = format!("{key}={value}");
        } else {
            lines.push(format!("{key}={value}"));
        }
    };
    set("log_detail", s.overlay.log_detail.to_string());
    set(
        "evaluate_stride",
        s.overlay.evaluate_stride.clamp(1, 4).to_string(),
    );
    set("log_frames", s.overlay.log_frames.to_string());
    if let Some(v) = s.knobs.reset_mode {
        set("reset_mode", v.to_string());
        set("reset_every", if v == 1 { "1" } else { "0" }.into());
    }
    if let Some(v) = s.knobs.light_stab {
        set("light_stab", (v as i32).to_string());
    }
    if let Some(v) = s.knobs.engine_velocity {
        set("engine_velocity", (v as i32).to_string());
    }
    if let Some(v) = s.knobs.ofa_perf {
        set("ofa_perf", v.to_string());
    }
    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_defaults() {
        let s = Settings::default();
        assert_eq!(s.quality_choice(), QualityChoice::Auto);
        let t = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&t).unwrap();
        assert_eq!(back.quality, "auto");
        assert_eq!(back.overlay.evaluate_stride, 1);
    }

    #[test]
    fn a_forced_api_is_kept_per_game_and_survives_reset() {
        let exe = std::path::Path::new(r"C:\Games\Some Game\Game.exe");
        let mut s = Settings::default();
        assert_eq!(s.game_override(exe), GameOverride::default());
        s.set_game_override(
            exe,
            GameOverride {
                api: Some("dx12".into()),
                mode: None,
            },
        );
        let json = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.game_override(exe).api.as_deref(), Some("dx12"));
        // The path is matched without regard to case.
        let other = std::path::Path::new(r"c:\games\some game\game.exe");
        assert_eq!(back.game_override(other).api.as_deref(), Some("dx12"));
        // Resetting the Feeder defaults leaves it alone; Auto/Auto forgets it.
        let mut back = back;
        back.reset_to_feeder_defaults();
        assert_eq!(back.game_override(exe).api.as_deref(), Some("dx12"));
        back.set_game_override(exe, GameOverride::default());
        assert!(back.game_overrides.is_empty());
        // Old settings files without the key still load.
        let old: Settings = serde_json::from_str(r#"{"quality":"auto"}"#).unwrap();
        assert!(old.game_overrides.is_empty());
    }

    #[test]
    fn feeder_stock_matches_documented_knobs() {
        let s = Settings::feeder_stock();
        assert_eq!(s.quality_choice(), QualityChoice::Auto);
        assert_eq!(s.knobs.work_resolution, Some(100));
        assert_eq!(s.knobs.ofa_enabled, Some(false));
        assert_eq!(s.knobs.ofa_grid, Some(2));
        assert_eq!(s.knobs.ofa_perf, Some(10));
        assert_eq!(s.knobs.reset_mode, Some(2));
        assert_eq!(s.knobs.light_stab, Some(false));
        assert_eq!(s.knobs.engine_velocity, Some(true));
        assert_eq!(s.overlay.log_detail, 1);
        assert_eq!(s.overlay.evaluate_stride, 1);
        assert_eq!(s.overlay.log_frames, 3);
        let mut other = Settings {
            quality: "high".into(),
            knobs: KnobDefaults {
                work_resolution: Some(70),
                ..Default::default()
            },
            ..Default::default()
        };
        other.reset_to_feeder_defaults();
        assert_eq!(other.knobs.work_resolution, Some(100));
        assert_eq!(other.quality, "auto");
    }

    #[test]
    fn overlay_patch_inserts_keys() {
        let mut s = Settings::default();
        s.overlay.log_detail = 2;
        s.overlay.evaluate_stride = 2;
        let out = apply_overlay_to_cfg("enabled=1\nwork_resolution=100\n", &s);
        assert!(out.contains("log_detail=2"));
        assert!(out.contains("evaluate_stride=2"));
        assert!(out.contains("work_resolution=100"));
    }
}
