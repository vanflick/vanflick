//! Open in Chrome: a video's YouTube page in the person's everyday browser, at the place where it is here (app.rs pauses it
//! first). Nothing but an ordinary opening of a link, through macOS's own `open`: no browser is driven, no extension and no
//! cookie is used.
//!
//! The YouTube history belongs to an account, so the Chrome profile matters. `browser.chrome_profile_email` names it by
//! its account; which folder that is says Chrome's own "Local State" file, which is only read. When no profile has that
//! account, nothing is opened rather than the wrong one (docs/open-in-chrome.md).
use crate::settings::Browser;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What is opened, and how.
#[derive(Debug, PartialEq)]
pub struct Plan {
    /// The arguments for `open`, before the link.
    args: Vec<String>,
    /// The browser, for the answer and in words.
    pub browser: String,
    /// Chrome's folder of the profile, when the settings name one.
    pub profile: Option<String>,
    /// Said in the window when it is not what was asked for.
    pub note: Option<String>,
}

const CHROME: &str = "Google Chrome";
pub const CHROME_ID: &str = "com.google.Chrome";

/// Debug builds only: another place for Chrome's app and its data, so tests never touch the real one.
fn stand_in(name: &str) -> Option<PathBuf> {
    std::env::var_os(crate::brand::env_var(name))
        .filter(|_| cfg!(debug_assertions))
        .map(PathBuf::from)
}

fn chrome() -> Option<PathBuf> {
    let usual = || {
        let home = crate::settings::home().join("Applications");
        vec![PathBuf::from("/Applications"), home]
            .into_iter()
            .map(|d| d.join(format!("{CHROME}.app")))
            .collect()
    };
    let places: Vec<PathBuf> = stand_in("CHROME_APP").map_or_else(usual, |p| vec![p]);
    places.into_iter().find(|p| p.exists())
}

fn chrome_data() -> PathBuf {
    stand_in("CHROME_DATA").unwrap_or_else(|| crate::settings::home().join("Library/Application Support/Google/Chrome"))
}

/// The folder of the profile signed in with this address ("Profile 2"). Of several, the one Chrome used last.
fn profile_of(local_state: &Value, email: &str) -> Option<String> {
    let profiles = local_state.pointer("/profile/info_cache")?.as_object()?;
    let wanted = email.trim().to_lowercase();
    let hits = profiles
        .iter()
        .filter(|(_, p)| p["user_name"].as_str().is_some_and(|u| u.trim().to_lowercase() == wanted));
    let last = local_state.pointer("/profile/last_used").and_then(Value::as_str);
    hits.max_by(|a, b| {
        let rank = |(dir, p): &(&String, &Value)| (Some(dir.as_str()) == last, p["active_time"].as_f64().unwrap_or(0.0));
        rank(a).partial_cmp(&rank(b)).unwrap_or(std::cmp::Ordering::Equal)
    })
    .map(|(dir, _)| dir.clone())
}

fn profile_in(data: &Path, email: &str) -> Result<String, String> {
    let text = std::fs::read_to_string(data.join("Local State"));
    let state: Value = text.ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    if state.pointer("/profile/info_cache").is_none() {
        return Err("Nothing was opened: Chrome's list of profiles could not be read.".into());
    }
    // Without the address, which would otherwise end up in the log.
    profile_of(&state, email)
        .ok_or_else(|| "Nothing was opened: no Chrome profile has the address in browser.chrome_profile_email.".to_string())
}

/// The name for the menus: "Chrome", "Firefox", or "Browser" for the system's default.
pub fn short_name(b: &Browser) -> String {
    match b.app.as_str() {
        "chrome" if chrome().is_some() => "Chrome".into(),
        "chrome" | "default" => "Browser".into(),
        app => named(app),
    }
}

/// "Firefox" from that, or from the path of its app.
fn named(app: &str) -> String {
    let p = Path::new(app);
    p.file_stem().map_or(app.to_string(), |s| s.to_string_lossy().into_owned())
}

/// Which browser and profile the settings mean. Err: in words for the window; then nothing is to be opened.
pub fn plan(b: &Browser) -> Result<Plan, String> {
    plan_with(b, chrome(), &chrome_data())
}

fn plan_with(b: &Browser, chrome: Option<PathBuf>, data: &Path) -> Result<Plan, String> {
    let of = |args: &[&str], browser: &str| Plan {
        args: args.iter().map(|a| a.to_string()).collect(),
        browser: browser.into(),
        profile: None,
        note: None,
    };
    let email = b.chrome_profile_email.as_deref().map(str::trim).filter(|e| !e.is_empty());
    Ok(match (b.app.as_str(), chrome) {
        ("default", _) => of(&[], "default browser"),
        ("chrome", None) => Plan {
            note: Some("Google Chrome is not installed, so the page opened in your default browser.".into()),
            ..of(&[], "default browser")
        },
        ("chrome", Some(app)) => {
            let app = app.to_string_lossy();
            match email {
                // Chrome's last used profile.
                None => of(&["-a", &app], CHROME),
                // A second start of Chrome, which hands its arguments to the one that runs and ends. Without -n, `open`
                // gives a running Chrome the link alone, and it opens in the last used profile.
                Some(e) => {
                    let dir = profile_in(data, e)?;
                    Plan {
                        profile: Some(dir.clone()),
                        ..of(&["-n", "-a", &app, "--args", &format!("--profile-directory={dir}")], CHROME)
                    }
                }
            }
        }
        (app, _) => of(&["-a", app], &named(app)),
    })
}

