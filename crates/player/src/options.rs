//! Playback options picked from the Playback menu, the video's context menu, the CLI or JSON-RPC (`options`): quality
//! and frame-rate caps, codec, audio only, volume, mute, speed, buffer size and hardware decoding. The app remembers them
//! in its own state file in its data folder (`state.json`), never in the settings folder, which it only reads. Values
//! not in the state file come from the settings (`player.volume`, `player.mute`, `player.max_height` for auto quality,
//! `window.keep_on_top`, `player.jump_step_s`, `watched.remember`).
//! docs/playback-options.md says what each one costs.
use crate::jump::STEPS;
use crate::settings::Settings;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Resolution caps the menu offers (auto uses `player.max_height`).
pub const QUALITIES: [u32; 6] = [2160, 1440, 1080, 720, 480, 360];
pub const CODECS: [&str; 4] = ["auto", "av1", "vp9", "h264"];
pub const BUFFERS: [&str; 3] = ["small", "normal", "large"];

#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    /// Highest video height; None: auto (`player.max_height`).
    pub quality: Option<u32>,
    /// Highest frame rate; None: auto (whatever the video has, up to 60).
    pub fps: Option<u32>,
    pub codec: String,
    /// Sound only: the video track is neither downloaded (when YouTube serves it apart) nor decoded.
    pub audio_only: bool,
    pub buffer: String,
    pub hw_decode: bool,
    pub speed: f64,
    pub volume: f64,
    pub mute: bool,
    /// The video window above all other windows, on every desktop and over other apps' full-screen windows. The app's
    /// own (presenter.m): the player does nothing with it.
    pub keep_on_top: bool,
    /// Seconds of one jump with `[` or `]` (jump.rs `STEPS`).
    pub jump_step_s: u32,
    /// Put what is played into the watched list (watched.rs). The app's own, as keep_on_top.
    pub remember_watched: bool,
}

/// Options that leave the stream alone; the others restart it at the current position.
pub const IN_PLACE: [&str; 5] = ["volume", "mute", "keep_on_top", "jump_step_s", "remember_watched"];

impl Prefs {
    pub fn from_settings(s: &Settings) -> Prefs {
        Prefs {
            quality: None,
            fps: None,
            codec: "auto".into(),
            audio_only: false,
            buffer: "normal".into(),
            hw_decode: true,
            speed: 1.0,
            volume: s.player.volume.clamp(0.0, 1.0),
            mute: s.player.mute,
            keep_on_top: s.window.keep_on_top,
            jump_step_s: s.player.jump_step_s,
            remember_watched: s.watched.remember,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "quality": self.quality.map_or(json!("auto"), |q| json!(q)),
            "fps": self.fps.map_or(json!("auto"), |f| json!(f)),
            "codec": self.codec,
            "audio_only": self.audio_only,
            "buffer": self.buffer,
            "hw_decode": self.hw_decode,
            "speed": self.speed,
            "volume": self.volume,
            "mute": self.mute,
            "keep_on_top": self.keep_on_top,
            "jump_step_s": self.jump_step_s,
            "remember_watched": self.remember_watched,
        })
    }

    /// Set the options given in `p` (any subset of `to_json`'s fields); returns the names of those that changed.
    /// Nothing changes when one value is invalid.
    pub fn apply(&mut self, p: &Value) -> Result<Vec<&'static str>, String> {
        let obj = p.as_object().ok_or("options must be an object")?;
        let mut next = self.clone();
        for (k, v) in obj {
            match k.as_str() {
                "quality" => next.quality = cap(v, "quality", &QUALITIES)?,
                "fps" => next.fps = cap(v, "fps", &[30])?,
                "codec" => next.codec = one_of(v, "codec", &CODECS)?,
                "buffer" => next.buffer = one_of(v, "buffer", &BUFFERS)?,
                "audio_only" => next.audio_only = boolean(v, "audio_only")?,
                "hw_decode" => next.hw_decode = boolean(v, "hw_decode")?,
                "mute" => next.mute = boolean(v, "mute")?,
                "jump_step_s" => next.jump_step_s = step(v).ok_or_else(|| format!("jump_step_s must be one of {}", steps()))?,
                "keep_on_top" => next.keep_on_top = boolean(v, "keep_on_top")?,
                "remember_watched" => next.remember_watched = boolean(v, "remember_watched")?,
                "speed" => {
                    let s = v.as_f64().ok_or("speed must be a number")?;
                    if !(0.25..=4.0).contains(&s) {
                        return Err(format!("speed must be from 0.25 to 4, not {s}"));
                    }
                    next.speed = s;
                }
                "volume" => {
                    let x = v.as_f64().ok_or("volume must be a number")?;
                    if !(0.0..=1.0).contains(&x) {
                        return Err(format!("volume must be from 0 to 1, not {x}"));
                    }
                    next.volume = x;
                }
                other => return Err(format!("unknown option {other}")),
            }
        }
        let changed = FIELDS.into_iter().filter(|f| next.get(f) != self.get(f)).collect();
        *self = next;
        Ok(changed)
    }

    fn get(&self, field: &str) -> Value {
        self.to_json().get(field).cloned().unwrap_or(Value::Null)
    }

    /// The options in the state file over `base` (fields the file lacks, or that are invalid there, keep `base`).
    pub fn load(path: &Path, base: Prefs) -> Prefs {
        let mut p = base;
        if let Some(Value::Object(saved)) = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()) {
            for (k, v) in saved {
                let mut one = p.clone();
                if one.apply(&json!({ k: v })).is_ok() {
                    p = one;
                }
            }
        }
        p
    }

    /// Write the state file in one step (a temporary file renamed over it).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(&self.to_json()).unwrap_or_default() + "\n";
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The height to ask for: the chosen cap, else the settings' `player.max_height`.
    pub fn max_height(&self, s: &Settings) -> u32 {
        self.quality.unwrap_or(s.player.max_height)
    }
}

