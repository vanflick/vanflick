//! The control protocol: JSON-RPC 2.0, one JSON object per line, on a Unix socket only the user can open. The GUI host
//! serves it; the CLI and the MCP adapter are clients. `schema()` is the single machine-readable description that the
//! CLI prints, the MCP adapter turns into tools, and docs/schema.json mirrors (checked by a test).
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const PROTOCOL_VERSION: u32 = 1;

pub fn socket_path(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return p.to_path_buf();
    }
    if let Some(p) = std::env::var_os(crate::brand::env_var("SOCKET")).filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    // The per-user temporary folder ($TMPDIR on macOS) is private to the user.
    std::env::temp_dir().join(format!("{}.sock", crate::brand::BUNDLE_ID))
}

fn status_schema() -> Value {
    let mut v = json!({
        "type": "object",
        "required": ["state", "pid"],
        "properties": {
            "state": {"enum": ["idle", "resolving", "loading", "playing", "stalled", "paused", "ended", "error"], "description": "stalled: playing, but no frame has been shown for player.stall_after_s seconds (see stall)."},
            "error": {"type": ["string", "null"]},
            "no_account": {"type": ["string", "null"], "description": "Sign-in is on, but this video was asked for without the account, and why (nobody is signed in, macOS did not give the cookie, the sign-in has expired, or YouTube refused the streams to the account), or YouTube did not take the view into the history. Also in the line under the video's title."},
            "resume_s": {"type": ["number", "null"], "description": "The player process died: resume or toggle (Space in the video's window) plays the video again from this position. Null otherwise."},
            "url": {"type": ["string", "null"]},
            "title": {"type": ["string", "null"]},
            "video_id": {"type": ["string", "null"]},
            "position_s": {"type": ["number", "null"]},
            "duration_s": {"type": ["number", "null"]},
            "volume": {"type": "number"},
            "muted": {"type": "boolean"},
            "stream": {"type": ["object", "null"], "description": "Chosen formats: codec, format ids, size, fps, extractor time and peak memory; and the sound track that plays.",
                "properties": {
                    "audio_language": {"type": ["string", "null"], "description": "Language of the playing sound track (en-US), when YouTube says it."},
                    "audio_original": {"type": ["boolean", "null"], "description": "true: the original track; false: a dub, although the video marks an original; null: the video marks no track as the original (most videos have one track)."},
                    "audio_tracks": {"type": "array", "description": "The languages this video's sound comes in, the original first (audio_language chooses one).", "items": audio_track_schema()},
                    "audio_chosen": {"type": ["string", "null"], "description": "The language chosen for this video; null: none, so the original goes first."},
                    "notice": {"type": ["string", "null"], "description": "What the window says about the sound: the original comes only with a lower resolution, or a dub plays although nobody chose it."}}},
            "buffering": {"type": "boolean", "description": "Paused by itself while the network queue refills."},
            "hardware_decoder": {"type": "boolean"},
            "decoders": {"type": "array", "items": {"type": "string"}},
            "frames": {"type": ["object", "null"], "description": "enqueued, displayed, dropped, optimized (Apple's direct compositing), late, copied, zero_copy."},
            "audio": {"type": ["object", "null"], "description": "What the audio sink receives: sink (its element, osxaudiosink on a Mac), device (the output device it opened: the Core Audio device id, the system's default output unless set), format (sample format), buffers (taken so far), level_db (peak level of the last full second in dBFS, after the volume and mute; null when none yet or digital silence), volume, muted, device_name (the output device's name as Sound settings shows it), output_changes and last_output_change (the sound follows the system's default output: when it changes, the audio sink alone moves to the new device, or else the stream restarts at its position; from, to, name, unix_s, how: moved or restarted, open_ms: opening the new device while the old one still played, gap_ms: from the swap until the new device took its first buffer), and silent: after 5 s of playback, why nothing would be heard (muted, volume is 0, no audio stream, no audio buffers reach the sink, no signal in the audio), else null. The player also writes one line to player.log after 5 s of each video: \"sound: ...\" or \"no sound: <why>; ...\"."},
            "stall": {"type": ["object", "null"], "description": "While stalled: for_s (seconds since the last frame), position_s (when it stopped), whether the position, audio, frames handed to the layer and the layer's clock still advance, signal (which counter stopped: enqueued, no frame reached the display layer; shown, the layer showed none of the frames it was given), and diagnostics read when it began (pull thread, clocks, layer, buffering, last QoS message, queue levels).",
                "properties": {
                    "for_s": {"type": "number"}, "position_s": {"type": ["number", "null"]},
                    "position_advancing": {"type": "boolean"}, "audio_advancing": {"type": "boolean"},
                    "enqueued_advancing": {"type": "boolean"}, "layer_clock_advancing": {"type": "boolean"},
                    "signal": {"enum": ["enqueued", "shown"]}, "diagnostics": {"type": ["object", "null"]}}},
            "stalls": {"type": "integer", "description": "Stalls that ended during this video."},
            "last_stall": {"type": ["object", "null"], "description": "The last stall that ended: the stall fields at its end, ended_unix_s, and resumed (frames came back, or playback was paused or stopped)."},
            "recoveries": {"type": "integer", "description": "Freezes the player recovered from during this video: the display layer stopped taking frames and was flushed or replaced; the pipeline clock stood still while playing and frames were timed by the layer's clock instead; or the pipeline lost its clock and a new one was selected (pause and play); or the server refused the stream before the first frame and the same addresses were asked again after a pause (one recovery per retry). Each is also a line in player.log."},
            "last_recovery": {"type": ["object", "null"], "description": "The last recovery: kind (layer_flush, layer_replace, clock, clock_lost, start_refused or stream_refused), trigger (pull_thread, watchdog after a stall, or pipeline), unix_s, position_s, and for the layer: running_time_s, last_frame_s, the layer's state before (ready, failed, requires_flush, error, clock_s), gap_s (seconds the picture stood still, from the last frame before to the first after), first_frame_after_s and skipped_late_frames; for the clock: clock_running_s (the running time where it stood, negative behind its base time), clock (name, time_s, base_time_s), layer_clock_s, and once it moved again moved_again_after_s and layer_jump_s (how far the layer's clock was ahead of it, so how long the picture waited for the sound); for a lost clock: clock, source (the element that lost it) and restarted_clock (paused and played to select a new one; false while paused or buffering, when the next play does it); for a refused start: error, source (the element refused), attempt, pause_s and since_first_refusal_s; for a stream refused longer: refused (sound or picture), error, went_on_with (another_stream: the same one from another client in the same answer; new_addresses: a new answer from YouTube), video_format and audio_format.",
                "properties": {
                    "kind": {"enum": ["layer_flush", "layer_replace", "clock", "clock_lost", "start_refused"]}, "trigger": {"enum": ["pull_thread", "watchdog", "pipeline"]},
                    "unix_s": {"type": "integer"}, "position_s": {"type": ["number", "null"]}, "gap_s": {"type": ["number", "null"]}}},
            "memory": {"type": "object", "description": "The app process: footprint_mb now and peak_mb (lifetime peak physical footprint); player: the same for the player process while a video is loaded."},
            "located": {"type": "object", "description": "The extractor and Deno as the app found them (at start-up, kept once both are found; looked up again while one is missing): an absolute extractor.command as given, else the app's own copy of yt-dlp (checked on every lookup) when extractor.command is the default and extractor.update is not off, else a bare name in PATH, the usual install folders (/opt/homebrew/bin, /usr/local/bin, ~/.local/bin, /opt/local/bin, ~/.deno/bin), then the login shell's PATH. The extractor runs with a PATH that adds both folders.",
                "properties": {
                    "extractor": {"type": ["string", "null"]}, "extractor_found_by": {"enum": ["setting", "own copy", "PATH", "install folder", "login shell", null]},
                    "extractor_error": {"type": ["string", "null"], "description": "Where it looked and the setting to set, when the extractor was not found."},
                    "deno": {"type": ["string", "null"]}, "deno_found_by": {"enum": ["PATH", "install folder", "login shell", null]}}},
            "network": {"type": "object", "description": "The proxy the app's connections use (docs/network.md): proxy (its URL, a user name and password in it shown as ***; null for a direct connection) and from (where that came from: \"system settings\", \"system settings (PAC <address>)\", the environment variable such as HTTPS_PROXY, \"network.proxy\", \"network.proxy = \\\"none\\\"\", or why there is none), for YouTube's address; setting (network.proxy: system, env, none or the URL); environment (the names of the proxy variables the app was started with, which reach no connection unless setting is env) and environment_followed. Search, the extractor, its updates and the video streams all get this route explicitly; a failed connection to the proxy is reported as \"the proxy <URL> from <source> did not answer (...)\".",
                "properties": {
                    "proxy": {"type": ["string", "null"]}, "from": {"type": "string"}, "setting": {"type": "string"},
                    "environment": {"type": "array", "items": {"type": "string"}}, "environment_followed": {"type": "boolean"}}},
            "pid": {"type": "integer", "description": "The app process."},
            "player_pid": {"type": "integer", "description": "The player process, which exists only while a video is loaded."},
            "window_on_screen": {"type": "boolean", "description": "Some part of the window is visible (not covered, minimised, or behind a locked or sleeping screen)."},
            "window_id": {"type": ["integer", "null"], "description": "The window's number while it is on screen (screencapture -l <id> captures only this window)."}
        }
    });
    v["properties"]["sound"] = json!({"enum": ["on", "off", "no_track", null], "description": "The sign over the picture: off, muted or volume 0 (a click on it turns the sound on); no_track, the video has no sound; null, not known yet."});
    v["properties"]["yt_dlp"] = yt_dlp_schema();
    v["properties"]["options"] = options_schema();
    v["properties"]["sync"] = sync_schema();
    v["properties"]["loaded"] = json!({"type": ["object", "null"], "description": "The part of the video around the position that is loaded, sound and picture, so a jump inside it asks the server for nothing (docs/jumps.md): from_s and to_s, and files_mb, the size of the temporary files that hold it. Worked out from the bytes: in a WebM it is an estimate in between the start, the position and the end.",
        "properties": {"from_s": {"type": "number"}, "to_s": {"type": "number"}, "files_mb": {"type": "number"}}});
    v["properties"]["last_seek"] = json!({"type": ["object", "null"], "description": "The last seek of this video: to_s, exact (false: to the keyframe before, for a longer jump in a picture above 1080p), and picture_ms, the time until its first picture was handed to the display (null while it is under way).",
        "properties": {"to_s": {"type": "number"}, "exact": {"type": "boolean"}, "picture_ms": {"type": ["number", "null"]}, "count": {"type": "integer", "description": "Seeks since the stream was last started."}}});
    v
}

