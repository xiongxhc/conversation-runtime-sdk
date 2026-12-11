//! A content-free, owner-only record of when a voice sidecar's hypothesis, final and turn
//! audio frames arrive, so a person can check from numbers alone that turn audio arrives in
//! time. One line per arrival, its fields separated by tabs (shown here as `|`):
//!
//! ```text
//! <session start, Unix ms>|<ms since session start>|hypothesis|<segment id>
//! <session start, Unix ms>|<ms since session start>|final|<segment id>
//! <session start, Unix ms>|<ms since session start>|turn-audio|<segment id>|<final segments>|<samples>|<speech_ms>|<playback flag, 0 or 1>
//! ```
//!
//! A record that cannot be opened or written is dropped for the rest of its session; nothing
//! about it is reported and nothing reaches the session.
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use conversation_model_adapters::{TurnAudioArrival, TurnAudioArrivalObserver};

/// Appends each arrival of a sidecar session to the file at `path`.
pub struct TurnAudioRecord {
    path: PathBuf,
    current: Mutex<Option<SessionRecord>>,
}

/// The current session's open file and its start.
struct SessionRecord {
    file: File,
    started_unix_ms: u64,
}

impl TurnAudioRecord {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            current: Mutex::new(None),
        }
    }

    fn current(&self) -> std::sync::MutexGuard<'_, Option<SessionRecord>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Opens `path` for appending, creating it owner-only. A symbolic link is never followed, and
/// anything but a regular file with one link and mode exactly 0600 is refused. Not opening without blocking
/// means a named pipe with no reader is refused too, rather than holding the session up.
#[cfg(unix)]
fn open_owner_only(path: &std::path::Path) -> Option<File> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    (metadata.is_file() && metadata.nlink() == 1 && metadata.permissions().mode() & 0o7777 == 0o600)
        .then_some(file)
}

#[cfg(not(unix))]
fn open_owner_only(_path: &std::path::Path) -> Option<File> {
    None
}

/// Whole milliseconds, saturating.
fn whole_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn line(started_unix_ms: u64, since_session_start: Duration, arrival: TurnAudioArrival) -> String {
    let at = whole_ms(since_session_start);
    match arrival {
        TurnAudioArrival::Hypothesis { segment_id } => {
            format!("{started_unix_ms}\t{at}\thypothesis\t{segment_id}\n")
        }
        TurnAudioArrival::Final { segment_id } => {
            format!("{started_unix_ms}\t{at}\tfinal\t{segment_id}\n")
        }
        TurnAudioArrival::TurnAudio {
            segment_id,
            final_segments,
            samples,
            speech_ms,
            playback_overlap,
        } => format!(
            "{started_unix_ms}\t{at}\tturn-audio\t{segment_id}\t{final_segments}\t{samples}\t{speech_ms}\t{}\n",
            u8::from(playback_overlap)
        ),
    }
}