const FIELDS: [&str; 12] = [
    "quality",
    "fps",
    "codec",
    "audio_only",
    "buffer",
    "hw_decode",
    "speed",
    "volume",
    "mute",
    "keep_on_top",
    "jump_step_s",
    "remember_watched",
];

/// One of jump.rs's steps, as a number or its text.
fn step(v: &Value) -> Option<u32> {
    let n = v.as_f64().or_else(|| v.as_str()?.parse().ok())?;
    STEPS.into_iter().find(|s| f64::from(*s) == n)
}

pub fn steps() -> String {
    STEPS.map(|s| s.to_string()).join(", ")
}

/// The app's state file: `$<PREFIX>_STATE_FILE` (tests), else `<data folder>/state.json`.
pub fn state_path() -> PathBuf {
    match std::env::var_os(crate::brand::env_var("STATE_FILE")).filter(|v| !v.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => crate::settings::data_dir().join("state.json"),
    }
}

/// "auto" (None) or one of `allowed`, given as a number, "720" or "720p".
fn cap(v: &Value, name: &str, allowed: &[u32]) -> Result<Option<u32>, String> {
    let n = match v {
        Value::String(s) if s == "auto" => return Ok(None),
        Value::String(s) => s.trim_end_matches(['p', 'P']).parse::<u32>().ok(),
        Value::Number(n) => n.as_u64().map(|n| n as u32),
        _ => None,
    };
    match n {
        Some(n) if allowed.contains(&n) => Ok(Some(n)),
        _ => Err(format!(
            "{name} must be auto or one of {}",
            allowed.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
        )),
    }
}

fn one_of(v: &Value, name: &str, allowed: &[&str]) -> Result<String, String> {
    match v.as_str() {
        Some(s) if allowed.contains(&s) => Ok(s.to_string()),
        _ => Err(format!("{name} must be one of {}", allowed.join(", "))),
    }
}

fn boolean(v: &Value, name: &str) -> Result<bool, String> {
    v.as_bool().ok_or_else(|| format!("{name} must be true or false"))
}

/// The buffer setting as playbin3's network buffer: (buffer-duration in ns, buffer-size in bytes); None keeps
/// GStreamer's own defaults (normal).
pub fn buffer_limits(buffer: &str) -> Option<(i64, i32)> {
    match buffer {
        "small" => Some((1_000_000_000, 1 << 20)),
        "large" => Some((20_000_000_000, 32 << 20)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_valid_options_and_reports_changes() {
        let mut p = Prefs::from_settings(&Settings::default());
        let changed = p
            .apply(&json!({"quality": "720p", "fps": 30, "codec": "vp9", "speed": 1.5}))
            .unwrap();
        assert_eq!(changed, vec!["quality", "fps", "codec", "speed"]);
        assert_eq!((p.quality, p.fps, p.codec.as_str(), p.speed), (Some(720), Some(30), "vp9", 1.5));
        assert!(p.apply(&json!({"quality": 720})).unwrap().is_empty(), "the same value is no change");
        p.apply(&json!({"quality": "auto", "fps": "auto"})).unwrap();
        assert_eq!((p.quality, p.fps), (None, None));
    }

    #[test]
    fn refuses_invalid_values_without_changing_anything() {
        let mut p = Prefs::from_settings(&Settings::default());
        let before = p.clone();
        for bad in [
            json!({"quality": 1000}),
            json!({"fps": 60}),
            json!({"codec": "hevc"}),
            json!({"buffer": "huge"}),
            json!({"speed": 8}),
            json!({"volume": 2}),
            json!({"mute": "yes"}),
            json!({"keep_on_top": 1}),
            json!({"jump_step_s": 7}),
            json!({"colour": 1}),
            json!({"speed": 2, "codec": "hevc"}),
        ] {
            assert!(p.apply(&bad).is_err(), "{bad}");
            assert_eq!(p, before, "{bad}");
        }
    }

    #[test]
    fn state_file_overrides_settings_field_by_field() {
        let dir = std::env::temp_dir().join(format!("vf-state-{}", std::process::id()));
        let path = dir.join("state.json");
        let mut s = Settings::default();
        s.player.volume = 0.4;
        let mut p = Prefs::from_settings(&s);
        p.apply(&json!({"quality": 480, "audio_only": true})).unwrap();
        p.save(&path).unwrap();
        // A field the file lacks keeps the base; an invalid one is skipped.
        std::fs::write(&path, r#"{"quality": 480, "audio_only": true, "speed": 99}"#).unwrap();
        let l = Prefs::load(&path, Prefs::from_settings(&s));
        assert_eq!((l.quality, l.audio_only, l.speed, l.volume), (Some(480), true, 1.0, 0.4));
        assert_eq!(l.max_height(&s), 480);
        assert!(!l.keep_on_top, "off unless the settings or the state file say so");
        s.window.keep_on_top = true;
        assert!(Prefs::load(&path, Prefs::from_settings(&s)).keep_on_top);
        std::fs::write(&path, r#"{"keep_on_top": false}"#).unwrap();
        assert!(
            !Prefs::load(&path, Prefs::from_settings(&s)).keep_on_top,
            "the last choice wins over the settings"
        );
        assert_eq!(Prefs::from_settings(&s).max_height(&s), s.player.max_height);
        let _ = std::fs::remove_dir_all(dir);
    }
}