/// `status.sync` (its own value, as yt_dlp above).
fn sync_schema() -> Value {
    json!({"type": ["object", "null"], "description": "Where the sound is against the picture while playing (docs/sync.md): sound_late_ms (how much later the sound is heard than its picture is shown; negative: earlier; near 0 when in step), which is content_ms + output_delay_ms - picture_delay_ms: content_ms (the two play different parts of the video, as after a seek that reached only one of them), output_delay_ms (the output device's own delay as Core Audio reports it, device plus stream latency: 150 to 300 ms on Bluetooth headphones), picture_delay_ms (how far the display layer's clock is held behind the pipeline's to make up for it); sound_rate and picture_rate (the speeds the two are played at) and clock (the pipeline's clock; another one than the audio sink's own, GstAudioSinkClock, lets the sound wander up to 20 ms). Null without both sound and picture, and while not playing. The player writes a line to player.log when it settles and when it changes: \"sync: the sound is ... ms from the picture; ...\". A device that reports a wrong delay is not noticed: nothing here hears the sound.",
        "properties": {
            "sound_late_ms": {"type": "number"}, "content_ms": {"type": "number"}, "output_delay_ms": {"type": "number"},
            "picture_delay_ms": {"type": "number"}, "sound_rate": {"type": "number"}, "picture_rate": {"type": "number"},
            "clock": {"type": "string"}}})
}

