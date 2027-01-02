//! Starting a stream the server refuses.
//!
//! Three refusals (`403 Forbidden`) were measured (docs/watchdog.md): an address not served yet, because YouTube holds it
//! back for the length of the advertisement before the video (the extractor says until when, and the player waits for
//! it); an address refused for a few seconds and then served (yt-dlp issue 12794); and one that stays refused, for the
//! streams of one of yt-dlp's clients (yt-dlp issue 18323). So the same address is asked again for a few seconds only;
//! then the player goes on with the same stream from another client in the same answer, and then with a new answer
//! (player.rs, `take_over`), a limited number of times. Pure logic with no clock of its own, so it is tested directly.

use crate::extractor::Part;

/// Pauses before each retry of the same address, in seconds.
const PAUSES_S: [f64; 3] = [0.5, 1.0, 2.0];
/// Pauses before each new answer asked of YouTube for one play; no more than these are asked for.
const ANSWER_PAUSES_S: [f64; 2] = [0.0, 10.0];
/// The longest the player waits for a stream to be served, should the extractor's time be far off.
pub const LONGEST_WAIT_S: u64 = 60;

/// The pause before retry number `attempt` (0 for the first) of the same address, or None when it is given up.
pub fn pause_before(attempt: u32) -> Option<f64> {
    PAUSES_S.get(attempt as usize).copied()
}

/// The pause before new answer number `n` (0 for the first) for one play, or None when no more are asked for.
pub fn pause_before_answer(n: u32) -> Option<f64> {
    ANSWER_PAUSES_S.get(n as usize).copied()
}

/// Seconds to wait until a stream is served.
pub fn wait_s(available_at: Option<u64>, now: u64) -> u64 {
    available_at.map_or(0, |t| t.saturating_sub(now)).min(LONGEST_WAIT_S)
}

/// Which address was refused, from the one the source element asked for; after a redirect only its `itag` is the same.
pub fn refused_part(asked: &str, audio: Option<&str>) -> Part {
    let itag = |u: &str| u.split(['?', '&']).find(|kv| kv.starts_with("itag=")).map(str::to_string);
    match audio {
        Some(a) if a == asked || (itag(a).is_some() && itag(a) == itag(asked)) => Part::Sound,
        _ => Part::Picture,
    }
}

/// Whether an error is the server refusing the request (HTTP 401 or 403), from its domain and code or its text.
pub fn is_refusal(not_authorized: bool, message: &str, debug: &str) -> bool {
    not_authorized
        || [message, debug]
            .iter()
            .any(|t| t.contains("(403)") || t.contains("(401)") || t.contains("Forbidden"))
}

/// Whether an answer YouTube gave the signed-in account failed for want of a stream that plays here (the clients yt-dlp
/// then uses offer fewer, some only with a token this app does not make), so that it is worth asking without the account.
/// Not a bot check, a connection that failed, or a video the account may not see either.
pub fn no_stream_for_account(error: &str) -> bool {
    [
        "Requested format is not available",
        "No video formats found",
        "Only images are available",
        "is not offered as a plain stream",
        "has no URL",
        "no video stream chosen",
    ]
    .iter()
    .any(|w| error.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_address_is_given_up_soon_and_new_answers_are_few() {
        let same: Vec<f64> = (0..).map_while(pause_before).collect();
        assert_eq!(same, [0.5, 1.0, 2.0]);
        let answers: Vec<f64> = (0..).map_while(pause_before_answer).collect();
        assert_eq!(answers, [0.0, 10.0]);
    }

    #[test]
    fn waits_until_the_stream_is_served_but_not_for_long() {
        assert_eq!(wait_s(Some(105), 100), 5);
        assert_eq!(wait_s(Some(100), 105), 0);
        assert_eq!(wait_s(None, 100), 0);
        assert_eq!(wait_s(Some(9_000), 100), LONGEST_WAIT_S);
    }

    #[test]
    fn tells_the_sounds_address_from_the_pictures() {
        let (v, a) = ("https://v.example.com/p?itag=248&x=1", "https://v.example.com/p?itag=251&x=1");
        assert_eq!(refused_part(a, Some(a)), Part::Sound);
        assert_eq!(refused_part("https://w.example.com/p?x=2&itag=251", Some(a)), Part::Sound);
        assert_eq!(refused_part(v, Some(a)), Part::Picture);
        assert_eq!(refused_part(v, None), Part::Picture);
        assert_eq!(refused_part("http://x/v", Some("http://x/a")), Part::Picture);
    }

    #[test]
    fn only_a_want_of_streams_is_asked_again_without_the_account() {
        let e = |t: &str| no_stream_for_account(&format!("the extractor failed (exit status: 1): ERROR: [youtube] x: {t}"));
        assert!(e(
            "Requested format is not available. Use --list-formats for a list of available formats"
        ));
        assert!(!e("Sign in to confirm you\u{2019}re not a bot."));
        assert!(!e("Private video"));
        assert!(!no_stream_for_account("the extractor took longer than 60 s"));
    }

    #[test]
    fn refusals_are_told_from_other_errors() {
        // souphttpsrc's own words for the refusal measured above.
        assert!(is_refusal(false, "Forbidden", "Forbidden (403), URL: https://example.invalid/v"));
        assert!(is_refusal(true, "", ""));
        assert!(!is_refusal(false, "Stream doesn't contain enough data.", "Can't typefind stream"));
        assert!(!is_refusal(false, "Not Found", "Not Found (404), URL: https://example.invalid/v"));
    }
}
