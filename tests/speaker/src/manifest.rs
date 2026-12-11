//! The manifest a deployer writes: audio files by integer id and the clips cut from them.
//! It holds no name. Unknown keys are refused.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::de::IgnoredAny;
use serde::Deserialize;

use crate::Failure;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFile {
    #[serde(default)]
    audio: Vec<Audio>,
    #[serde(default)]
    clip: Vec<Clip>,
    /// Read by a later measurement; accepted and ignored here.
    #[serde(default, rename = "enrol")]
    _enrol: Option<IgnoredAny>,
    #[serde(default, rename = "item")]
    _item: Option<IgnoredAny>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audio {
    pub id: u64,
    pub path: PathBuf,
    pub rate_hz: u32,
}

/// `[start, end)` in samples at the audio file's own rate.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    pub audio: u64,
    pub start: usize,
    pub end: usize,
    pub tag: String,
}

#[derive(Debug)]
pub struct Manifest {
    pub audio: BTreeMap<u64, Audio>,
    pub clips: Vec<Clip>,
}

pub const RATES_HZ: [u32; 2] = [16_000, 24_000];

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, Failure> {
        let file: ManifestFile = toml::from_str(text).map_err(|_| Failure::Manifest)?;
        let mut audio = BTreeMap::new();
        for entry in file.audio {
            if !entry.path.is_absolute() || !RATES_HZ.contains(&entry.rate_hz) {
                return Err(Failure::Manifest);
            }
            if audio.insert(entry.id, entry).is_some() {
                return Err(Failure::Manifest);
            }
        }
        let referenced: BTreeSet<u64> = file.clip.iter().map(|clip| clip.audio).collect();
        let clips_valid = file
            .clip
            .iter()
            .all(|clip| clip.start < clip.end && valid_tag(&clip.tag));
        if !clips_valid || !referenced.iter().all(|id| audio.contains_key(id)) {
            return Err(Failure::Manifest);
        }
        Ok(Self {
            audio,
            clips: file.clip,
        })
    }
}

/// `[a-z0-9-]{1,32}`.
fn valid_tag(tag: &str) -> bool {
    (1..=32).contains(&tag.len())
        && tag
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_lower_case_digits_and_hyphens_up_to_thirty_two() {
        assert!(valid_tag("two-3s-30"));
        assert!(valid_tag(&"a".repeat(32)));
        assert!(!valid_tag(""));
        assert!(!valid_tag(&"a".repeat(33)));
        assert!(!valid_tag("Two"));
        assert!(!valid_tag("two_3"));
    }

    #[test]
    fn enrol_and_item_tables_are_accepted_and_ignored() {
        let manifest = Manifest::parse(
            "[[audio]]\nid = 1\npath = \"/a.wav\"\nrate_hz = 24000\n\
             [[enrol]]\nanything = 1\n[[item]]\nanything = 2\n",
        )
        .unwrap();
        assert_eq!(manifest.audio.len(), 1);
        assert!(manifest.clips.is_empty());
    }

    #[test]
    fn duplicate_ids_and_empty_ranges_are_refused() {
        let audio = "[[audio]]\nid = 1\npath = \"/a.wav\"\nrate_hz = 16000\n";
        assert!(Manifest::parse(&format!("{audio}{audio}")).is_err());
        assert!(Manifest::parse(&format!(
            "{audio}[[clip]]\naudio = 1\nstart = 5\nend = 5\ntag = \"t\"\n"
        ))
        .is_err());
    }
}
