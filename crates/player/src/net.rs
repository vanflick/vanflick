//! Which proxy the app's network connections use (docs/network.md).
//!
//! A Mac app follows the system's proxy settings, not the shell variables of whatever started it: `open` hands the
//! caller's environment to the app, and an agent's or a terminal's `HTTPS_PROXY` (often a local proxy that is gone a
//! minute later) used to reach curl and yt-dlp, and every search failed against a dead port. So:
//!
//! - `init`, first thing in `main`, takes the proxy variables (`http_proxy`, `https_proxy`, `all_proxy`, `no_proxy`, any
//!   case) out of this process's environment, so no child and no library (GStreamer, libsoup) picks them up by itself.
//!   They are kept aside, and handed to this program's own child processes (the player, the updater) in one private
//!   variable, so `network.proxy = "env"` means the environment the app was started with in all of them.
//! - `network.proxy` (settings, the usual layers) picks the route: `"system"` (default: macOS's network settings,
//!   including a PAC file), `"env"` (the variables kept aside), `"none"`, or a proxy URL.
//! - Every network child gets the route explicitly: curl `--proxy` or `--noproxy '*'`, yt-dlp `--proxy` (empty for a
//!   direct connection), GStreamer's HTTP source its `proxy` property (GLib's own resolver is the direct one).
//! - When a connection to the proxy fails, the error names the proxy and where it came from.
use serde_json::{Value, json};
use std::collections::HashMap;
use std::process::Command;
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

/// The standard proxy variables (curl's and Python's), matched without regard to case.
const VARS: [&str; 4] = ["http_proxy", "https_proxy", "all_proxy", "no_proxy"];
/// The address whose route `status` shows: searches and the extractor go there.
pub const STATUS_URL: &str = "https://www.youtube.com/";
/// How long a route from the system settings is reused before they are read again.
const SYSTEM_TTL: Duration = Duration::from_secs(60);

fn inherited_var() -> String {
    crate::brand::env_var("INHERITED_PROXY")
}

fn is_proxy_var(name: &str) -> bool {
    VARS.iter().any(|v| v.eq_ignore_ascii_case(name))
}

/// The proxy variables this process was started with (or that its parent kept aside for it), in environment order.
static ENV: OnceLock<Vec<(String, String)>> = OnceLock::new();
static MODE: RwLock<Mode> = RwLock::new(Mode::System);
type Cached = (Instant, Result<(Option<String>, String), String>);
static SYSTEM: OnceLock<Mutex<HashMap<String, Cached>>> = OnceLock::new();

/// Take the proxy variables out of this process's environment and keep them aside. Call first thing in `main`, before
/// any thread starts.
pub fn init() {
    let mut found: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| is_proxy_var(k))
        .collect();
    let private = inherited_var();
    if found.is_empty()
        && let Ok(s) = std::env::var(&private)
    {
        found = decode(&s);
    }
    // SAFETY: called at the start of main, while this is the only thread.
    unsafe {
        for (k, _) in std::env::vars_os().filter(|(k, _)| k.to_str().is_some_and(is_proxy_var)) {
            std::env::remove_var(k);
        }
        if found.is_empty() {
            std::env::remove_var(&private);
        } else {
            std::env::set_var(&private, encode(&found));
        }
        // GLib's default proxy resolver is then the direct one: GStreamer's HTTP source gets a proxy only from `source`.
        std::env::set_var("GIO_USE_PROXY_RESOLVER", "dummy");
    }
    let _ = ENV.set(found);
}

fn encode(vars: &[(String, String)]) -> String {
    vars.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
}

fn decode(s: &str) -> Vec<(String, String)> {
    s.lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| is_proxy_var(k))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn env_vars() -> &'static [(String, String)] {
    ENV.get().map(Vec::as_slice).unwrap_or(&[])
}

/// `network.proxy`.
#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    System,
    Env,
    None,
    Url(String),
}

impl Mode {
    pub fn parse(s: &str) -> Result<Mode, String> {
        match s.trim() {
            "system" | "" => Ok(Mode::System),
            "env" => Ok(Mode::Env),
            "none" => Ok(Mode::None),
            u => {
                let scheme = u.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
                let ok = ["http", "https", "socks4", "socks4a", "socks5", "socks5h"];
                if scheme.as_deref().is_some_and(|s| ok.contains(&s)) && !host_of(u).is_empty() {
                    Ok(Mode::Url(u.to_string()))
                } else {
                    Err(format!(
                        "network.proxy is \"system\", \"env\", \"none\" or a proxy URL (http://, https://, socks5://, socks5h://, socks4://, socks4a://), not {:?}",
                        redact(u)
                    ))
                }
            }
        }
    }
    fn name(&self) -> String {
        match self {
            Mode::System => "system".into(),
            Mode::Env => "env".into(),
            Mode::None => "none".into(),
            Mode::Url(u) => redact(u),
        }
    }
}

