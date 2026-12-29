use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Serialize, Serializer};

use crate::infrastructure::state;

pub const FILE: &str = "delegations.jsonl";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    #[serde(serialize_with = "utc")]
    pub at: SystemTime,
    pub task: String,
    pub model: Option<String>,
    pub inputs: Vec<String>,
    pub output: Option<String>,
    pub tokens: Option<Tokens>,
    #[serde(rename = "seconds", serialize_with = "seconds_to_the_millisecond")]
    pub time: Duration,
    pub swap: Option<bool>,
    #[serde(serialize_with = "seconds_to_the_millisecond")]
    pub waited: Duration,
    pub status: u8,
    #[serde(flatten)]
    pub session: Option<Session>,
}

/// What the line of a session holds beside every task's.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Session {
    pub label: Option<String>,
    pub requests: u64,
    pub cached: u64,
    pub uncounted: u64,
    pub loads: u64,
    #[serde(serialize_with = "seconds_to_the_millisecond")]
    pub held: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Tokens {
    pub prompt: u64,
    pub completion: u64,
}

pub fn append(dir: &Path, entry: &Entry) -> Result<()> {
    let cannot = || format!("cannot record the run in {}", dir.join(FILE).display());
    let mut line = serde_json::to_string(entry).with_context(cannot)?;
    line.push('\n');
    state::open_to_append(dir, FILE)
        .and_then(|mut opened| opened.write_all(line.as_bytes()))
        .with_context(cannot)
}

fn seconds_to_the_millisecond<S: Serializer>(
    time: &Duration,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_f64(time.as_millis() as f64 / 1000.0)
}

fn utc<S: Serializer>(at: &SystemTime, serializer: S) -> Result<S::Ok, S::Error> {
    let secs = at
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // The civil date of a count of days since 1970-01-01, by Howard Hinnant's `civil_from_days`, its
    // eras of 400 years starting on a 1st of March.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    serializer.serialize_str(&format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    ))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::time::UNIX_EPOCH;

    use serde_json::{Value, json};

    use super::*;

    fn at() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_795_946_645)
    }

    fn done() -> Entry {
        Entry {
            at: at(),
            task: "image".to_owned(),
            model: Some("flux-3-image-klein".to_owned()),
            inputs: vec!["/library/briefs/cover.md".to_owned()],
            output: Some("/library/images/cover.png".to_owned()),
            tokens: None,
            time: Duration::from_millis(19_240),
            swap: Some(true),
            waited: Duration::from_millis(1_250),
            status: 0,
            session: None,
        }
    }

    fn failed() -> Entry {
        Entry {
            model: None,
            time: Duration::from_millis(18),
            swap: None,
            status: 1,
            ..done()
        }
    }

    fn lines(dir: &Path) -> Vec<Value> {
        std::fs::read_to_string(dir.join(FILE))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn a_runs_line_is_read_back_with_every_field() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path().join("ai-task");

        append(&dir, &done()).unwrap();

        assert_eq!(
            lines(&dir),
            [json!({
                "at": "2026-11-29T10:04:05Z",
                "task": "image",
                "model": "flux-3-image-klein",
                "inputs": ["/library/briefs/cover.md"],
                "output": "/library/images/cover.png",
                "tokens": null,
                "seconds": 19.24,
                "swap": true,
                "waited": 1.25,
                "status": 0
            })]
        );
    }

    #[test]
    fn a_run_that_failed_is_recorded_after_the_others_with_what_it_did_not_reach_null() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path().join("ai-task");
        let counted = Entry {
            tokens: Some(Tokens {
                prompt: 1203,
                completion: 356,
            }),
            ..done()
        };

        append(&dir, &counted).unwrap();
        append(&dir, &failed()).unwrap();

        let lines = lines(&dir);
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0]["tokens"],
            json!({"prompt": 1203, "completion": 356})
        );
        assert_eq!(lines[1]["model"], Value::Null);
        assert_eq!(lines[1]["swap"], Value::Null);
        assert_eq!(lines[1]["status"], 1);
        assert_eq!(lines[1]["seconds"], 0.018);
    }

    #[test]
    fn a_sessions_line_holds_its_account_beside_the_fields_of_every_task() {
        let state = tempfile::tempdir().unwrap();
        let session = Session {
            label: Some("thermostat".to_owned()),
            requests: 76,
            cached: 9_000,
            uncounted: 1,
            loads: 2,
            held: Duration::from_millis(2_500),
        };
        let entry = Entry {
            output: None,
            session: Some(session),
            ..done()
        };

        append(state.path(), &entry).unwrap();

        let line = &lines(state.path())[0];
        assert_eq!(line["output"], Value::Null);
        assert_eq!(line["seconds"], 19.24);
        for (field, value) in [
            ("label", json!("thermostat")),
            ("requests", json!(76)),
            ("cached", json!(9_000)),
            ("uncounted", json!(1)),
            ("loads", json!(2)),
            ("waited", json!(1.25)),
            ("held", json!(2.5)),
        ] {
            assert_eq!(line[field], value, "{field}");
        }
    }

    #[test]
    fn each_run_is_one_line_of_its_own() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path().join("ai-task");
        let odd = Entry {
            output: Some("/library/images/a\nb.png".to_owned()),
            ..done()
        };

        append(&dir, &odd).unwrap();
        append(&dir, &done()).unwrap();

        let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        assert_eq!(text.matches('\n').count(), 2);
        assert!(text.ends_with('\n'));
        assert_eq!(lines(&dir)[0]["output"], "/library/images/a\nb.png");
    }

    #[test]
    fn the_directory_and_the_file_are_made_for_the_user_alone() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path().join("state").join("ai-task");

        append(&dir, &done()).unwrap();

        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join(FILE)), 0o600);
    }

    #[test]
    fn a_record_that_cannot_be_written_is_an_error() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path().join("ai-task");
        std::fs::write(&dir, "a file where the directory goes").unwrap();

        let err = format!("{:#}", append(&dir, &done()).unwrap_err());

        assert!(err.contains(&dir.display().to_string()), "{err}");
    }

    #[test]
    fn the_time_of_a_run_is_written_in_utc() {
        for (secs, written) in [
            (0, "1970-01-01T00:00:00Z"),
            (951_782_400, "2000-02-29T00:00:00Z"),
            (951_868_799, "2000-02-29T23:59:59Z"),
            (951_868_800, "2000-03-01T00:00:00Z"),
            (946_684_799, "1999-12-31T23:59:59Z"),
            (1_709_251_199, "2024-02-29T23:59:59Z"),
            (4_107_542_400, "2100-03-01T00:00:00Z"),
            (1_795_946_645, "2026-11-29T10:04:05Z"),
        ] {
            let entry = Entry {
                at: UNIX_EPOCH + Duration::from_secs(secs),
                ..done()
            };
            let state = tempfile::tempdir().unwrap();

            append(state.path(), &entry).unwrap();

            assert_eq!(lines(state.path())[0]["at"], written, "{secs}");
        }
    }
}