fn audio_track_schema() -> Value {
    json!({"type": "object", "properties": {
        "language": {"type": "string", "description": "The code audio_language takes: en-US; a described track's ends in -desc."},
        "name": {"type": "string", "description": "In this Mac's language."},
        "kind": {"enum": ["original", "dubbed", "described", null], "description": "null: the video marks no track as the original, so whether this is a dub is not known."},
        "playing": {"type": "boolean"}}})
}

/// The `audio_language` method.
/// The `jump` method (its own value, as options).
fn jump_method(status: Value) -> Value {
    json!({"name": "jump", "summary": "Jump forward or back by the chosen step (options.jump_step_s), as ] and [ do in the video window. Calls less than a second apart add up to one target, with few seeks; the picture says how far (+30 s). It stops at the start and the end; a paused video stays paused.",
        "cli": "jump forward|back [--by <seconds>]",
        "params": {"type": "object", "additionalProperties": false, "required": ["direction"], "properties": {
            "direction": {"enum": ["forward", "back"]},
            "by_s": {"type": "number", "exclusiveMinimum": 0, "maximum": 86400, "description": "Seconds, instead of the chosen step."},
            "held": {"type": "boolean", "description": "From a key that is held down: counted about six times a second at most."}}},
        "result": status})
}

fn audio_language_method(status: Value) -> Value {
    json!({"name": "audio_language", "summary": "The language of this video's sound (the Playback menu's Audio Language): choose one of status.stream.audio_tracks, or original. It switches at the current position, from the streams already listed (no request to YouTube), and holds for this video: other qualities, seeks and restarts keep it. The next video starts in its original language. With no params it changes nothing and returns status.",
        "cli": "audio-language [original|<language>]",
        "params": {"type": "object", "additionalProperties": false, "properties": {
            "language": {"type": "string", "description": "original, or a language in status.stream.audio_tracks (en-US)."}}},
        "result": status})
}

/// The playback options (options.rs): `status.options`, and the params of `options`.
fn options_schema() -> Value {
    json!({"type": "object", "description": "Playback options, set from the Playback menu, the video's context menu, the options method or the CLI, and remembered in the app's state file (state.json in its data folder; never the settings folder). Volume, mute, keep_on_top, jump_step_s and remember_watched apply at once; the others pick the video's streams again from those the extractor listed (no new request to YouTube) and restart it at its position, or apply to the next video when none is loaded. docs/playback-options.md says what each one costs.",
        "properties": {
            "quality": {"oneOf": [{"const": "auto"}, {"enum": [2160, 1440, 1080, 720, 480, 360]}], "description": "Highest video height; auto: player.max_height from the settings. Also accepted as \"720\" or \"720p\"."},
            "fps": {"oneOf": [{"const": "auto"}, {"const": 30}], "description": "Highest frame rate; auto: whatever the video has (up to 60)."},
            "codec": {"enum": ["auto", "av1", "vp9", "h264"], "description": "auto: the first codec in player.codecs that this Mac decodes in hardware. With hardware decoding VP9 takes the least memory, then H.264; AV1 the most (docs/memory.md)."},
            "audio_only": {"type": "boolean", "description": "Sound only: no video is decoded, and none is downloaded when YouTube serves the sound apart. The lightest mode."},
            "buffer": {"enum": ["small", "normal", "large"], "description": "playbin3's network buffer: small 1 s or 1 MiB (least memory), normal GStreamer's defaults, large 20 s or 32 MiB (for slow networks)."},
            "hw_decode": {"type": "boolean", "description": "false: software decoders only (more CPU)."},
            "speed": {"type": "number", "minimum": 0.25, "maximum": 4, "description": "Playback rate; the pitch is kept (scaletempo)."},
            "volume": {"type": "number", "minimum": 0, "maximum": 1},
            "mute": {"type": "boolean"},
            "jump_step_s": {"enum": [2, 5, 10, 15, 30, 60, 300], "description": "Seconds of one jump with [ or ] (the jump method). From the next video on it also says how much is kept loaded: three jumps ahead and back, at least 60 s and 30 s (docs/jumps.md)."},
            "remember_watched": {"type": "boolean", "description": "Put what is played into the watched list (docs/watched.md). false: nothing new is remembered; the list stays as it is."},
            "keep_on_top": {"type": "boolean", "description": "The video window above all others, on every desktop and over other apps' full-screen windows, also while another app is used; the results window stays an ordinary one (docs/windows.md)."}}})
}

/// `status.yt_dlp` (its own value: one more level inside `status_schema` would pass the json! macro's recursion limit).
fn yt_dlp_schema() -> Value {
    json!({"type": "object", "description": "yt-dlp as the app uses it (docs/yt-dlp.md): path and found_by (as in located), version, channel (nightly or stable when the app's own copy is in use, else null), update (the extractor.update setting: nightly, stable or off), self_update (whether the own copy is used and kept up to date), own_copy (its folder, and the current and previous builds: channel, tag, version, sha256, folder, installed_unix), the last update check (last_check_unix, last_check: what came of it, last_check_reason: daily, failure, first copy, channel changed or manual) and updating (an update runs now).",
                "properties": {
                    "path": {"type": ["string", "null"]}, "found_by": {"enum": ["setting", "own copy", "PATH", "install folder", "login shell", null]},
                    "version": {"type": ["string", "null"]}, "channel": {"enum": ["nightly", "stable", null]},
                    "update": {"enum": ["nightly", "stable", "off"]}, "self_update": {"type": "boolean"},
                    "own_copy": {"type": "object"}, "last_check_unix": {"type": ["integer", "null"]},
                    "last_check": {"type": ["string", "null"]}, "last_check_reason": {"type": ["string", "null"]},
                    "updating": {"type": "boolean"}}})
}