/// Use `network.proxy` from the loaded settings in this process.
pub fn configure(setting: &str) -> Result<(), String> {
    let m = Mode::parse(setting)?;
    *MODE.write().unwrap_or_else(|e| e.into_inner()) = m;
    Ok(())
}

fn mode() -> Mode {
    MODE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The route to one address: the proxy (None: a direct connection) and where that came from.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub proxy: Option<String>,
    pub from: String,
}

impl Route {
    pub fn to_json(&self) -> Value {
        json!({"proxy": self.proxy.as_deref().map(redact), "from": self.from})
    }
}

/// The route to `url` under the current setting.
pub fn route(url: &str) -> Route {
    decide(&mode(), env_vars(), url, system)
}

/// The route under `mode`, given the kept-aside variables and a way to ask the system settings. Pure, for the tests.
fn decide(mode: &Mode, env: &[(String, String)], url: &str, system: impl Fn(&str) -> Result<(Option<String>, String), String>) -> Route {
    match mode {
        Mode::None => Route {
            proxy: None,
            from: "network.proxy = \"none\"".into(),
        },
        Mode::Url(u) => Route {
            proxy: Some(u.clone()),
            from: "network.proxy".into(),
        },
        Mode::System => match system(url) {
            Ok((proxy, from)) => Route { proxy, from },
            // A PAC file that cannot be read: connect directly and say why.
            Err(why) => Route {
                proxy: None,
                from: format!("{why}; connecting directly"),
            },
        },
        Mode::Env => {
            let host = host_of(url);
            let get = |name: &str| {
                env.iter()
                    .find(|(k, v)| k == name && !v.trim().is_empty())
                    .map(|(k, v)| (k.clone(), v.trim().to_string()))
            };
            let first = |names: &[&str]| names.iter().find_map(|n| get(n));
            if let Some((name, list)) = first(&["no_proxy", "NO_PROXY"])
                && no_proxy_matches(&list, &host)
            {
                return Route {
                    proxy: None,
                    from: format!("{name} lists {host}"),
                };
            }
            // curl's order; it reads plain-HTTP proxies from the lower-case name only.
            let names: &[&str] = if url.starts_with("http://") {
                &["http_proxy", "all_proxy", "ALL_PROXY"]
            } else {
                &["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]
            };
            match first(names) {
                Some((name, v)) => {
                    let v = if v.contains("://") { v } else { format!("http://{v}") };
                    Route {
                        proxy: Some(v),
                        from: name,
                    }
                }
                None => Route {
                    proxy: None,
                    from: "no proxy variable in the environment".into(),
                },
            }
        }
    }
}

/// The system settings' route for `url`, reused for a minute per scheme and host (a PAC file is a request of its own).
fn system(url: &str) -> Result<(Option<String>, String), String> {
    let key = format!("{}://{}", url.split("://").next().unwrap_or(""), host_of(url));
    let cache = SYSTEM.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((t, r)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key)
        && t.elapsed() < SYSTEM_TTL
    {
        return r.clone();
    }
    let r = crate::ffi::system_proxy(url).map(|(p, how)| ((!p.is_empty()).then_some(p), how));
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, (Instant::now(), r.clone()));
    r
}

/// The host of a URL, without user, port or brackets, in lower case.
pub fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
    let host = if let Some(v6) = hostport.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    host.to_ascii_lowercase()
}

/// Whether a `no_proxy` list covers `host`: `*`, the host itself, or a domain it is in (`example.com`, `.example.com`).
fn no_proxy_matches(list: &str, host: &str) -> bool {
    list.split(',').map(str::trim).filter(|e| !e.is_empty()).any(|e| {
        if e == "*" {
            return true;
        }
        let e = e.trim_start_matches("*.").trim_start_matches('.');
        let e = if e.starts_with('[') { e } else { e.split(':').next().unwrap_or(e) };
        let e = e.to_ascii_lowercase();
        host == e || host.ends_with(&format!(".{e}"))
    })
}

/// A proxy URL as shown: a user name and password in it are replaced by `***`.
pub fn redact(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            match rest[..end].rsplit_once('@') {
                Some((_, host)) => format!("{scheme}://***@{host}{}", &rest[end..]),
                None => url.to_string(),
            }
        }
        None => url.to_string(),
    }
}

