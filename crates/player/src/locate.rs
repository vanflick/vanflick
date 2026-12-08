//! Finding the extractor (yt-dlp) and its JavaScript runtime (Deno). The extractor, in this order: an absolute
//! `extractor.command`, as given; the app's own copy (ytdlp.rs), when the command is the default and self-update is
//! not off; then the bare name, looked up as below. An app started by macOS (Dock, Finder, Spotlight,
//! login) gets only `/usr/bin:/bin:/usr/sbin:/sbin` as its PATH, where neither is installed, so a bare name is looked
//! up in this order: the process PATH, the usual install folders, then the user's login-shell PATH (read once, with a
//! short time limit, the way editors fix a GUI app's PATH). An absolute `extractor.command` is used as given.
//!
//! The result is kept for the life of the process once both are found. The extractor runs with a PATH that adds the folders of both, because
//! yt-dlp finds Deno through PATH: on macOS its `_find_exe` returns the bare name `deno` (yt_dlp/utils/_jsruntime.py).
use serde_json::{Value, json};
use std::cell::OnceCell;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Where yt-dlp and Deno are usually installed on a Mac (Homebrew on Apple silicon and Intel, user installs, MacPorts,
/// Deno's own installer). `~` is the home folder.
pub const INSTALL_DIRS: &[&str] = &[
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "~/.local/bin",
    "/opt/local/bin",
    "~/.deno/bin",
];
/// The PATH a process started by macOS gets, used when PATH is not set at all.
const BASE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// How long reading the login shell's PATH may take.
const LOGIN_SHELL_LIMIT: Duration = Duration::from_secs(3);

/// How the app's own copy of yt-dlp is named in `Found::via`.
pub const OWN_COPY: &str = "own copy";

/// A program found, and how.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub path: PathBuf,
    /// "setting" (an absolute extractor.command), "own copy", "PATH", "install folder" or "login shell".
    pub via: &'static str,
}

#[derive(Debug, Clone)]
pub struct Tools {
    pub extractor: Result<Found, String>,
    /// None when Deno was not found; yt-dlp then has no JavaScript runtime and YouTube extraction degrades.
    pub deno: Option<Found>,
    /// The PATH the extractor runs with: this process's PATH plus the folders of the extractor and Deno.
    pub child_path: OsString,
}

impl Tools {
    pub fn to_json(&self) -> Value {
        let path = |f: Option<&Found>| f.map(|f| f.path.display().to_string());
        let (e, d) = (self.extractor.as_ref().ok(), self.deno.as_ref());
        json!({
            "extractor": path(e), "extractor_found_by": e.map(|f| f.via), "extractor_error": self.extractor.as_ref().err(),
            "deno": path(d), "deno_found_by": d.map(|f| f.via),
        })
    }
}

/// What the lookup sees: the process PATH, the home folder, and a way to read the login shell's PATH (asked at most
/// once, and only when the earlier places do not have a program).
pub struct Env<'a> {
    pub path: Option<OsString>,
    pub home: PathBuf,
    pub read_login_path: &'a dyn Fn() -> Option<OsString>,
    login_path: OnceCell<Option<OsString>>,
}

impl<'a> Env<'a> {
    pub fn new(path: Option<OsString>, home: PathBuf, read_login_path: &'a dyn Fn() -> Option<OsString>) -> Self {
        Env {
            path: path.filter(|p| !p.is_empty()),
            home,
            read_login_path,
            login_path: OnceCell::new(),
        }
    }

    fn login_path(&self) -> Option<&OsStr> {
        self.login_path.get_or_init(|| (self.read_login_path)()).as_deref()
    }

    fn expand(&self, p: &str) -> PathBuf {
        match p.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None => PathBuf::from(p),
        }
    }
}