/// The `options` method (its own value: inside `schema` it would pass the json! macro's recursion limit).
fn options_method() -> Value {
    json!({"name": "options", "summary": "Show or set the playback options (the Playback menu's): quality and frame-rate caps, codec, audio only, buffer, hardware decoding, speed, volume, mute, the step of a jump, keeping the video window on top of all others, and remembering what is watched. Applied to the loaded video at once where possible, else to the next one; remembered in the app's state. With no params it changes nothing and returns status (status.options).",
             "cli": "options [--quality auto|2160|1440|1080|720|480|360] [--fps auto|30] [--codec auto|av1|vp9|h264] [--audio-only on|off] [--buffer small|normal|large] [--hw-decode on|off] [--speed <0.25..4>] [--volume <0..1>] [--mute|--unmute] [--keep-on-top on|off] [--jump-step 2|5|10|15|30|60|300] [--remember-watched on|off] [--reset]",
             "params": {"type": "object", "additionalProperties": false, "properties": {
                "quality": {"oneOf": [{"const": "auto"}, {"enum": [2160, 1440, 1080, 720, 480, 360]}]},
                "fps": {"oneOf": [{"const": "auto"}, {"const": 30}]},
                "codec": {"enum": ["auto", "av1", "vp9", "h264"]},
                "audio_only": {"type": "boolean"}, "buffer": {"enum": ["small", "normal", "large"]}, "hw_decode": {"type": "boolean"},
                "speed": {"type": "number", "minimum": 0.25, "maximum": 4}, "volume": {"type": "number", "minimum": 0, "maximum": 1}, "mute": {"type": "boolean"},
                "keep_on_top": {"type": "boolean"}, "remember_watched": {"type": "boolean"}, "jump_step_s": {"enum": [2, 5, 10, 15, 30, 60, 300]},
                "reset": {"type": "boolean", "description": "Back to the defaults from the settings (applied like any other change)."}}},
             "result": {"description": "status, with changed (the options that changed), applied (each changed option: now or next video) and saved (written to the state file)."}})
}

/// The window's table: how it is set up (`table`).
fn table_state_schema() -> Value {
    json!({"type": "object", "properties": {
        "list": {"type": ["object", "null"], "description": "What the table lists: {list: search, query}, {list: feed}, {list: watched}, {list: history} or {list: watch_later}; null before the first list."},
        "columns": {"type": "array", "items": {"type": "object", "properties": {"field": {"type": "string"}, "title": {"type": "string"}, "width": {"type": "integer"}}}},
        "sort": {"type": "array", "items": {"type": "object", "properties": {"field": {"type": "string"}, "descending": {"type": "boolean"}}}},
        "filter": {"type": "string"},
        "on_demand": {"type": "array", "items": {"enum": ["social", "streams"]}, "description": "Sources fetched only while used that a shown column, the filter or the sort uses now."},
        "selected": {"type": "array", "items": {"type": "string"}, "description": "The video ids of the rows selected in the window, in the shown order."},
        "playing": {"type": ["string", "null"], "description": "The id of the video in the video window, whose row is marked in whichever list has it; null when none is loaded, it could not be played, or it is not a YouTube video."},
        "summary": summary_schema(),
        "window": {"type": "object", "description": "What the window says under and beside the table: summary, filter_notice (says so while a filter set before this list hides rows of it, else empty), out_of_order, named (after a search for a video's link or ID: where it starts, what YouTube says against playing it, or why an ID gave no video; else null), missing (what of the list could not be loaded, such as \"2 of 5 channels could not be loaded\", else null), details (the fetcher's progress, or why it stopped), details_stopped, paging (loading, a page that failed, the end, the limit of 500, or how many a list without further pages was asked for), more (another page can be loaded: search with more), loading, loads_by_scrolling (only in YouTube's order: not while sorted or filtered, nor after a page that failed) and youtube_limits (after a search with youtube_filter: what YouTube was asked for and what is applied here only)."},
        "fields": {"type": "array", "description": "Every field a row has: name, aliases (the filter accepts them too), title (the column's), kind (text, count, number, date, seconds, bool, list, language), source (search, details, social, streams, computed, watched), on_demand, shown (in a new search table), description."}}})
}

fn summary_schema() -> Value {
    json!({"type": "object", "description": "Counts among the loaded rows: loaded, shown, matching, not_matching and unknown (the filter's three answers; a row whose value is not known yet is never a match), out_of_order (rows a Re-sort would move, add or take away: rows never move by themselves), full (500 rows), and text, the line under the table (\"12 match among 160 loaded results · 30 not known yet · 3 rows out of order · Re-sort\").",
        "properties": {"loaded": {"type": "integer"}, "shown": {"type": "integer"}, "matching": {"type": "integer"}, "not_matching": {"type": "integer"},
            "unknown": {"type": "integer"}, "out_of_order": {"type": "integer"}, "full": {"type": "boolean"}, "text": {"type": "string"}}})
}

fn table_method() -> Value {
    json!({"name": "table", "summary": "Show or set up the window's table: columns, sort and filter (docs/table.md). Sorting and filtering are local and instant; the shown order is then held until the next change or resort, so rows never move by themselves. Each kind of list (search, new videos, watched, history, Watch Later) has its own columns, sort and filter, remembered when the app quits; this shows and sets those of the listed one. With no params it changes nothing.",
        "cli": "table [--sort <field,-field,...>] [--filter <text>] [--columns default|<field,field:width,...>] [--resort] [--reset] [--visible <first>-<last>] [--select <id,...>]",
        "params": {"type": "object", "additionalProperties": false, "properties": {
            "sort": {"type": "array", "description": "Sort keys, the first decides: field names (a leading - sorts descending) or {field, descending}. Ties keep YouTube's order; unknown values go last either way; text sorts in this Mac's language order. [] is YouTube's order: the list's own (newest first for new videos, last watched first for the watched list and the history, the playlist's for Watch Later).", "items": {"oneOf": [{"type": "string"}, {"type": "object", "properties": {"field": {"type": "string"}, "descending": {"type": "boolean"}}, "required": ["field"]}]}},
            "filter": {"type": "string", "description": "The filter line (filter.rs): space AND, | OR (binds before AND), ! NOT, \"phrases\", field:value, field>v, field:a..b, units by field (length:>20m, views>1m, published:7days), field:unknown, is:short, has:captions. A parse error says where, and changes nothing."},
            "columns": {"type": "array", "description": "The shown columns in order: field names or {field, width}. [] is the listed kind's default columns.", "items": {"oneOf": [{"type": "string"}, {"type": "object", "properties": {"field": {"type": "string"}, "width": {"type": "integer"}}, "required": ["field"]}]}},
            "resort": {"type": "boolean", "description": "Work the shown order out again from the filter and the sort (the Re-sort button)."},
            "reset": {"type": "boolean", "description": "Reset Table Layout: the listed kind's default columns and widths, YouTube's order and no filter, before anything else given here is applied. Saved views stay."},
            "visible": {"type": "array", "items": {"type": "integer", "minimum": 0}, "minItems": 2, "maxItems": 2, "description": "The first and last shown positions the window shows now: their details are fetched first."},
            "select": {"type": "array", "items": {"type": "string"}, "description": "The rows selected in the window, by video id ([] selects none); rows the table does not show are left out."}}},
        "result": table_state_schema()})
}