/// Arguments that give curl the route to `url` (and nothing from a `.curlrc` or the environment).
pub fn curl_args(url: &str) -> (Route, Vec<String>) {
    let r = route(url);
    let args = match &r.proxy {
        Some(p) => vec!["--proxy".into(), p.clone()],
        None => vec!["--noproxy".into(), "*".into()],
    };
    (r, args)
}

/// Arguments that give yt-dlp the route to `url`: `--proxy ""` is its direct connection.
pub fn ytdlp_args(url: &str) -> (Route, Vec<String>) {
    let r = route(url);
    let args = vec!["--proxy".into(), r.proxy.clone().unwrap_or_default()];
    (r, args)
}

/// Prepare a command that runs another program (curl, yt-dlp): the kept-aside variables stay with this program's own
/// processes. (The standard variables are already gone from this process's environment.)
pub fn other_program(cmd: &mut Command) -> &mut Command {
    cmd.env_remove(inherited_var())
}

/// Run the child in Darwin's background band (lower CPU, disk and network priority), so it never slows a video.
pub fn background(cmd: &mut Command) -> &mut Command {
    use std::os::unix::process::CommandExt;
    // SAFETY: setpriority is async-signal-safe. PRIO_DARWIN_PROCESS (4) with PRIO_DARWIN_BG (0x1000), <sys/resource.h>.
    unsafe {
        cmd.pre_exec(|| {
            libc::setpriority(PRIO_DARWIN_PROCESS, 0, PRIO_DARWIN_BG);
            Ok(())
        })
    }
}

pub const PRIO_DARWIN_PROCESS: i32 = 4;
pub const PRIO_DARWIN_BG: i32 = 0x1000;

/// When a failure is a connection to the proxy that failed, the error says so, naming the proxy and its source: "the
/// proxy http://127.0.0.1:51208 from HTTPS_PROXY did not answer (<the tool's words>)". Otherwise None.
pub fn explain(r: &Route, text: &str) -> Option<String> {
    let p = r.proxy.as_deref()?;
    let t = text.to_ascii_lowercase();
    let host = host_of(p);
    let about_proxy = t.contains("proxy") || (!host.is_empty() && t.contains(&host));
    if !about_proxy {
        return None;
    }
    let silent = [
        "to connect",
        "couldn't connect",
        "could not connect",
        "cannot connect",
        "refused",
        "resolve",
        "timed out",
        "timeout",
        "unreachable",
        "reset",
    ]
    .iter()
    .any(|w| t.contains(w));
    let what = if silent { "did not answer" } else { "failed" };
    Some(format!("the proxy {} from {} {what} ({})", redact(p), r.from, text.trim()))
}

