//! Extractor interface: turns a page URL into stream URLs. The only implementation runs yt-dlp (which uses Deno for
//! YouTube's challenges) as a separate, short-lived process, once per video, never during playback.
use crate::settings::Extractor as ExtractorSettings;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;
use std::process::{Command, Stdio};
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

impl Extractor for YtDlp<'_> {
    fn resolve(&self, req: &Request) -> Result<Resolved, String> {
        check_url(req.url)?;
        let t0 = Instant::now();
        let mut cmd = Command::new(&self.0.command);
        cmd.args([
            "--no-warnings",
            "--no-playlist",
            "-J",
            "-f",
            &format_selector(req.codecs, req.max_height),
        ])
        .args(&self.0.args)
        .arg("--")
        .arg(req.url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not start the extractor ({}): {e}", self.0.command))?;
        let pid = child.id() as i32;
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
        if !status.success() {
            let tail: String = err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no message").to_string();
            return Err(format!("the extractor failed ({status}): {tail}"));
        }
        let info: Value = serde_json::from_slice(&out).map_err(|e| format!("extractor output is not JSON: {e}"))?;
        let mut r = parse(&info)?;
        r.extractor_ms = t0.elapsed().as_millis();
        r.extractor_peak_mb = (peak > 0).then(|| peak as f64 / 1_048_576.0);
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
    fn refuses_non_web_addresses() {
        assert!(check_url("--exec=rm").is_err());
        assert!(check_url("file:///etc/passwd").is_err());
        assert!(check_url("https://www.youtube.com/watch?v=x").is_ok());
    }
}
