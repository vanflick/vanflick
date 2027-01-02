//! Settings: built-in defaults, then the settings folder the app never writes, then this computer's overlays.
//!
//! Load order (later wins, tables merge key by key):
//!   1. built-in defaults (`Settings::default`)
//!   2. `<folder>/settings.toml`
//!   3. `<folder>/settings.d/*.toml`, in file-name order
//!   4. `<folder>/hosts/<computer name>.toml`
//!   5. `<folder>/settings.local.toml` (this computer only; never committed)
//!
//! Lists are separate concerns with their own base file and drop-in folder (`bookmarks.toml`, `bookmarks.d/`). The
//! running app only reads; `add` (a CLI command) writes one new file per entry.
//! Folder: `--config-dir`, else `$<PREFIX>_CONFIG_DIR`, else `$XDG_CONFIG_HOME/<config_dir>`, else `~/.config/<config_dir>`.
use crate::brand;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub player: Player,
    pub window: Window,
    pub extractor: Extractor,
    pub signin: Signin,
    pub network: Network,
    pub watched: Watched,
    pub browser: Browser,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Player {
    /// Codec order; the first one this Mac decodes in hardware wins. Memory first: VP9 and H.264 cost less than AV1.
    pub codecs: Vec<String>,
    /// Highest video height to ask for.
    pub max_height: u32,
    pub volume: f64,
    pub mute: bool,
    /// Frames queued ahead of the clock (bounds memory held by the display layer).
    pub lookahead_ms: u64,
    /// The freeze watchdog: report the video as stalled when no frame is shown for this many seconds while it should be
    /// playing (0 turns it off).
    pub stall_after_s: f64,
    /// Seconds of one jump with `[` or `]`, until another step is chosen in the app (options.rs).
    pub jump_step_s: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Window {
    pub width: i32,
    pub height: i32,
    /// Keep the video window on top of all others, until the option is changed in the app (options.rs).
    pub keep_on_top: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Extractor {
    /// The extractor program (yt-dlp). A path is used as given. The default, `yt-dlp`, is the app's own copy
    /// (ytdlp.rs) when `update` is not off and one is installed; otherwise a bare name is looked up in PATH, the usual
    /// install folders, then the login shell's PATH (locate.rs).
    pub command: String,
    /// The app's own copy of yt-dlp: which official channel it follows and keeps up to date ("nightly" or "stable"),
    /// or "off" to use neither the own copy nor its updates.
    pub update: String,
    /// Extra arguments passed before the URL.
    pub args: Vec<String>,
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Signin {
    /// Off by default. When on, the YouTube cookie comes from the macOS Keychain, never from a file.
    pub enabled: bool,
    /// The address Google's sign-in page starts with, so only the password is left to type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Network {
    /// The proxy for every connection (search, the extractor, its updates, the video streams): "system" (macOS's network
    /// settings, including a PAC file), "env" (the HTTPS_PROXY family of the environment the app was started with),
    /// "none", or a proxy URL (http://, socks5://, ...). net.rs, docs/network.md.
    pub proxy: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Watched {
    /// Put what is played into the watched list, until the option is changed in the app (options.rs).
    pub remember: bool,
    /// Entries last watched longer ago than this many days are removed; 0: none ever is.
    pub keep_days: u32,
}

/// Where "Open in Chrome" opens a video's page (elsewhere.rs).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Browser {
    /// "chrome", "default" (the system's default browser), or another browser's name or path.
    pub app: String,
    /// The Chrome profile, by the address of the account it is signed in with; without it, the one used last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chrome_profile_email: Option<String>,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            app: "chrome".into(),
            chrome_profile_email: None,
        }
    }
}

impl Default for Watched {
    fn default() -> Self {
        Self {
            remember: true,
            keep_days: 0,
        }
    }
}

impl Default for Network {
    fn default() -> Self {
        Self { proxy: "system".into() }
    }
}

impl Default for Player {
    fn default() -> Self {
        Self {
            codecs: vec!["vp9".into(), "h264".into(), "av1".into()],
            max_height: 1080,
            volume: 1.0,
            mute: false,
            lookahead_ms: 100,
            stall_after_s: 3.0,
            jump_step_s: 10,
        }
    }
}
impl Default for Window {
    fn default() -> Self {
        Self {
            width: 862,
            height: 485,
            keep_on_top: false,
        }
    }
}
impl Default for Extractor {
    fn default() -> Self {
        Self {
            command: crate::ytdlp::DEFAULT_COMMAND.into(),
            update: "nightly".into(),
            args: vec![],
            timeout_secs: 90,
        }
    }
}

pub fn folder(override_dir: Option<&Path>) -> PathBuf {
    if let Some(d) = override_dir {
        return d.to_path_buf();
    }
    if let Some(d) = std::env::var_os(brand::env_var("CONFIG_DIR")).filter(|v| !v.is_empty()) {
        return PathBuf::from(d);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"));
    base.join(brand::CONFIG_DIR)
}

/// The app's own data (its copy of yt-dlp): `$<PREFIX>_DATA_DIR`, else `~/Library/Application Support/<bundle id>`.
/// The settings folder stays the user's; the app writes only here and to its logs.
pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os(brand::env_var("DATA_DIR")).filter(|v| !v.is_empty()) {
        return PathBuf::from(d);
    }
    home().join("Library/Application Support").join(brand::BUNDLE_ID)
}

/// Where the app and the player write their logs.
pub fn log_dir() -> PathBuf {
    home().join("Library/Logs").join(brand::BUNDLE_ID)
}

/// Append one line to a log in `log_dir()` (`app.log`, `player.log`). An app started by macOS has no terminal and its
/// standard error goes nowhere, so failures are written here.
pub fn log_line(file: &str, who: &str, line: &str) {
    use std::io::Write;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let _ = std::fs::create_dir_all(log_dir());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log_dir().join(file)) {
        let _ = f.write_all(format!("{now} {who}[{}]: {line}\n", std::process::id()).as_bytes());
    }
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn computer_name() -> String {
    let mut buf = [0u8; 256];
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0;
    let end = buf.iter().position(|&b| b == 0).unwrap_or(0);
    let name = if ok {
        String::from_utf8_lossy(&buf[..end]).to_string()
    } else {
        String::new()
    };
    name.trim_end_matches(".local").split('.').next().unwrap_or("").to_string()
}

/// The files that make up the settings, in load order (only the ones that exist).
pub fn layer_files(dir: &Path, concern: &str) -> Vec<PathBuf> {
    let mut files = vec![dir.join(format!("{concern}.toml"))];
    if let Ok(rd) = std::fs::read_dir(dir.join(format!("{concern}.d"))) {
        let mut d: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        d.sort();
        files.extend(d);
    }
    if concern == "settings" {
        files.push(dir.join("hosts").join(format!("{}.toml", computer_name())));
        files.push(dir.join("settings.local.toml"));
    }
    files.into_iter().filter(|p| p.is_file()).collect()
}

/// Effective settings plus, for every leaf value, the file it came from ("built-in" for defaults).
pub struct Loaded {
    pub settings: Settings,
    pub origin: BTreeMap<String, String>,
    pub files: Vec<PathBuf>,
}

pub fn load(dir: &Path) -> Result<Loaded, String> {
    let defaults = Value::try_from(Settings::default()).map_err(|e| e.to_string())?;
    let mut merged = defaults.as_table().cloned().unwrap_or_default();
    let mut origin = BTreeMap::new();
    record(&merged, "", "built-in", &mut origin);
    let files = layer_files(dir, "settings");
    for f in &files {
        let text = std::fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?;
        let t: Table = text.parse().map_err(|e| format!("{}: {e}", f.display()))?;
        record(&t, "", &f.display().to_string(), &mut origin);
        merge(&mut merged, t);
    }
    let settings: Settings = Value::Table(merged)
        .try_into()
        .map_err(|e: toml::de::Error| format!("settings: {e}"))?;
    if !crate::jump::STEPS.contains(&settings.player.jump_step_s) {
        return Err(format!("settings: player.jump_step_s must be one of {}", crate::options::steps()));
    }
    crate::ytdlp::channel(&settings.extractor.update).map_err(|e| format!("settings: {e}"))?;
    crate::net::Mode::parse(&settings.network.proxy).map_err(|e| format!("settings: {e}"))?;
    Ok(Loaded { settings, origin, files })
}

fn merge(into: &mut Table, from: Table) {
    for (k, v) in from {
        match (into.get_mut(&k), v) {
            (Some(Value::Table(a)), Value::Table(b)) => merge(a, b),
            (_, v) => {
                into.insert(k, v);
            }
        }
    }
}

fn record(t: &Table, prefix: &str, src: &str, out: &mut BTreeMap<String, String>) {
    for (k, v) in t {
        let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        match v {
            Value::Table(sub) => record(sub, &key, src, out),
            _ => {
                out.insert(key, src.to_string());
            }
        }
    }
}

/// A list entry kind that `add` can write. Each entry is one file in `<kind>s.d/`.
pub struct Kind {
    pub name: &'static str,
    pub fields: &'static [(&'static str, bool)], // (field, required)
}
pub const KINDS: &[Kind] = &[
    Kind {
        name: "bookmark",
        fields: &[("title", true), ("url", true), ("note", false)],
    },
    // A subscription: `add channel` resolves the channel id from the address before writing the file.
    Kind {
        name: "channel",
        fields: &[("title", false), ("url", true), ("channel_id", true), ("note", false)],
    },
];