fn rows_method() -> Value {
    json!({"name": "rows", "summary": "The window's table rows in the shown order (filtered and sorted), as values or as the text each cell shows.",
        "cli": "rows [--offset <n>] [--limit <n>] [--fields <field,...>] [--cells]",
        "params": {"type": "object", "additionalProperties": false, "properties": {
            "offset": {"type": "integer", "minimum": 0, "default": 0},
            "limit": {"type": "integer", "minimum": 1, "maximum": 500, "default": 100},
            "fields": {"type": "array", "items": {"type": "string"}, "description": "Fields to give; default the shown columns, with id and url."},
            "cells": {"type": "boolean", "default": false, "description": "Each row as the texts its cells show (dates as 2026-12-08 14:13 in this Mac's time zone), in the order of fields, instead of JSON values."}}},
        "result": {"type": "object", "properties": {
            "rows": {"type": "array", "items": crate::rows::row_schema(None)},
            "offset": {"type": "integer"}, "fields": {"type": "array", "items": {"type": "string"}},
            "states": {"type": "array", "description": "With cells: for each row and field, why the cell shows what it shows: known, loading (its request is still to come), unknown (nothing is fetching it: the fetcher stopped, or the request failed) or unavailable (YouTube gives no such value for this video). The window draws the last three as …, ? and —.", "items": {"type": "array", "items": {"enum": ["known", "loading", "unknown", "unavailable"]}}},
            "summary": summary_schema()}}})
}

fn copy_method() -> Value {
    json!({"name": "copy", "summary": "Rows of the window's table as tab-separated text with a header line, the shown columns in their order, as a spreadsheet such as Excel pastes them.",
        "cli": "copy (--ids <id,...> | --selected | --all)",
        "params": {"type": "object", "additionalProperties": false, "properties": {
            "ids": {"type": "array", "items": {"type": "string"}, "description": "The selected rows' video ids (whole-row selection); they come out in the shown order."},
            "selected": {"type": "boolean", "description": "The rows selected in the window, as its Copy command does."},
            "all": {"type": "boolean", "description": "Every shown row."}}},
        "result": {"type": "object", "properties": {"text": {"type": "string"}, "rows": {"type": "integer"}}}})
}

fn enrich_method() -> Value {
    json!({"name": "enrich", "summary": "The fetcher of the table's details (docs/table.md): it starts by itself when rows are listed and fetches the details of the rows on screen first, then of every loaded row, and comments, subscribers, captions and formats only while a shown column, the filter or the sort uses them. One request at a time, about 500 an hour for all three requests together, at background priority while a video plays; never yt-dlp. A refusal (HTTP 429 or 403, a bot check) stops it, and so do 3 failed requests in a row; it stays stopped, and says why, until start. The socket has no push: poll status.",
        "cli": "enrich [start|stop|status]",
        "params": {"type": "object", "additionalProperties": false, "properties": {
            "action": {"enum": ["start", "stop", "status"], "default": "status", "description": "start: run again (after a refusal or stop), trying again what failed; stop: stop now and stay stopped; status: progress only."}}},
        "result": {"type": "object", "properties": {
            "state": {"enum": ["running", "idle", "paused", "stopped"], "description": "idle: nothing left to fetch; paused: stopped with stop; stopped: stopped by itself (see stopped)."},
            "stopped": {"type": ["object", "null"], "description": "Why it stopped by itself: reason, source (details, social, streams), video_id, unix_s."},
            "current": {"type": ["object", "null"], "description": "The request on its way or waiting for the budget: video_id, source."},
            "pending": {"type": "object", "description": "Requests still needed among the loaded rows, per source: details, social, streams."},
            "done": {"type": "object", "description": "This session: details, social, streams fetched; from_cache (rows filled from the cache); unavailable (YouTube had nothing for the video); failed."},
            "requests_last_hour": {"type": "integer"}, "per_hour": {"type": "number"},
            "next_request_in_s": {"type": "number", "description": "Until the budget allows the next request."},
            "on_demand": {"type": "array", "items": {"enum": ["social", "streams"]}},
            "last_error": {"type": ["string", "null"]}}}})
}

fn cache_method() -> Value {
    json!({"name": "cache", "summary": "The table's cache of fetched details: 30 days on this Mac, in macOS's own SQLite in the app's data folder (table-cache.sqlite). Holds video ids, their fetched fields and channels' subscribers; never search words. clear removes it (also the menu's Clear Table Cache).",
        "cli": "cache [status|clear]",
        "params": {"type": "object", "additionalProperties": false, "properties": {"action": {"enum": ["status", "clear"], "default": "status"}}},
        "result": {"type": "object", "properties": {"path": {"type": "string"}, "videos": {"type": "integer"}, "channels": {"type": "integer"}, "bytes": {"type": "integer"}, "keep_days": {"type": "integer"}}}})
}