/// `status.network`: the route to YouTube, the setting, and the proxy variables that were set but are not followed.
pub fn status() -> Value {
    let m = mode();
    let mut v = route(STATUS_URL).to_json();
    v["setting"] = json!(m.name());
    let names: Vec<&str> = env_vars().iter().map(|(k, _)| k.as_str()).collect();
    v["environment"] = json!(names);
    v["environment_followed"] = json!(m == Mode::Env);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }
    fn no_system(_: &str) -> Result<(Option<String>, String), String> {
        Ok((None, "system settings".into()))
    }

    #[test]
    fn modes_parse_and_bad_values_are_refused() {
        assert_eq!(Mode::parse("system"), Ok(Mode::System));
        assert_eq!(Mode::parse("env"), Ok(Mode::Env));
        assert_eq!(Mode::parse("none"), Ok(Mode::None));
        assert_eq!(
            Mode::parse("socks5h://127.0.0.1:1080"),
            Ok(Mode::Url("socks5h://127.0.0.1:1080".into()))
        );
        assert!(Mode::parse("127.0.0.1:8080").is_err());
        assert!(Mode::parse("ftp://x:1").is_err());
        let e = Mode::parse("gopher://user:secret@host:1").unwrap_err();
        assert!(!e.contains("secret"), "{e}");
    }

    #[test]
    fn the_default_ignores_the_environment() {
        let dead = env(&[("HTTPS_PROXY", "http://127.0.0.1:51208"), ("NO_PROXY", "localhost")]);
        let r = decide(&Mode::System, &dead, STATUS_URL, no_system);
        assert_eq!(
            r,
            Route {
                proxy: None,
                from: "system settings".into()
            }
        );
        let r = decide(&Mode::System, &dead, STATUS_URL, |_| {
            Ok((
                Some("http://proxy.example:3128".into()),
                "system settings (PAC http://pac.example/x.pac)".into(),
            ))
        });
        assert_eq!(r.proxy.as_deref(), Some("http://proxy.example:3128"));
        let r = decide(&Mode::System, &dead, STATUS_URL, |_| {
            Err("system settings (PAC http://pac.example/x.pac): no answer".into())
        });
        assert_eq!(r.proxy, None);
        assert!(r.from.ends_with("connecting directly"), "{}", r.from);
        assert_eq!(decide(&Mode::None, &dead, STATUS_URL, no_system).proxy, None);
    }

    #[test]
    fn env_follows_curls_order_and_no_proxy() {
        let e = env(&[("ALL_PROXY", "socks5://127.0.0.1:1080"), ("HTTPS_PROXY", "127.0.0.1:51208")]);
        let r = decide(&Mode::Env, &e, STATUS_URL, no_system);
        assert_eq!(
            r,
            Route {
                proxy: Some("http://127.0.0.1:51208".into()),
                from: "HTTPS_PROXY".into()
            }
        );
        let e = env(&[("https_proxy", "http://a:1"), ("HTTPS_PROXY", "http://b:2")]);
        assert_eq!(decide(&Mode::Env, &e, STATUS_URL, no_system).from, "https_proxy");
        let e = env(&[("HTTPS_PROXY", "http://a:1"), ("NO_PROXY", "localhost,.youtube.com")]);
        let r = decide(&Mode::Env, &e, STATUS_URL, no_system);
        assert_eq!(r.proxy, None);
        assert_eq!(r.from, "NO_PROXY lists www.youtube.com");
        let e = env(&[("HTTPS_PROXY", "http://a:1"), ("no_proxy", "googlevideo.com")]);
        assert!(decide(&Mode::Env, &e, STATUS_URL, no_system).proxy.is_some());
        assert_eq!(decide(&Mode::Env, &[], STATUS_URL, no_system).proxy, None);
        // Plain HTTP: only the lower-case name, as curl does.
        let e = env(&[("HTTP_PROXY", "http://a:1")]);
        assert_eq!(decide(&Mode::Env, &e, "http://example.com/", no_system).proxy, None);
    }

    #[test]
    fn no_proxy_lists() {
        assert!(no_proxy_matches("*", "www.youtube.com"));
        assert!(no_proxy_matches("youtube.com", "www.youtube.com"));
        assert!(no_proxy_matches(" .youtube.com:443 ", "youtube.com"));
        assert!(no_proxy_matches("*.youtube.com", "www.youtube.com"));
        assert!(!no_proxy_matches("tube.com", "www.youtube.com"));
        assert!(!no_proxy_matches("", "www.youtube.com"));
    }

    #[test]
    fn hosts_and_redaction() {
        assert_eq!(host_of("https://WWW.youtube.com/watch?v=x"), "www.youtube.com");
        assert_eq!(host_of("http://user:pw@127.0.0.1:51208"), "127.0.0.1");
        assert_eq!(host_of("socks5://[::1]:1080/"), "::1");
        assert_eq!(redact("http://user:pw@proxy:8080/"), "http://***@proxy:8080/");
        assert_eq!(redact("http://proxy:8080"), "http://proxy:8080");
    }

    #[test]
    fn failures_at_the_proxy_name_it() {
        let r = Route {
            proxy: Some("http://127.0.0.1:51208".into()),
            from: "HTTPS_PROXY".into(),
        };
        let curl = "(7) Failed to connect to 127.0.0.1 port 51208 after 0 ms: Couldn't connect to server";
        assert_eq!(
            explain(&r, curl).as_deref(),
            Some(format!("the proxy http://127.0.0.1:51208 from HTTPS_PROXY did not answer ({curl})").as_str())
        );
        let ytdlp = "ERROR: Unable to download webpage: ('Unable to connect to proxy', ConnectionRefusedError(61, 'Connection refused'))";
        assert!(explain(&r, ytdlp).is_some_and(|m| m.starts_with("the proxy http://127.0.0.1:51208 from HTTPS_PROXY did not answer")));
        assert!(explain(&r, "Received HTTP code 407 from proxy after CONNECT").is_some_and(|m| m.contains(" failed (")));
        // Not about the proxy, or no proxy: left alone.
        assert_eq!(explain(&r, "HTTP Error 429: Too Many Requests"), None);
        assert_eq!(
            explain(
                &Route {
                    proxy: None,
                    from: "system settings".into()
                },
                curl
            ),
            None
        );
    }

    #[test]
    fn kept_aside_variables_round_trip() {
        let e = env(&[("HTTPS_PROXY", "http://127.0.0.1:1"), ("no_proxy", "localhost,127.0.0.1")]);
        assert_eq!(decode(&encode(&e)), e);
        assert!(decode("PATH=/bin\n").is_empty());
    }
}