fn executable(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// A bare program name, in PATH, the install folders, then the login shell's PATH. Err says where it looked.
pub fn find_bare(name: &str, env: &Env) -> Result<Found, String> {
    let in_dirs = |path: &OsStr| std::env::split_paths(path).map(|d| d.join(name)).find(|p| executable(p));
    if let Some(p) = env.path.as_deref().and_then(in_dirs) {
        return Ok(Found { path: p, via: "PATH" });
    }
    if let Some(p) = INSTALL_DIRS.iter().map(|d| env.expand(d).join(name)).find(|p| executable(p)) {
        return Ok(Found {
            path: p,
            via: "install folder",
        });
    }
    if let Some(p) = env.login_path().and_then(in_dirs) {
        return Ok(Found {
            path: p,
            via: "login shell",
        });
    }
    let show = |p: Option<&OsStr>| p.map_or("not set".to_string(), |p| p.to_string_lossy().into_owned());
    Err(format!(
        "looked in PATH ({}), in {} and in the login shell's PATH ({})",
        show(env.path.as_deref()),
        INSTALL_DIRS.join(", "),
        env.login_path()
            .map_or("could not be read".to_string(), |p| p.to_string_lossy().into_owned())
    ))
}

/// The extractor from `extractor.command`: a path (absolute, or starting with `~/`) is used as given, a bare name is
/// looked up.
pub fn find_extractor(command: &str, env: &Env) -> Result<Found, String> {
    let command = command.trim();
    let fix = format!(
        "install yt-dlp, or set extractor.command to its full path in the settings (`{} config path` shows the folder)",
        crate::brand::COMMAND
    );
    if command.is_empty() {
        return Err(format!("extractor.command is empty: {fix}"));
    }
    if command.contains('/') {
        let p = env.expand(command);
        return if executable(&p) {
            Ok(Found { path: p, via: "setting" })
        } else {
            Err(format!(
                "extractor.command is {}, which is not an executable file: {fix}",
                p.display()
            ))
        };
    }
    find_bare(command, env).map_err(|where_| format!("could not find the extractor ({command}): {where_}; {fix}"))
}

/// `own`: the app's own copy of yt-dlp, passed only when the settings use it (the default command), so an absolute
/// `extractor.command` still wins and the PATH search is the fallback.
pub fn locate(command: &str, own: Option<&Path>, env: &Env) -> Tools {
    let extractor = match own {
        Some(p) => Ok(Found {
            path: p.to_path_buf(),
            via: OWN_COPY,
        }),
        None => find_extractor(command, env),
    };
    let deno = find_bare("deno", env).ok();
    let base = env.path.clone().unwrap_or_else(|| BASE_PATH.into());
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&base).collect();
    for f in [extractor.as_ref().ok(), deno.as_ref()].into_iter().flatten() {
        if let Some(d) = f.path.parent()
            && !dirs.iter().any(|x| x == d)
        {
            dirs.push(d.to_path_buf());
        }
    }
    let child_path = std::env::join_paths(&dirs).unwrap_or(base);
    Tools {
        extractor,
        deno,
        child_path,
    }
}

static TOOLS: Mutex<Option<Arc<Tools>>> = Mutex::new(None);

/// The extractor and Deno for this process, found on the first call and kept once both are found (the settings do not
/// change while a process runs). While one is missing, each call looks again, so installing it needs no restart. The
/// own copy is checked on every call (one file check): the first start uses the fallback while the copy downloads,
/// and switches to the copy once it is there.
pub fn tools(s: &crate::settings::Extractor) -> Arc<Tools> {
    let own = crate::ytdlp::own_exe(s);
    let mut kept = TOOLS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = kept.as_ref()
        && t.extractor.as_ref().is_ok_and(|f| f.via == OWN_COPY) == own.is_some()
    {
        return t.clone();
    }
    let read = login_shell_path;
    let env = Env::new(std::env::var_os("PATH"), crate::settings::home(), &read);
    let t = Arc::new(locate(&s.command, own.as_deref(), &env));
    if t.extractor.is_ok() && t.deno.is_some() {
        *kept = Some(t.clone());
    }
    t
}