fn watched_method() -> Value {
    json!({"name": "watched", "summary": "The watched list: the videos played in this app, last watched first, with where each stopped (docs/watched.md). It is kept on this Mac only and is not YouTube's history. A video is in it once it has played for 10 seconds or to its end. list gives entries (and lists them in the window with show), remove takes some out, clear deletes the whole list for good.",
        "cli": "watched [list] [--limit <n>] [--offset <n>] [--show] | watched remove <id or link>... | watched clear",
        "params": {"type": "object", "additionalProperties": false, "properties": {
            "action": {"enum": ["list", "remove", "clear"], "default": "list"},
            "limit": {"type": "integer", "minimum": 1, "maximum": 500, "description": "Entries to give: 100 without it, 500 with show."},
            "offset": {"type": "integer", "minimum": 0, "default": 0, "description": "Entries to skip, the last watched first."},
            "show": {"type": "boolean", "default": false, "description": "Also list them in the app's window and bring it forward."},
            "ids": {"type": "array", "items": {"type": "string"}, "description": "For remove: video ids or links."}}},
        "result": {"type": "object", "required": ["remembers"], "properties": {
            "videos": {"type": "array", "items": crate::rows::row_schema(Some(&crate::watched::answer_fields()))},
            "total": {"type": "integer", "description": "Entries in the whole list."},
            "removed": {"type": "integer", "description": "After remove and clear: how many entries there were."},
            "remembers": {"type": "boolean", "description": "Whether what is played now goes into the list (options.remember_watched)."},
            "keep_days": {"type": ["integer", "null"], "description": "Entries older than this many days are removed (watched.keep_days); null: none is."}}}})
}

fn open_in_browser_method() -> Value {
    json!({"name": "open_in_browser", "summary": "Open in Chrome: a video's YouTube page in the person's everyday browser (browser.app, by default Google Chrome, in the profile of browser.chrome_profile_email), from the place where the video is, and pause here first. An ordinary opening of a link: no browser is controlled. When no Chrome profile has that address, nothing is opened and the error says so. A video that is still loading is stopped instead of paused.",
        "cli": "open-in-browser [<link or id>]",
        "params": {"type": "object", "additionalProperties": false, "properties": {
            "video": {"type": "string", "description": "A YouTube video's link or ID: from the link's own start, else where the watched list says it was stopped. Without it, the video in the video window."}}},
        "result": {"type": "object", "properties": {
            "url": {"type": "string", "description": "The page, with t= for the place."},
            "browser": {"type": "string"},
            "profile": {"type": ["string", "null"], "description": "The folder of the Chrome profile; null when Chrome chooses (the one used last)."},
            "paused": {"type": "boolean", "description": "Whether a video was playing, which is paused now."},
            "note": {"type": ["string", "null"], "description": "Said in the window too: Chrome is not installed, so the default browser was used."}}}})
}

fn view_method() -> Value {
    json!({"name": "view", "summary": "Saved views: the table's columns, sort and filter under a name, saved into the app's data folder (views/<name>.json). load applies one (looked for in the data folder, then the settings folder's views.d/); list gives both folders' views with their source; delete removes one from the data folder. The command view export copies one into the settings folder.",
        "cli": "view (save <name> | load <name> | list | delete <name>)",
        "params": {"type": "object", "additionalProperties": false, "properties": {
            "action": {"enum": ["save", "load", "list", "delete"], "default": "list"},
            "name": {"type": "string", "description": "Letters, digits, spaces, - _ and ., up to 64."}}},
        "result": {"type": "object", "description": "save: saved (the file) and view; load: the table's state, as table gives it; list: views; delete: deleted."}})
}

