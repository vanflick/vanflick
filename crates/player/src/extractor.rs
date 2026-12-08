//! Extractor interface: turns a page URL into stream URLs. The only implementation runs yt-dlp (which uses Deno for
//! YouTube's challenges) as a separate, short-lived process, once per video, never during playback.
use crate::settings::Extractor as ExtractorSettings;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resolved {
    pub id: String,
    pub title: String,
    pub duration_s: Option<f64>,
    pub video_url: String,
    /// Separate audio stream (DASH); None when the video stream carries audio.
    pub audio_url: Option<String>,
    pub video_format: String,
    pub audio_format: Option<String>,
    pub vcodec: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub extractor_ms: u128,
    /// Peak physical footprint of the extractor process, when it could be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extractor_peak_mb: Option<f64>,
}

impl Resolved {
    /// Media GStreamer opens itself (a local file or a plain media address): no extractor, nothing known in advance.
    pub fn direct(uri: &str, title: &str) -> Resolved {
        Resolved {
            id: String::new(),
            title: title.to_string(),
            duration_s: None,
            video_url: uri.to_string(),
            audio_url: None,
            video_format: "direct".into(),
            audio_format: None,
            vcodec: String::new(),
            width: None,
            height: None,
            fps: None,
            extractor_ms: 0,
            extractor_peak_mb: None,
        }
    }

    /// When YouTube's stream addresses stop working (their `expire` parameter, seconds since 1970), if they say.
    pub fn expires_at(&self) -> Option<u64> {
        let q = self.video_url.split_once('?')?.1;
        q.split('&').find_map(|kv| kv.strip_prefix("expire=")?.parse().ok())
    }
}

pub struct Request<'a> {
    pub url: &'a str,
    /// Codec names in preference order (vp9, h264, av1), already filtered to what this Mac decodes in hardware.
    pub codecs: &'a [String],
    pub max_height: u32,
    /// Sign-in cookies (cookies.txt text) when sign-in is on.
    pub cookies: Option<&'a str>,
}

pub trait Extractor {
    fn resolve(&self, req: &Request) -> Result<Resolved, String>;
}

pub struct YtDlp<'a>(pub &'a ExtractorSettings);

/// yt-dlp vcodec prefix filter for each codec name.
pub fn codec_filter(codec: &str) -> Option<&'static str> {
    match codec {
        "vp9" => Some("[vcodec~='^(vp0?9)']"),
        "h264" => Some("[vcodec^=avc1]"),
        "av1" => Some("[vcodec^=av01]"),
        _ => None,
    }
}

/// The YouTube client yt-dlp resolves streams with when not signed in: `visionos`, one of yt-dlp's own default clients
/// (2026.12.06 uses `tv_samsung,visionos`) and one that needs no JavaScript player. Measured on 2026-12-08: stream
/// addresses from the TV client (`c=TVHTML5`) were refused with 403 for more than 10 s after they were resolved, and
/// accepted minutes later, so playback could not start; addresses from `visionos` were accepted 0.2 s after. yt-dlp
/// issue 12794 reports the same refusal for every client that needs the JavaScript player, but not for the ones that
/// do not. It offers the same VP9, H.264 and AV1 formats up to 1080p. Signed in, yt-dlp's defaults for accounts stay.
const UNSIGNED_CLIENT: &str = "youtube:player_client=visionos";

/// The format selector: each preferred codec as separate video + Opus audio over plain HTTPS, then any video + audio.
pub fn format_selector(codecs: &[String], max_height: u32) -> String {
    let mut alts: Vec<String> = codecs
        .iter()
        .filter_map(|c| codec_filter(c))
        .map(|f| format!("bv*{f}[height<={max_height}][protocol=https]+ba[acodec=opus][protocol=https]"))
        .collect();
    alts.push(format!("bv*[height<={max_height}][protocol=https]+ba[protocol=https]"));
    alts.push(format!("b[height<={max_height}][protocol=https]"));
    alts.join("/")
}

