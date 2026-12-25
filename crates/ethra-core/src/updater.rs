use serde::{Deserialize, Serialize};

/// Minimum time between background update checks. Manual checks bypass this.
pub const CHECK_INTERVAL_SECS: i64 = 24 * 60 * 60;

/// A release must be at least this old before auto-update installs it.
const MIN_AUTO_INSTALL_AGE_SECS: i64 = 24 * 60 * 60;

/// Minimum time before retrying an installer that was already launched.
const AUTO_INSTALL_RETRY_SECS: i64 = 24 * 60 * 60;

#[derive(Clone, Default, Serialize)]
pub struct UpdateCheckResult {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct PersistedUpdateState {
    pub last_check: i64,
    pub app_version: String,
    pub version: String,
    pub date: String,
    /// Version whose installer was last launched, auto or manual.
    #[serde(default)]
    pub attempted_version: String,
    /// Unix seconds of the last install attempt.
    #[serde(default)]
    pub attempted_at: i64,
}

pub fn result_from_state(state: &PersistedUpdateState) -> UpdateCheckResult {
    if state.version.is_empty() {
        return UpdateCheckResult::default();
    }
    UpdateCheckResult {
        available: true,
        version: Some(state.version.clone()),
        date: (!state.date.is_empty()).then(|| state.date.clone()),
        body: None,
    }
}

/// Persisted state only describes the version that wrote it: after an update it
/// still names the old version and the update it found, which must never be
/// shown against the newly installed one.
pub fn state_is_current(state: &PersistedUpdateState, current_version: &str) -> bool {
    state.app_version == current_version
}

/// Pure age policy. The caller supplies the current Unix time to keep this
/// decision deterministic and independent of a host clock.
pub fn release_is_old_enough(result: &UpdateCheckResult, now: i64) -> bool {
    match result.date.as_deref().and_then(parse_rfc3339_utc) {
        Some(published) => now - published >= MIN_AUTO_INSTALL_AGE_SECS,
        None => false,
    }
}

/// True when an installer was already launched for this exact version recently.
/// `now` is Unix seconds supplied by the caller.
pub fn install_attempted_recently(state: &PersistedUpdateState, version: &str, now: i64) -> bool {
    state.attempted_version == version
        && state.attempted_at > 0
        && now - state.attempted_at < AUTO_INSTALL_RETRY_SECS
}

fn parse_rfc3339_utc(value: &str) -> Option<i64> {
    if value.len() < 20 || !value.ends_with('Z') {
        return None;
    }
    let bytes = value.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    let year: i64 = value.get(0..4)?.parse().ok()?;
    let month: i64 = value.get(5..7)?.parse().ok()?;
    let day: i64 = value.get(8..10)?.parse().ok()?;
    let hour: i64 = value.get(11..13)?.parse().ok()?;
    let minute: i64 = value.get(14..16)?.parse().ok()?;
    let second: i64 = value.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Howard Hinnant's days-from-civil algorithm.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::{
        days_from_civil, install_attempted_recently, parse_rfc3339_utc, release_is_old_enough,
        result_from_state, state_is_current, PersistedUpdateState, UpdateCheckResult,
    };

    #[test]
    fn update_result_preserves_serialized_fields_and_omissions() {
        let result = UpdateCheckResult {
            available: true,
            version: Some("3.8.8".into()),
            date: Some("2026-09-13T18:14:46Z".into()),
            body: Some("Release notes".into()),
        };
        assert_eq!(
            serde_json::to_string(&result).unwrap(),
            r#"{"available":true,"version":"3.8.8","date":"2026-09-13T18:14:46Z","body":"Release notes"}"#
        );
        assert_eq!(
            serde_json::to_string(&UpdateCheckResult::default()).unwrap(),
            r#"{"available":false}"#
        );
    }

    #[test]
    fn persisted_state_preserves_field_order_and_legacy_defaults() {
        let state = PersistedUpdateState {
            last_check: 1,
            app_version: "3.8.7".into(),
            version: "3.8.8".into(),
            date: "2026-09-13T18:14:46Z".into(),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_string(&state).unwrap(),
            r#"{"last_check":1,"app_version":"3.8.7","version":"3.8.8","date":"2026-09-13T18:14:46Z","attempted_version":"","attempted_at":0}"#
        );

        let legacy: PersistedUpdateState = serde_json::from_str(
            r#"{"last_check":1,"app_version":"3.8.7","version":"3.8.8","date":"2026-09-13T18:14:46Z"}"#,
        )
        .expect("legacy state parses");
        assert_eq!(legacy.attempted_version, "");
        assert_eq!(legacy.attempted_at, 0);
    }

    #[test]
    fn result_conversion_and_version_comparison_preserve_existing_policy() {
        let state = PersistedUpdateState {
            app_version: "3.8.7".into(),
            version: "3.9.1".into(),
            date: "2026-09-13T18:14:46Z".into(),
            ..Default::default()
        };
        let result = result_from_state(&state);
        assert!(result.available);
        assert_eq!(result.version.as_deref(), Some("3.9.1"));
        assert_eq!(result.date.as_deref(), Some("2026-09-13T18:14:46Z"));
        assert!(result.body.is_none());
        assert!(state_is_current(&state, "3.8.7"));
        assert!(!state_is_current(&state, "3.9.1"));
        assert!(!result_from_state(&PersistedUpdateState::default()).available);
    }

    #[test]
    fn install_attempt_retry_boundary_is_strict_and_version_specific() {
        let state = PersistedUpdateState {
            attempted_version: "3.8.8".into(),
            attempted_at: 1_000,
            ..Default::default()
        };
        assert!(install_attempted_recently(&state, "3.8.8", 1_000 + 86_399));
        assert!(!install_attempted_recently(&state, "3.8.8", 1_000 + 86_400));
        assert!(!install_attempted_recently(&state, "3.8.9", 1_000 + 3_600));
        assert!(!install_attempted_recently(
            &PersistedUpdateState::default(),
            "3.8.8",
            1_000
        ));
    }

    #[test]
    fn release_age_boundary_and_parser_quirks_are_preserved() {
        let result = UpdateCheckResult {
            available: true,
            date: Some("1970-01-01T00:00:00Z".into()),
            ..Default::default()
        };
        assert!(!release_is_old_enough(&result, 86_399));
        assert!(release_is_old_enough(&result, 86_400));

        assert_eq!(parse_rfc3339_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_utc("2026-09-13T18:14:46Z"),
            Some(1_789_323_286)
        );
        assert_eq!(
            parse_rfc3339_utc("2026-09-13T18:14:46.123Z"),
            Some(1_789_323_286)
        );
        assert_eq!(
            parse_rfc3339_utc("2026-02-31T00:00:60Z"),
            parse_rfc3339_utc("2026-03-03T00:01:00Z")
        );
        assert_eq!(parse_rfc3339_utc("2026-09-13T18:14:46+02:00"), None);
        assert_eq!(parse_rfc3339_utc("not-a-date"), None);
        assert_eq!(parse_rfc3339_utc("2026-13-40T99:99:99Z"), None);
    }

    #[test]
    fn computes_civil_days() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 9, 13), 20_709);
    }
}