impl TurnAudioArrivalObserver for TurnAudioRecord {
    fn session_began(&self) {
        let started_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, whole_ms);
        // Any earlier session's file is closed; this session starts afresh.
        *self.current() = open_owner_only(&self.path).map(|file| SessionRecord {
            file,
            started_unix_ms,
        });
    }

    fn arrived(&self, since_session_start: Duration, arrival: TurnAudioArrival) {
        let mut current = self.current();
        let Some(record) = current.as_mut() else {
            return;
        };
        let line = line(record.started_unix_ms, since_session_start, arrival);
        if record.file.write_all(line.as_bytes()).is_err() {
            *current = None;
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::*;

    const HYPOTHESIS: TurnAudioArrival = TurnAudioArrival::Hypothesis { segment_id: 4 };
    const FINAL: TurnAudioArrival = TurnAudioArrival::Final { segment_id: 4 };
    const TURN_AUDIO: TurnAudioArrival = TurnAudioArrival::TurnAudio {
        segment_id: 4,
        final_segments: 1,
        samples: 16_000,
        speech_ms: 600,
        playback_overlap: true,
    };

    fn lines(path: &Path) -> Vec<Vec<String>> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| line.split('\t').map(str::to_owned).collect())
            .collect()
    }

    fn one_session(record: &TurnAudioRecord) {
        record.session_began();
        record.arrived(Duration::from_millis(12), HYPOTHESIS);
        record.arrived(Duration::from_millis(340), FINAL);
        record.arrived(Duration::from_millis(1_005), TURN_AUDIO);
    }

    #[test]
    fn the_file_is_created_owner_only_and_holds_one_line_per_arrival() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("turn-audio.tsv");
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        one_session(&TurnAudioRecord::new(path.clone()));
        let after = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();

        let metadata = std::fs::symlink_metadata(&path).unwrap();
        assert!(metadata.is_file());
        assert_eq!(metadata.permissions().mode() & 0o7777, 0o600);
        let lines = lines(&path);
        assert_eq!(lines.len(), 3);
        let start = &lines[0][0];
        let start_ms: u128 = start.parse().unwrap();
        assert!((before..=after).contains(&start_ms));
        assert!(lines.iter().all(|line| &line[0] == start));
        assert_eq!(lines[0][1..], ["12", "hypothesis", "4"]);
        assert_eq!(lines[1][1..], ["340", "final", "4"]);
        assert_eq!(
            lines[2][1..],
            ["1005", "turn-audio", "4", "1", "16000", "600", "1"]
        );
        assert!(std::fs::read_to_string(&path).unwrap().ends_with('\n'));
    }

    #[test]
    fn a_second_session_appends_under_its_own_start_time() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("turn-audio.tsv");
        let record = TurnAudioRecord::new(path.clone());
        record.session_began();
        record.arrived(Duration::from_millis(5), FINAL);
        // Far enough apart that the two starts are different milliseconds.
        std::thread::sleep(Duration::from_millis(20));
        record.session_began();
        record.arrived(
            Duration::from_millis(7),
            TurnAudioArrival::Final { segment_id: 1 },
        );

        let lines = lines(&path);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0][1..], ["5", "final", "4"]);
        assert_eq!(lines[1][1..], ["7", "final", "1"]);
        let first: u64 = lines[0][0].parse().unwrap();
        let second: u64 = lines[1][0].parse().unwrap();
        assert!(second > first, "{first} then {second}");
    }

    #[test]
    fn a_record_that_cannot_be_opened_or_written_never_touches_the_session() {
        let directory = tempfile::tempdir().unwrap();

        // A symbolic link: not followed, so its target stays empty.
        let target = directory.path().join("target.tsv");
        std::fs::write(&target, b"").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = directory.path().join("link.tsv");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        one_session(&TurnAudioRecord::new(link.clone()));
        assert!(std::fs::read(&target).unwrap().is_empty());
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());

        // An existing file readable by others is left as it was.
        let shared = directory.path().join("shared.tsv");
        std::fs::write(&shared, b"kept\n").unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o644)).unwrap();
        one_session(&TurnAudioRecord::new(shared.clone()));
        assert_eq!(std::fs::read(&shared).unwrap(), b"kept\n");
        assert_eq!(
            std::fs::metadata(&shared).unwrap().permissions().mode() & 0o7777,
            0o644
        );

        // An owner-only file with a second hard link is left as it was.
        let linked = directory.path().join("linked.tsv");
        std::fs::write(&linked, b"kept\n").unwrap();
        std::fs::set_permissions(&linked, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::hard_link(&linked, directory.path().join("other-name.tsv")).unwrap();
        one_session(&TurnAudioRecord::new(linked.clone()));
        assert_eq!(std::fs::read(&linked).unwrap(), b"kept\n");

        // A directory.
        let folder = directory.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        one_session(&TurnAudioRecord::new(folder.clone()));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);

        // The file's directory removed after the session began.
        let doomed = directory.path().join("doomed");
        std::fs::create_dir(&doomed).unwrap();
        let record = TurnAudioRecord::new(doomed.join("turn-audio.tsv"));
        record.session_began();
        std::fs::remove_dir_all(&doomed).unwrap();
        record.arrived(Duration::from_millis(1), HYPOTHESIS);
        record.arrived(Duration::from_millis(2), TURN_AUDIO);
        // A later session, whose file cannot be created, has no record either.
        one_session(&record);
        assert!(!doomed.exists());
    }

    #[test]
    fn lines_hold_only_digits_tabs_and_the_three_kind_words() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("turn-audio.tsv");
        let record = TurnAudioRecord::new(path.clone());
        record.session_began();
        record.arrived(Duration::ZERO, HYPOTHESIS);
        record.arrived(
            Duration::from_secs(3_600),
            TurnAudioArrival::Final {
                segment_id: u64::MAX,
            },
        );
        record.arrived(
            Duration::MAX,
            TurnAudioArrival::TurnAudio {
                segment_id: u64::MAX,
                final_segments: u16::MAX,
                samples: u32::MAX,
                speech_ms: u32::MAX,
                playback_overlap: false,
            },
        );

        let lines = lines(&path);
        assert_eq!(lines.len(), 3);
        for line in &lines {
            assert_eq!(line.len(), if line[2] == "turn-audio" { 8 } else { 4 });
            for (index, field) in line.iter().enumerate() {
                if index == 2 {
                    assert!(
                        ["hypothesis", "final", "turn-audio"].contains(&field.as_str()),
                        "{field}"
                    );
                } else {
                    assert!(
                        !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_digit()),
                        "{field}"
                    );
                }
            }
        }
        assert_eq!(lines[2][1], u64::MAX.to_string());
    }
}