/// Only http(s) page URLs are passed on, and never as an option.
pub fn check_url(url: &str) -> Result<(), String> {
    if url.starts_with("https://") || url.starts_with("http://") {
        Ok(())
    } else {
        Err(format!("not a web address: {url}"))
    }
}

/// One finished extractor run: its JSON output, how long it took and its own peak footprint.
pub struct Run {
    pub json: Value,
    pub ms: u128,
    pub peak_mb: Option<f64>,
}

impl YtDlp<'_> {
    /// Run the extractor once with `args` (the settings' extra arguments come after them), wait for it within the time
    /// limit, and parse its JSON. `cancel` stops it early (a video started playing). `cookies` (sign-in) reach it over
    /// one end of a socket pair as its descriptor 3 (`--cookies /dev/fd/3`), never through a file; what it writes back
    /// there when it exits is read and dropped.
    pub fn run(&self, args: &[&str], cancel: Option<&AtomicBool>, cookies: Option<&str>) -> Result<Run, String> {
        let t0 = Instant::now();
        let tools = crate::locate::tools(&self.0.command);
        let exe = &tools.extractor.as_ref().map_err(String::clone)?.path;
        let mut cmd = Command::new(exe);
        cmd.env("PATH", &tools.child_path); // so yt-dlp finds Deno (locate.rs)
        let pair = match cookies {
            Some(_) => Some(UnixStream::pair().map_err(|e| format!("socket pair: {e}"))?),
            None => None,
        };
        if let Some((_, theirs)) = &pair {
            let fd = theirs.as_raw_fd();
            cmd.arg("--cookies").arg("/dev/fd/3");
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::dup2(fd, 3) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        // The settings' extra arguments go before the `--` that ends the options (after it they would be taken for
        // links), and after ours, so they can override them (a different player client, for one).
        let end = args.iter().position(|a| *a == "--").unwrap_or(args.len());
        cmd.args(&args[..end])
            .args(&self.0.args)
            .args(&args[end..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not start the extractor ({}): {e}", exe.display()))?;
        let pid = child.id() as i32;
        let cookie_t = match (pair, cookies) {
            (Some((mut ours, theirs)), Some(text)) => {
                drop(theirs); // the child holds its own copy as descriptor 3
                let text = text.to_string();
                Some(std::thread::spawn(move || {
                    let _ = ours.write_all(text.as_bytes());
                    let mut text = text;
                    // SAFETY: zero bytes are valid UTF-8; the string is dropped right after.
                    unsafe { text.as_bytes_mut().fill(0) };
                    let _ = ours.shutdown(std::net::Shutdown::Write);
                    let mut sink = [0u8; 4096];
                    while ours.read(&mut sink).is_ok_and(|n| n > 0) {}
                    sink.fill(0);
                }))
            }
            _ => None,
        };
        let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let out_t = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = out.read_to_end(&mut s);
            s
        });
        let err_t = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        });
        let deadline = t0 + Duration::from_secs(self.0.timeout_secs);
        let mut peak: u64 = 0;
        let status = loop {
            if let Some((_, p)) = crate::ffi::footprint(pid) {
                peak = peak.max(p);
            }
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if cancel.is_some_and(|c| c.load(Relaxed)) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("cancelled: a video started playing".into());
                }
                Ok(None) if Instant::now() > deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("the extractor took longer than {} s", self.0.timeout_secs));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(e.to_string()),
            }
        };
        let out = out_t.join().unwrap_or_default();
        let err = err_t.join().unwrap_or_default();
        if let Some(t) = cookie_t {
            let _ = t.join();
        }
        if !status.success() {
            let tail: String = err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no message").to_string();
            return Err(format!("the extractor failed ({status}): {tail}"));
        }
        let json: Value = serde_json::from_slice(&out).map_err(|e| format!("extractor output is not JSON: {e}"))?;
        Ok(Run {
            json,
            ms: t0.elapsed().as_millis(),
            peak_mb: (peak > 0).then(|| peak as f64 / 1_048_576.0),
        })
    }

    /// Search YouTube for `query` and return up to `limit` videos (titles and channels only, no stream addresses).
    pub fn search(&self, query: &str, limit: u32, cancel: Option<&AtomicBool>) -> Result<(Vec<SearchResult>, Run), String> {
        let q = query.trim();
        if q.is_empty() {
            return Err("search needs a query".into());
        }
        let term = format!("ytsearch{}:{q}", limit.clamp(1, MAX_RESULTS));
        let mut run = self.run(&["--no-warnings", "--flat-playlist", "-J", "--", &term], cancel, None)?;
        let results = parse_search(&run.json);
        run.json = Value::Null;
        Ok((results, run))
    }
}