/// Every method: name, summary, params (JSON Schema), result (JSON Schema), and the CLI form.
pub fn schema() -> Value {
    let status = status_schema();
    // The row schema is written once (rows::FIELDS); lists give the fields a list knows.
    let list_row = crate::rows::row_schema(Some(&crate::rows::list_fields()));
    let mut v = json!({
        "protocol": "jsonrpc-2.0 over a Unix socket, newline-delimited",
        "protocol_version": PROTOCOL_VERSION,
        "app": {"display_name": crate::brand::DISPLAY_NAME, "command": crate::brand::COMMAND, "bundle_id": crate::brand::BUNDLE_ID},
        "methods": [
            {"name": "play", "summary": "Play a YouTube video (resolved by the extractor), a plain http(s) media address, or a local file. It plays in a window of its own, which opens beside the results or keeps its place when a video is playing already (the new one replaces it); the results window stays as it is.",
             "cli": "play <url> [--codec auto|vp9|h264|av1] [--start <seconds>] [--resume] [--mute] [--no-wait]",
             "params": {"type": "object", "required": ["url"], "additionalProperties": false, "properties": {
                "url": {"type": "string", "description": "A YouTube link (https://www.youtube.com/watch?v=...), a plain http(s) media address, or an absolute path or file:// URI of a local file."},
                "codec": {"enum": ["auto", "vp9", "h264", "av1"], "default": "auto", "description": "auto: the first codec in settings that this Mac decodes in hardware."},
                "start_s": {"type": "number", "minimum": 0, "description": "Without it, a YouTube link's own start time (t=90, t=1m30s, start=90) counts."},
                "resume": {"type": "boolean", "default": false, "description": "Go on where the watched list says that this video was stopped, as a double-click in the window does, unless start_s or the link names a start. One that was seen to the end, or stopped in its first 10 seconds, starts at the beginning."},
                "mute": {"type": "boolean", "description": "Mute this video only. The app's own mute (the volume method, or player.mute in the settings) is not changed, so the next video plays with it."}}},
             "result": status.clone()},
            {"name": "search", "summary": "Search YouTube, one page of about 20 videos per request (YouTube's own search API through curl; the extractor only if that answer cannot be read). Continue with the answer's next as cursor, or with more for the window's list. Runs while a video plays too (one request at a time, at background priority); only the extractor's search is refused then, with the reason. The query may be a video's link or its bare ID: see query.",
             "cli": "search (<query> | --cursor <next> | --more) [--limit <n>] [--youtube-filter] [--show]",
             "params": {"type": "object", "additionalProperties": false, "properties": {
                "query": {"type": "string", "minLength": 1, "description": "A new search: its first page. A YouTube video's link (watch, youtu.be, shorts, live, embed; with or without https://) gives that one video instead, looked up with one request and no search. A bare 11-character video ID gives that video first, when there is one, and the search's results after it (one request more; not made for a word in one case such as programming). A playlist's or channel's link, and a link whose video is private or removed, are errors that say so. Give exactly one of query, cursor and more."},
                "cursor": {"type": "string", "description": "Continue where an earlier answer stopped: its next, as it was (opaque)."},
                "more": {"type": "boolean", "description": "The next page of the search listed in the app's window, appended to that list."},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Return this many videos, fetching pages until there are (next then continues inside the last page; at most 10 pages per answer). Without it: one page. With more, it is what the table view's \"Load 20 more\" and \"Load up to 100 more\" buttons send."},
                "show": {"type": "boolean", "default": false, "description": "Also list the results in the app's window and bring it forward."},
                "youtube_filter": {"type": "boolean", "default": false, "description": "With query: send YouTube the limits of the search's filter and sort (never another list's) that its own search understands (upload date within an hour, day, week, month or year; under 4, 4 to 20 or over 20 minutes; live, HD, 4K, subtitles; newest or most viewed first): the button beside the filter bar. The local filter still applies to what comes back."}}},
             "result": {"type": "object", "required": ["results", "next"], "properties": {
                "youtube_filter": {"type": ["object", "null"], "description": "With youtube_filter: params (what was sent, or null), sent (each limit in words), local_only (the terms and sort keys YouTube's search cannot take, applied to the loaded rows only) and text (both as the window says them)."},
                "query": {"type": ["string", "null"], "description": "Null when a cursor continued a search the app did not list."},
                "results": {"type": "array", "items": list_row.clone()},
                "named": {"type": ["object", "null"], "description": "The video asked for by its link or ID, which is the first of results; null for other searches, and when no video has the ID.", "properties": {
                    "url": {"type": "string", "description": "Its link, with the start time the link given had (play starts there)."},
                    "start_s": {"type": ["integer", "null"]},
                    "objection": {"type": ["string", "null"], "description": "Why YouTube says that the video does not play (not in this country, an age check), in its words; null when it does not say so."},
                    "details": crate::rows::row_schema(None)}},
                "next": {"type": ["string", "null"], "description": "The cursor for the following page; null at the end of the results, or when the window's list is full."},
                "page": {"type": ["integer", "null"], "description": "Which page of the window's search this is (1 for a new one); null for a cursor outside it."},
                "listed": {"type": "integer", "description": "Videos in the window's list now, at most 500; a page appended to it leaves out videos already there."},
                "requests": {"type": ["integer", "null"], "description": "Requests to YouTube for this answer."},
                "search_ms": {"type": "integer"},
                "source": {"enum": ["youtube", "extractor"]},
                "extractor_ms": {"type": "integer"}, "extractor_peak_mb": {"type": ["number", "null"]}}}},
            {"name": "feed", "summary": "New videos from the subscribed channels (their public feeds; no account). A feed that cannot be loaded gives the videos it had the last time (kept_from). Subscribe with: add channel --url <address>.",
             "cli": "feed [--days <n>] [--limit <n>] [--show]",
             "params": {"type": "object", "additionalProperties": false, "properties": {
                "days": {"type": "integer", "minimum": 1, "maximum": 365, "default": 7, "description": "Videos published in the last n days."},
                "limit": {"type": "integer", "minimum": 1, "maximum": 500, "default": 50},
                "show": {"type": "boolean", "default": false, "description": "Also list them in the app's window and bring it forward."}}},
             "result": {"type": "object", "required": ["days", "channels", "videos"], "properties": {
                "days": {"type": "integer"},
                "channels": {"type": "array", "items": {"type": "object", "properties": {
                    "channel_id": {"type": "string"}, "title": {"type": ["string", "null"]}, "error": {"type": ["string", "null"]},
                    "kept_from": {"type": "string", "description": "The feed could not be loaded (see error): its videos are those it gave then (RFC 3339)."}}}},
                "videos": {"type": "array", "items": {"type": "object", "required": ["id", "title", "url", "published"], "properties": {
                    "id": {"type": "string"}, "title": {"type": "string"}, "channel": {"type": "string"}, "channel_id": {"type": "string"},
                    "published": {"type": "string", "description": "RFC 3339"}, "url": {"type": "string"}}}}}}},
            {"name": "history", "summary": "The signed-in account's watch history, newest first (sign-in must be on; see signin). Runs yt-dlp, so it is refused while a video plays, with the reason (also shown in the window with show).",
             "cli": "history [--limit <n>] [--show]",
             "params": {"type": "object", "additionalProperties": false, "properties": {
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 20},
                "show": {"type": "boolean", "default": false}}},
             "result": {"type": "object", "required": ["list", "results"], "properties": {"list": {"const": "history"}, "results": {"type": "array", "items": list_row.clone()}, "extractor_ms": {"type": "integer"}}}},
            {"name": "watch_later", "summary": "The signed-in account's Watch Later list (sign-in must be on; see signin). Runs yt-dlp, so it is refused while a video plays, with the reason (also shown in the window with show).",
             "cli": "watch-later [--limit <n>] [--show]",
             "params": {"type": "object", "additionalProperties": false, "properties": {
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 20},
                "show": {"type": "boolean", "default": false}}},
             "result": {"type": "object", "required": ["list", "results"], "properties": {"list": {"const": "watch_later"}, "results": {"type": "array", "items": list_row.clone()}, "extractor_ms": {"type": "integer"}}}},
            {"name": "pause", "summary": "Pause.", "cli": "pause", "params": {"type": "object", "additionalProperties": false}, "result": status.clone()},
            {"name": "resume", "summary": "Resume (from the start after the end).", "cli": "resume", "params": {"type": "object", "additionalProperties": false}, "result": status.clone()},
            {"name": "toggle", "summary": "Pause when playing, otherwise resume.", "cli": "toggle", "params": {"type": "object", "additionalProperties": false}, "result": status.clone()},
            {"name": "seek", "summary": "Seek to a position, or by a signed offset, in seconds.",
             "cli": "seek <seconds> | seek +<seconds> | seek -<seconds>",
             "params": {"type": "object", "additionalProperties": false, "properties": {
                "position_s": {"type": "number", "minimum": 0}, "delta_s": {"type": "number"}},
                "oneOf": [{"required": ["position_s"]}, {"required": ["delta_s"]}]},
             "result": status.clone()},
            {"name": "volume", "summary": "Set the volume (0 to 1) and/or mute.", "cli": "volume [<0..1>] [--mute|--unmute]",
             "params": {"type": "object", "additionalProperties": false, "properties": {
                "volume": {"type": "number", "minimum": 0, "maximum": 1}, "mute": {"type": "boolean"}}},
             "result": status.clone()},
            options_method(),
            table_method(),
            rows_method(),
            copy_method(),
            enrich_method(),
            cache_method(),
            view_method(),
            {"name": "stop", "summary": "Stop: the player process exits and the video's window closes, which gives back everything the video held. The results window stays as it is.", "cli": "stop", "params": {"type": "object", "additionalProperties": false}, "result": status.clone()},
            {"name": "status", "summary": "What is playing, where, and the app's own memory.", "cli": "status", "params": {"type": "object", "additionalProperties": false}, "result": status},
            {"name": "quit", "summary": "Stop and quit the app.", "cli": "quit", "params": {"type": "object", "additionalProperties": false}, "result": {"type": "object"}},
            {"name": "schema", "summary": "This description.", "cli": "schema", "params": {"type": "object", "additionalProperties": false}, "result": {"type": "object"}}
        ],
        "cli_only": [
            {"name": "app", "summary": "Run the player app in the foreground (play starts it when needed).", "cli": "app"},
            {"name": "player", "summary": "Internal: the player process the app starts for each video, on a private socket.", "cli": "player --socket <path> [--show-errors]"},
            {"name": "resolve", "summary": "Run only the extractor and print the chosen streams.", "cli": "resolve <url> [--codec ...]"},
            {"name": "codecs", "summary": "Which codecs this Mac decodes in hardware, and the order auto uses.", "cli": "codecs"},
            {"name": "config", "summary": "The settings folder and the effective settings with where each value came from; show adds located, the extractor and Deno as found from this command's environment (status shows what the running app found).", "cli": "config path | config show [--origin]"},
            {"name": "add", "summary": "Add one entry to the settings folder as a new file.", "cli": "add bookmark --title <t> --url <u> [--note <n>] [--no-commit] | add channel --url <channel address, @handle or channel id> [--title <t>] [--note <n>] [--no-commit]"},
            {"name": "list", "summary": "List entries of a kind from the settings folder.", "cli": "list bookmark | list channel"},
            {"name": "yt-dlp", "summary": "The app's own copy of yt-dlp (official standalone macOS build, nightly channel unless extractor.update says stable or off). status: the yt-dlp this command would use, its version and channel, the own copy and the last update check (read from disk; the app need not run; the same object as status.yt_dlp). update: check the channel now and install a newer build, verified against the release's SHA2-256SUMS and swapped in while no extractor runs, keeping the build before it (--force installs the latest even when it is installed). The app checks by itself at most once a day, and after a failure that looks like a YouTube change at most once an hour.", "cli": "yt-dlp status | yt-dlp update [--force]"},
            {"name": "signin", "summary": "Sign-in, so plays go into the account's history and its lists can be read. Off unless signin.enabled is true. browser: sign in in a throwaway Chrome window; prints {event: window, pid, x, y, width, height} on one line when it is open, then the result. set: store a cookie from standard input. status: whether one is stored. hand-over: give it to another build, at installation. remove: delete it (--own: only this build's). The cookie is kept in the macOS Keychain, never printed or sent over the socket, and none of these makes macOS ask anything.", "cli": "signin browser [--account <address>] [--minutes <n>] [--display <id>] | signin set | signin status | signin hand-over <app or program> | signin remove [--own]"},
            {"name": "view export", "summary": "Copy a view saved in the app's data folder into the settings folder as views.d/<name>.toml (never over an existing file), committed when the folder is a git repository.", "cli": "view export <name> [--no-commit]"},
            {"name": "mcp", "summary": "MCP server on stdio that forwards to the app's socket (started by an agent host).", "cli": "mcp"},
            {"name": "version", "summary": "Version and build facts.", "cli": "version"}
        ],
        "errors": {"-32700": "parse error", "-32600": "invalid request", "-32601": "unknown method", "-32602": "invalid params", "-32000": "the operation failed (message says why)"}
    });
    // Added here: one more element inside would pass the json! macro's recursion limit.
    if let Some(m) = v["methods"].as_array_mut() {
        let at = m.iter().position(|x| x["name"] == "options").map_or(m.len(), |i| i + 1);
        m.insert(at, audio_language_method(status.clone()));
        let at = m.iter().position(|x| x["name"] == "seek").map_or(m.len(), |i| i + 1);
        m.insert(at, jump_method(status));
        let at = m.iter().position(|x| x["name"] == "history").unwrap_or(m.len());
        m.insert(at, watched_method());
        let at = m.iter().position(|x| x["name"] == "stop").unwrap_or(m.len());
        m.insert(at, open_in_browser_method());
    }
    v
}