/// A video's page on YouTube, from this second on.
pub fn page(id: &str, at_s: Option<f64>) -> String {
    match at_s.map(|s| s as u64).filter(|&s| s > 0) {
        Some(s) => format!("https://www.youtube.com/watch?v={id}&t={s}s"),
        None => format!("https://www.youtube.com/watch?v={id}"),
    }
}

/// Open the page. `open` gets a clean environment: it hands its own to an app that it starts.
pub fn open(p: &Plan, url: &str) -> Result<(), String> {
    let mut c = Command::new("/usr/bin/open");
    c.env_clear();
    for k in ["HOME", "USER"] {
        if let Some(v) = std::env::var_os(k) {
            c.env(k, v);
        }
    }
    let out = c.args(&p.args).arg(url).stdin(Stdio::null()).stdout(Stdio::null()).output();
    let out = out.map_err(|e| format!("{} could not be opened: {e}", p.browser))?;
    match out.status.success() {
        true => Ok(()),
        false => Err(format!("{} could not be opened. Check browser.app in the settings.", p.browser)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn browser(app: &str, email: &str) -> Browser {
        Browser {
            app: app.into(),
            chrome_profile_email: (!email.is_empty()).then(|| email.into()),
        }
    }

    #[test]
    fn the_profile_is_found_by_its_address() {
        let s = json!({"profile": {"last_used": "Default", "info_cache": {
            "Default": {"user_name": "one@example.com", "active_time": 5.0},
            "Profile 1": {"user_name": "Two@Example.com", "active_time": 1.0},
            "Profile 2": {"user_name": "two@example.com", "active_time": 9.5},
            "Profile 3": {"user_name": ""},
        }}});
        assert_eq!(profile_of(&s, "one@example.com").as_deref(), Some("Default"));
        assert_eq!(
            profile_of(&s, " TWO@example.com ").as_deref(),
            Some("Profile 2"),
            "the one used last"
        );
        assert_eq!(profile_of(&s, "three@example.com"), None);
        assert_eq!(profile_of(&json!({}), "one@example.com"), None);
        let mut s = s;
        s["profile"]["last_used"] = json!("Profile 1");
        assert_eq!(profile_of(&s, "two@example.com").as_deref(), Some("Profile 1"));
    }

    #[test]
    fn what_is_opened_follows_the_settings() {
        let dir = std::env::temp_dir().join(format!("vf-chrome-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let app = || Some(PathBuf::from("/Applications/Google Chrome.app"));
        let args = |p: Plan| p.args.join(" ");
        let chrome = "-a /Applications/Google Chrome.app";
        assert_eq!(args(plan_with(&browser("chrome", ""), app(), &dir).unwrap()), chrome);
        // With an address, never another profile: no list, or nobody in it, opens nothing.
        let b = browser("chrome", "one@example.com");
        assert!(plan_with(&b, app(), &dir).unwrap_err().contains("Nothing was opened"));
        let state = |name: &str| {
            let s = json!({"profile": {"info_cache": {"Profile 7": {"user_name": name}}}});
            std::fs::write(dir.join("Local State"), s.to_string()).unwrap();
        };
        state("other@example.com");
        let why = plan_with(&b, app(), &dir).unwrap_err();
        assert!(why.contains("Nothing was opened") && !why.contains('@'), "{why}");
        state("one@example.com");
        let p = plan_with(&b, app(), &dir).unwrap();
        assert_eq!(p.profile.as_deref(), Some("Profile 7"));
        assert_eq!(args(p), format!("-n {chrome} --args --profile-directory=Profile 7"));
        // Without Chrome, the system's default, and it is said.
        let p = plan_with(&b, None, &dir).unwrap();
        assert!(p.args.is_empty() && p.note.unwrap().contains("not installed"));
        assert!(plan_with(&browser("default", ""), app(), &dir).unwrap().args.is_empty());
        let p = plan_with(&browser("/Applications/Firefox.app", ""), app(), &dir).unwrap();
        assert_eq!(p.browser, "Firefox");
        assert_eq!(args(p), "-a /Applications/Firefox.app");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_page_starts_where_the_video_is() {
        let w = "https://www.youtube.com/watch?v=aaaaaaaaaaa";
        assert_eq!(page("aaaaaaaaaaa", Some(83.9)), format!("{w}&t=83s"));
        assert_eq!(page("aaaaaaaaaaa", Some(0.4)), w);
        assert_eq!(page("aaaaaaaaaaa", None), w);
    }
}