pub const MAX_RESULTS: u32 = 50;

impl YtDlp<'_> {
    /// The videos of an account list (history, Watch Later) with the sign-in cookies, newest first, at most `limit`.
    pub fn account_list(
        &self,
        url: &str,
        limit: u32,
        cookies: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<(Vec<SearchResult>, Run), String> {
        check_url(url)?;
        let items = format!("1:{}", limit.clamp(1, MAX_RESULTS));
        let args = ["--no-warnings", "--flat-playlist", "-J", "--playlist-items", &items, "--", url];
        let mut run = self.run(&args, cancel, Some(cookies))?;
        let results = parse_search(&run.json);
        run.json = Value::Null;
        Ok((results, run))
    }
}

/// One search result.
#[derive(Debug, Clone, Serialize)]
pub struct SearchResult {
    pub id: String,
    pub title: String,
    pub channel: Option<String>,
    pub channel_id: Option<String>,
    pub duration_s: Option<f64>,
    pub views: Option<u64>,
    pub live: bool,
    /// A plain watch link rebuilt from the id, ready for `play`.
    pub url: String,
}

/// Videos out of yt-dlp's flat search playlist; entries that are not videos (channels, playlists) are skipped.
pub fn parse_search(info: &Value) -> Vec<SearchResult> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    info.get("entries")
        .and_then(Value::as_array)
        .map(|es| {
            es.iter()
                .filter_map(|e| {
                    let id = s(e, "id")?;
                    let url = crate::link::canonical(&format!("https://www.youtube.com/watch?v={id}"))?;
                    Some(SearchResult {
                        title: s(e, "title").unwrap_or_default(),
                        channel: s(e, "channel").or_else(|| s(e, "uploader")),
                        channel_id: s(e, "channel_id"),
                        duration_s: e.get("duration").and_then(Value::as_f64),
                        views: e.get("view_count").and_then(Value::as_u64),
                        live: s(e, "live_status").is_some_and(|l| l == "is_live"),
                        id,
                        url,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Extractor for YtDlp<'_> {
    fn resolve(&self, req: &Request) -> Result<Resolved, String> {
        check_url(req.url)?;
        let selector = format_selector(req.codecs, req.max_height);
        let mut args = vec!["--no-warnings", "--no-playlist", "-J", "-f", &selector];
        if req.cookies.is_some() {
            args.push("--mark-watched"); // signed in: the view goes into the account's history
        } else {
            args.extend(["--extractor-args", UNSIGNED_CLIENT]);
        }
        args.extend(["--", req.url]);
        let run = self.run(&args, None, req.cookies)?;
        let mut r = parse(&run.json)?;
        r.extractor_ms = run.ms;
        r.extractor_peak_mb = run.peak_mb;
        Ok(r)
    }
}

/// Pick the stream URLs out of yt-dlp's JSON (`requested_formats` for video + audio, else the single format).
pub fn parse(info: &Value) -> Result<Resolved, String> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let (video, audio) = match info.get("requested_formats").and_then(Value::as_array) {
        Some(rf) if !rf.is_empty() => {
            let v = rf
                .iter()
                .find(|f| s(f, "vcodec").is_some_and(|c| c != "none"))
                .ok_or("no video stream chosen")?;
            let a = rf
                .iter()
                .find(|f| s(f, "vcodec").as_deref() == Some("none") && s(f, "acodec").is_some_and(|c| c != "none"));
            (v.clone(), a.cloned())
        }
        _ => (info.clone(), None),
    };
    let video_url = s(&video, "url").ok_or("the chosen video format has no URL")?;
    Ok(Resolved {
        id: s(info, "id").unwrap_or_default(),
        title: s(info, "title").unwrap_or_default(),
        duration_s: info.get("duration").and_then(Value::as_f64),
        video_url,
        audio_url: audio.as_ref().and_then(|a| s(a, "url")),
        video_format: s(&video, "format_id").unwrap_or_default(),
        audio_format: audio.as_ref().and_then(|a| s(a, "format_id")),
        vcodec: s(&video, "vcodec").unwrap_or_default(),
        width: video.get("width").and_then(Value::as_u64).map(|v| v as u32),
        height: video.get("height").and_then(Value::as_u64).map(|v| v as u32),
        fps: video.get("fps").and_then(Value::as_f64),
        extractor_ms: 0,
        extractor_peak_mb: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_follows_codec_order_and_falls_back() {
        let sel = format_selector(&["vp9".into(), "h264".into()], 1080);
        let parts: Vec<&str> = sel.split('/').collect();
        assert!(parts[0].contains("vp0?9") && parts[0].contains("height<=1080"));
        assert!(parts[1].contains("avc1"));
        assert!(parts.last().unwrap().starts_with("b["));
    }

    #[test]
    fn parses_dash_pair_and_single_stream() {
        let j: Value = serde_json::json!({"id":"x","title":"T","duration":10.0,"requested_formats":[
            {"format_id":"303","vcodec":"vp09.00.51.08","acodec":"none","url":"https://v.example.com/v","width":1920,"height":1080,"fps":60.0},
            {"format_id":"251","vcodec":"none","acodec":"opus","url":"https://v.example.com/a"}]});
        let r = parse(&j).unwrap();
        assert_eq!(
            (r.video_format.as_str(), r.audio_format.as_deref(), r.height),
            ("303", Some("251"), Some(1080))
        );
        let single: Value =
            serde_json::json!({"id":"y","title":"S","format_id":"18","vcodec":"avc1","acodec":"mp4a","url":"https://v.example.com/s"});
        let r = parse(&single).unwrap();
        assert!(r.audio_url.is_none());
    }

    #[test]
    fn reads_when_stream_addresses_expire() {
        let mut r = Resolved::direct("https://rr1.example.com/videoplayback?expire=1796600000&ip=x", "t");
        assert_eq!(r.expires_at(), Some(1_796_600_000));
        r.video_url = "file:///tmp/a.webm".into();
        assert_eq!(r.expires_at(), None);
    }

    #[test]
    fn search_keeps_videos_and_rebuilds_links() {
        let j: Value = serde_json::json!({"entries": [
            {"id": "aqz-KE-bpKQ", "title": "Big Buck Bunny", "channel": "Blender", "channel_id": "UCSMOQeBJ2RAnuFungnQOxLg", "duration": 635.0, "view_count": 5},
            {"id": "UCSMOQeBJ2RAnuFungnQOxLg", "title": "a channel", "_type": "url"},
            {"title": "no id"}]});
        let r = parse_search(&j);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].url, "https://www.youtube.com/watch?v=aqz-KE-bpKQ");
        assert_eq!((r[0].channel.as_deref(), r[0].views), (Some("Blender"), Some(5)));
    }

    #[test]
    fn refuses_non_web_addresses() {
        assert!(check_url("--exec=rm").is_err());
        assert!(check_url("file:///etc/passwd").is_err());
        assert!(check_url("https://www.youtube.com/watch?v=x").is_ok());
    }
}