/// The user's login shell: $SHELL, else the account's shell, else zsh (the macOS default).
fn login_shell() -> PathBuf {
    if let Some(s) = std::env::var_os("SHELL").filter(|s| !s.is_empty()) {
        return PathBuf::from(s);
    }
    // SAFETY: getpwuid returns a pointer into static storage or null; the shell string is copied out at once.
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_shell.is_null() {
            let s = std::ffi::CStr::from_ptr((*pw).pw_shell).to_string_lossy().into_owned();
            if !s.is_empty() {
                return PathBuf::from(s);
            }
        }
    }
    PathBuf::from("/bin/zsh")
}

const MARK: &str = "_LOGIN_PATH_";

/// The PATH an interactive login shell sets up (its profile and rc files), within `LOGIN_SHELL_LIMIT`. The shell runs in
/// its own process group with no input, and the whole group is killed when it takes too long.
pub fn login_shell_path() -> Option<OsString> {
    let script = format!("printf '%s%s%s' '{MARK}' \"$PATH\" '{MARK}'");
    let mut child = Command::new(login_shell())
        .args(["-i", "-l", "-c", &script])
        .current_dir(crate::settings::home())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let pid = child.id() as i32;
    let mut out = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = out.read_to_end(&mut s);
        let _ = tx.send(s);
    });
    let deadline = Instant::now() + LOGIN_SHELL_LIMIT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                // SAFETY: signals the shell's own process group (it was started as the group's leader).
                unsafe { libc::killpg(pid, libc::SIGKILL) };
                let _ = child.wait();
                return None;
            }
        }
    }
    // Something the shell left running may still hold the pipe open: wait only a little for the output.
    let out = rx.recv_timeout(Duration::from_millis(500)).ok()?;
    parse_marked(&String::from_utf8_lossy(&out)).map(OsString::from)
}