pub fn ok(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub fn err(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
}

/// One request over a fresh connection. Errors: Err(None) when no app is listening, Err(Some(msg)) otherwise.
pub fn call(sock: &Path, method: &str, params: Value, timeout: Duration) -> Result<Value, Option<String>> {
    let mut s = UnixStream::connect(sock).map_err(|_| None)?;
    s.set_read_timeout(Some(timeout)).ok();
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    writeln!(s, "{req}").map_err(|e| Some(e.to_string()))?;
    let mut line = String::new();
    BufReader::new(&s)
        .read_line(&mut line)
        .map_err(|e| Some(format!("no answer from the app: {e}")))?;
    let v: Value = serde_json::from_str(&line).map_err(|e| Some(format!("bad answer from the app: {e}")))?;
    if let Some(e) = v.get("error") {
        return Err(Some(e.get("message").and_then(Value::as_str).unwrap_or("error").to_string()));
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    #[test]
    fn docs_schema_matches() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/schema.json");
        let want = serde_json::to_string_pretty(&super::schema()).unwrap() + "\n";
        let have = std::fs::read_to_string(path).unwrap_or_default();
        assert!(
            have == want,
            "docs/schema.json is stale: run `cargo run -p player -- schema > docs/schema.json`"
        );
    }
}
