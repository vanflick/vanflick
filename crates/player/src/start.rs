//! Starting a stream the server refuses at first.
//!
//! Measured on 2026-12-08 with yt-dlp 2026.12.06 (YouTube's TV client, `c=TVHTML5`): the first request for a stream
//! address the extractor had just resolved was answered `403 Forbidden`, and the same address answered `200` when it
//! was asked again later (35 s later in one case, a few minutes in another), with no header or address changed. yt-dlp
//! issue 12794 reports the same: a 403 for a few seconds, then the link downloads normally. Without a retry the
//! pipeline stopped at once and the window stayed black. So a refusal before the first frame is retried with the same
//! addresses after a growing pause, for a limited time; after the first frame a refusal is an error as before. Pure
//! logic with no clock of its own, so it is tested directly.

/// Pauses before each retry, in seconds; the last one repeats until `GIVE_UP_S`.
const PAUSES_S: [f64; 5] = [0.5, 1.0, 2.0, 3.0, 5.0];
/// No retry starts later than this many seconds after the first refusal.
pub const GIVE_UP_S: f64 = 30.0;

/// The pause before retry number `attempt` (0 for the first), or None when the time is up. `since_first_s`: seconds
/// since the first refusal.
pub fn pause_before(attempt: u32, since_first_s: f64) -> Option<f64> {
    let pause = PAUSES_S[(attempt as usize).min(PAUSES_S.len() - 1)];
    (since_first_s + pause <= GIVE_UP_S).then_some(pause)
}

/// Whether an error is the server refusing the request (HTTP 401 or 403), from its domain and code or its text.
pub fn is_refusal(not_authorized: bool, message: &str, debug: &str) -> bool {
    not_authorized
        || [message, debug]
            .iter()
            .any(|t| t.contains("(403)") || t.contains("(401)") || t.contains("Forbidden"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_grow_then_repeat_until_the_time_is_up() {
        let mut since = 0.0;
        let mut pauses = vec![];
        let mut attempt = 0;
        while let Some(p) = pause_before(attempt, since) {
            pauses.push(p);
            since += p + 0.2; // each attempt also takes a moment to fail
            attempt += 1;
        }
        assert_eq!(&pauses[..5], &[0.5, 1.0, 2.0, 3.0, 5.0]);
        assert!(pauses[5..].iter().all(|&p| p == 5.0));
        assert!(since <= GIVE_UP_S + 0.2 * pauses.len() as f64);
        assert!(pauses.len() >= 8, "about half a minute of retries: {pauses:?}");
        assert_eq!(pause_before(0, GIVE_UP_S), None);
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