/// The PATH between the two marks (an interactive shell may print other things around it).
fn parse_marked(out: &str) -> Option<String> {
    let rest = &out[out.find(MARK)? + MARK.len()..];
    let path = &rest[..rest.find(MARK)?];
    (!path.is_empty()).then(|| path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("locate-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn program(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    const MINIMAL: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
    // A name no real install folder has, so the tests do not depend on what this computer has installed.
    const NAME: &str = "locate-test-extractor";

    #[test]
    fn minimal_path_falls_back_to_install_folders_then_login_shell() {
        let home = tmpdir("fallback");
        let none = || None;
        // Under the PATH macOS gives an app, a program in an install folder (here ~/.local/bin) is found there.
        let p = program(&home.join(".local/bin"), NAME);
        let env = Env::new(Some(MINIMAL.into()), home.clone(), &none);
        assert_eq!(
            find_bare(NAME, &env).unwrap(),
            Found {
                path: p.clone(),
                via: "install folder"
            }
        );
        // Not in any install folder: the login shell's PATH has it.
        std::fs::remove_file(&p).unwrap();
        let elsewhere = home.join("tools/bin");
        let q = program(&elsewhere, NAME);
        let login = move || Some(OsString::from(format!("/usr/bin:{}", elsewhere.display())));
        let env = Env::new(Some(MINIMAL.into()), home.clone(), &login);
        assert_eq!(
            find_bare(NAME, &env).unwrap(),
            Found {
                path: q,
                via: "login shell"
            }
        );
    }

    #[test]
    fn process_path_wins_and_login_shell_is_read_only_when_needed() {
        let home = tmpdir("order");
        let first = home.join("first");
        let p = program(&first, NAME);
        program(&home.join(".local/bin"), NAME);
        let asked = std::cell::Cell::new(0);
        let login = || {
            asked.set(asked.get() + 1);
            None
        };
        let env = Env::new(Some(format!("{MINIMAL}:{}", first.display()).into()), home.clone(), &login);
        assert_eq!(find_bare(NAME, &env).unwrap(), Found { path: p, via: "PATH" });
        assert_eq!(asked.get(), 0, "the login shell is not started when PATH has the program");
        let _ = find_bare("locate-test-missing", &env);
        let _ = find_bare("locate-test-missing-too", &env);
        assert_eq!(asked.get(), 1, "the login shell is read at most once");
    }

    #[test]
    fn absolute_setting_is_used_as_given() {
        let home = tmpdir("setting");
        let p = program(&home.join("custom"), "yt-dlp");
        let none = || None;
        let env = Env::new(Some(MINIMAL.into()), home.clone(), &none);
        let cmd = p.display().to_string();
        assert_eq!(find_extractor(&cmd, &env).unwrap(), Found { path: p, via: "setting" });
        assert_eq!(find_extractor("~/custom/yt-dlp", &env).unwrap().via, "setting");
        let e = find_extractor("/nonexistent/yt-dlp", &env).unwrap_err();
        assert!(e.contains("extractor.command") && e.contains("not an executable"), "{e}");
    }

    #[test]
    fn not_found_says_where_it_looked_and_names_the_setting() {
        let home = tmpdir("missing");
        let none = || None;
        let env = Env::new(Some(MINIMAL.into()), home, &none);
        let e = find_extractor("locate-test-missing", &env).unwrap_err();
        for part in [
            MINIMAL,
            "/opt/homebrew/bin",
            "~/.local/bin",
            "login shell",
            "could not be read",
            "extractor.command",
        ] {
            assert!(e.contains(part), "{part} missing from: {e}");
        }
    }

    #[test]
    fn child_path_adds_the_folders_of_both_programs() {
        let home = tmpdir("child");
        let none = || None;
        let x = program(&home.join(".local/bin"), NAME);
        let env = Env::new(None, home.clone(), &none);
        let t = locate(NAME, None, &env);
        assert_eq!(t.extractor.unwrap().path, x);
        let dirs: Vec<PathBuf> = std::env::split_paths(&t.child_path).collect();
        assert_eq!(dirs[0], PathBuf::from("/usr/bin"), "an unset PATH starts from the system folders");
        assert!(dirs.contains(&home.join(".local/bin")));
        if let Some(d) = &t.deno {
            assert!(dirs.contains(&d.path.parent().unwrap().to_path_buf()));
        }
        assert_eq!(dirs.iter().filter(|d| **d == home.join(".local/bin")).count(), 1, "no folder twice");
    }

    #[test]
    fn setting_path_wins_then_own_copy_then_path_search() {
        let home = tmpdir("order-own");
        let none = || None;
        let own = program(&home.join("data/current"), "yt-dlp_macos");
        let other = program(&home.join(".local/bin"), NAME);
        let env = Env::new(Some(MINIMAL.into()), home.clone(), &none);
        let t = locate(NAME, Some(&own), &env);
        assert_eq!(
            t.extractor.unwrap(),
            Found {
                path: own.clone(),
                via: OWN_COPY
            }
        );
        let t = locate(NAME, None, &env);
        assert_eq!(
            t.extractor.unwrap(),
            Found {
                path: other,
                via: "install folder"
            }
        );
        let custom = program(&home.join("custom"), "yt-dlp");
        // The caller passes no own copy for an absolute extractor.command (ytdlp::wanted), so the setting is used.
        let t = locate(&custom.display().to_string(), None, &env);
        assert_eq!(t.extractor.unwrap().via, "setting");
    }

    #[test]
    fn reads_the_path_between_the_marks() {
        assert_eq!(parse_marked(&format!("welcome\n{MARK}/a:/b{MARK}\nbye")).as_deref(), Some("/a:/b"));
        assert_eq!(parse_marked("no marks"), None);
        assert_eq!(parse_marked(&format!("{MARK}{MARK}")), None);
    }
}