/// Bookmarks from `bookmarks.toml` (`[[bookmark]]` tables) and `bookmarks.d/*.toml` (one entry per file).
pub fn list(dir: &Path, kind: &str) -> Result<Vec<serde_json::Value>, String> {
    let mut out = vec![];
    for f in layer_files(dir, &format!("{kind}s")) {
        let text = std::fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?;
        let t: Table = text.parse().map_err(|e| format!("{}: {e}", f.display()))?;
        let entries: Vec<Table> = match t.get(kind) {
            Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_table().cloned()).collect(),
            _ => vec![t],
        };
        for e in entries {
            let mut j = serde_json::to_value(&e).map_err(|e| e.to_string())?;
            j["source"] = serde_json::Value::String(f.display().to_string());
            out.push(j);
        }
    }
    Ok(out)
}

/// Write one entry as a new file (never edits an existing one). Returns the path written.
pub fn add(dir: &Path, kind: &str, values: &BTreeMap<String, String>) -> Result<PathBuf, String> {
    let k = KINDS.iter().find(|k| k.name == kind).ok_or_else(|| {
        format!(
            "unknown kind {kind}; known: {}",
            KINDS.iter().map(|k| k.name).collect::<Vec<_>>().join(", ")
        )
    })?;
    for (f, required) in k.fields {
        if *required && values.get(*f).is_none_or(|v| v.trim().is_empty()) {
            return Err(format!("{kind} needs --{f}"));
        }
    }
    if let Some(bad) = values.keys().find(|v| !k.fields.iter().any(|(f, _)| f == v)) {
        return Err(format!("{kind} has no field {bad}"));
    }
    if kind == "bookmark" {
        let url = &values["url"];
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err("url must start with https://".into());
        }
        if list(dir, kind)?.iter().any(|e| e.get("url").and_then(|u| u.as_str()) == Some(url)) {
            return Err(format!("a bookmark for {url} already exists"));
        }
    }
    if kind == "channel" {
        let id = &values["channel_id"];
        if !crate::feeds::valid_channel_id(id) {
            return Err(format!("not a channel id: {id}"));
        }
        if list(dir, kind)?
            .iter()
            .any(|e| e.get("channel_id").and_then(|u| u.as_str()) == Some(id))
        {
            return Err(format!("already subscribed to {id}"));
        }
    }
    let mut t = Table::new();
    for (f, v) in values {
        t.insert(f.clone(), Value::String(v.clone()));
    }
    let body = format!(
        "# Added by `{} add {kind}`; one entry per file.\n{}",
        brand::COMMAND,
        toml::to_string(&t).map_err(|e| e.to_string())?
    );
    let sub = dir.join(format!("{kind}s.d"));
    std::fs::create_dir_all(&sub).map_err(|e| format!("{}: {e}", sub.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let slug: String = values
        .get("title")
        .or_else(|| values.get("channel_id"))
        .map(String::as_str)
        .unwrap_or(kind)
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let slug = slug.split('-').filter(|s| !s.is_empty()).take(6).collect::<Vec<_>>().join("-");
    let path = sub.join(format!("{stamp}-{slug}.toml"));
    let tmp = sub.join(format!(".{stamp}-{slug}.toml.tmp"));
    std::fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("settings-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn layers_merge_in_order_with_origin() {
        let d = tmpdir("layers");
        std::fs::write(d.join("settings.toml"), "[player]\nmax_height = 720\nmute = true\n").unwrap();
        std::fs::create_dir_all(d.join("settings.d")).unwrap();
        std::fs::write(d.join("settings.d/10-codecs.toml"), "[player]\ncodecs = [\"h264\"]\n").unwrap();
        std::fs::write(d.join("settings.local.toml"), "[player]\nmax_height = 480\n").unwrap();
        let l = load(&d).unwrap();
        assert_eq!(l.settings.player.max_height, 480);
        assert!(l.settings.player.mute);
        assert_eq!(l.settings.player.codecs, vec!["h264"]);
        assert_eq!(l.settings.window.width, 862);
        assert!(l.origin["player.max_height"].ends_with("settings.local.toml"));
        assert_eq!(l.origin["window.width"], "built-in");
    }

    #[test]
    fn update_channel_is_checked() {
        let d = tmpdir("update");
        assert_eq!(load(&d).unwrap().settings.extractor.update, "nightly");
        std::fs::write(d.join("settings.toml"), "[extractor]\nupdate = \"stable\"\n").unwrap();
        assert_eq!(load(&d).unwrap().settings.extractor.update, "stable");
        std::fs::write(d.join("settings.toml"), "[extractor]\nupdate = \"weekly\"\n").unwrap();
        assert!(load(&d).err().is_some_and(|e| e.contains("extractor.update")));
    }

    #[test]
    fn the_jump_step_is_one_of_the_menus() {
        let d = tmpdir("step");
        assert_eq!(load(&d).unwrap().settings.player.jump_step_s, 10);
        std::fs::write(d.join("settings.toml"), "[player]\njump_step_s = 30\n").unwrap();
        assert_eq!(load(&d).unwrap().settings.player.jump_step_s, 30);
        std::fs::write(d.join("settings.toml"), "[player]\njump_step_s = 7\n").unwrap();
        assert!(load(&d).err().is_some_and(|e| e.contains("2, 5, 10")));
    }

    #[test]
    fn network_proxy_is_checked() {
        let d = tmpdir("proxy");
        assert_eq!(load(&d).unwrap().settings.network.proxy, "system");
        std::fs::write(d.join("settings.toml"), "[network]\nproxy = \"env\"\n").unwrap();
        assert_eq!(load(&d).unwrap().settings.network.proxy, "env");
        std::fs::write(d.join("settings.toml"), "[network]\nproxy = \"127.0.0.1:8080\"\n").unwrap();
        assert!(load(&d).err().is_some_and(|e| e.contains("network.proxy")));
    }

    #[test]
    fn unknown_keys_are_errors() {
        let d = tmpdir("unknown");
        std::fs::write(d.join("settings.toml"), "[player]\nmax_hieght = 720\n").unwrap();
        assert!(load(&d).is_err());
    }

    #[test]
    fn add_writes_one_new_file_per_entry_and_refuses_duplicates() {
        let d = tmpdir("add");
        let mut v = BTreeMap::new();
        v.insert("title".to_string(), "Big Buck Bunny".to_string());
        v.insert("url".to_string(), "https://www.youtube.com/watch?v=aqz-KE-bpKQ".to_string());
        let p = add(&d, "bookmark", &v).unwrap();
        assert!(p.starts_with(d.join("bookmarks.d")));
        assert_eq!(list(&d, "bookmark").unwrap().len(), 1);
        assert!(add(&d, "bookmark", &v).is_err());
        v.insert("colour".into(), "red".into());
        assert!(add(&d, "bookmark", &v).is_err());
    }

    #[test]
    fn channels_are_one_file_each_and_unique() {
        let d = tmpdir("channel");
        let mut v = BTreeMap::new();
        v.insert("url".to_string(), "https://www.youtube.com/@BlenderOfficial".to_string());
        v.insert("channel_id".to_string(), "UCSMOQeBJ2RAnuFungnQOxLg".to_string());
        v.insert("title".to_string(), "Blender".to_string());
        let p = add(&d, "channel", &v).unwrap();
        assert!(p.starts_with(d.join("channels.d")));
        assert!(add(&d, "channel", &v).is_err());
        v.insert("channel_id".to_string(), "not-an-id".to_string());
        assert!(add(&d, "channel", &v).is_err());
        assert_eq!(list(&d, "channel").unwrap().len(), 1);
    }
}
