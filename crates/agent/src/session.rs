//! Sawyer session data shared by the selector and the controller.
pub use sawyer_runtime_session::session::{
    build_session_context, legacy, ModelRef, SessionContext, SessionEntry, SessionMetadata,
    SESSION_VERSION,
};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(any(test, feature = "legacy-test-support"))]
#[path = "legacy_session.rs"]
mod legacy_writer;
#[cfg(any(test, feature = "legacy-test-support"))]
pub use legacy_writer::{ReadOnlySession, Session, SessionError};

/// A fresh id with a time-ordered prefix (so ids still sort chronologically)
/// plus random bits (so concurrent creation in the same millisecond can't
/// collide). The bare uuidv7 prefix is *only* the millisecond timestamp, so two
/// entries/sessions minted in the same ms would otherwise be identical — a real
/// overwrite risk now that sub-agents create sessions concurrently.
pub(crate) fn short_uuid() -> String {
    let time = uuid::Uuid::now_v7().simple().to_string();
    let rand = uuid::Uuid::new_v4().simple().to_string();
    // 8 hex of time prefix + 8 hex of randomness.
    format!("{}{}", &time[..8], &rand[..8])
}

/// A fresh session id: a time-ordered prefix (chronological file sort) plus
/// random bits to guarantee uniqueness under concurrent same-millisecond
/// creation (sub-agent spawns). See [`short_uuid`].
pub(crate) fn generate_session_id() -> String {
    let time = uuid::Uuid::now_v7().simple().to_string();
    let rand = uuid::Uuid::new_v4().simple().to_string();
    // 12 hex of time prefix + 8 hex of randomness.
    format!("{}{}", &time[..12], &rand[..8])
}

/// Return the current UTC time as an ISO 8601 timestamp (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
pub(crate) fn iso8601_now() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    iso8601_from_millis(millis)
}

fn iso8601_from_millis(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (hour, minute, second) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Convert days since the Unix epoch to a UTC calendar date `(year, month, day)`.
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}
