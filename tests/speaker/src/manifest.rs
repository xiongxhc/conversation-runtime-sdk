//! The manifest a deployer writes: audio files by integer id, the clips cut from them, the
//! enrolment runs and the items to score. People are integer labels; it holds no name.
//! Unknown keys are refused.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::Deserialize;

use crate::Failure;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFile {
    #[serde(default)]
    audio: Vec<Audio>,
    #[serde(default)]
    clip: Vec<Clip>,
    #[serde(default)]
    enrol: Vec<Enrol>,
    #[serde(default)]
    item: Vec<Item>,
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

/// One `people enrol` run: `[start, end)` of a 16 kHz file, for the person labelled `label`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Enrol {
    pub label: u32,
    pub audio: u64,
    pub start: usize,
    pub end: usize,
    #[serde(default = "main_tag")]
    pub set: String,
}

/// One utterance to score: `[start, end)` of a 16 or 24 kHz file, spoken by `label`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub label: u32,
    pub audio: u64,
    pub start: usize,
    pub end: usize,
    pub split: Split,
    pub condition: String,
    #[serde(default = "main_tag")]
    pub group: String,
    #[serde(default)]
    pub anchor: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
pub enum Split {
    #[serde(rename = "tune")]
    Tune,
    #[serde(rename = "held-out")]
    HeldOut,
}

impl Split {
    pub const fn word(self) -> &'static str {
        match self {
            Self::Tune => "tune",
            Self::HeldOut => "held-out",
        }
    }
}

fn main_tag() -> String {
    "main".to_owned()
}

#[derive(Debug)]
pub struct Manifest {
    pub audio: BTreeMap<u64, Audio>,
    pub clips: Vec<Clip>,
    pub enrol: Vec<Enrol>,
    pub items: Vec<Item>,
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
        let ranges = file
            .clip
            .iter()
            .map(|clip| (clip.audio, clip.start, clip.end))
            .chain(
                file.enrol
                    .iter()
                    .map(|enrol| (enrol.audio, enrol.start, enrol.end)),
            )
            .chain(
                file.item
                    .iter()
                    .map(|item| (item.audio, item.start, item.end)),
            );
        let mut referenced = BTreeSet::new();
        for (id, start, end) in ranges {
            if start >= end {
                return Err(Failure::Manifest);
            }
            referenced.insert(id);
        }
        let tags = file
            .clip
            .iter()
            .map(|clip| &clip.tag)
            .chain(file.enrol.iter().map(|enrol| &enrol.set))
            .chain(
                file.item
                    .iter()
                    .flat_map(|item| [&item.condition, &item.group]),
            );
        if !tags.into_iter().all(|tag| valid_tag(tag))
            || !referenced.iter().all(|id| audio.contains_key(id))
        {
            return Err(Failure::Manifest);
        }
        Ok(Self {
            audio,
            clips: file.clip,
            enrol: file.enrol,
            items: file.item,
        })
    }
}

/// `[a-z0-9-]{1,32}`.
pub fn valid_tag(tag: &str) -> bool {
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

    const AUDIO: &str = "[[audio]]\nid = 1\npath = \"/a.wav\"\nrate_hz = 24000\n";

    #[test]
    fn enrol_and_item_entries_take_their_defaults() {
        let manifest = Manifest::parse(&format!(
            "{AUDIO}[[enrol]]\nlabel = 3\naudio = 1\nstart = 0\nend = 9\n\
             [[item]]\nlabel = 3\naudio = 1\nstart = 1\nend = 9\nsplit = \"held-out\"\n\
             condition = \"room-room\"\n"
        ))
        .unwrap();
        assert_eq!(manifest.enrol[0].set, "main");
        let item = &manifest.items[0];
        assert_eq!(
            (item.label, item.split, item.anchor),
            (3, Split::HeldOut, false)
        );
        assert_eq!(item.group, "main");
    }

    #[test]
    fn enrol_and_item_entries_are_checked() {
        let item = "[[item]]\nlabel = 3\naudio = 1\nstart = 1\nend = 9\n";
        for broken in [
            format!("{AUDIO}[[enrol]]\nlabel = 3\naudio = 1\nstart = 0\nend = 9\nname = \"x\"\n"),
            format!("{AUDIO}[[enrol]]\nlabel = 3\naudio = 2\nstart = 0\nend = 9\n"),
            format!("{AUDIO}[[enrol]]\nlabel = 3\naudio = 1\nstart = 9\nend = 9\n"),
            format!("{AUDIO}[[enrol]]\nlabel = 3\naudio = 1\nstart = 0\nend = 9\nset = \"S\"\n"),
            format!("{AUDIO}{item}split = \"train\"\ncondition = \"c\"\n"),
            format!("{AUDIO}{item}split = \"tune\"\ncondition = \"\"\n"),
            format!("{AUDIO}{item}split = \"tune\"\ncondition = \"c\"\ngroup = \"a b\"\n"),
            format!("{AUDIO}{item}split = \"tune\"\n"),
            format!("{AUDIO}[[item]]\nlabel = -1\naudio = 1\nstart = 1\nend = 9\nsplit = \"tune\"\ncondition = \"c\"\n"),
        ] {
            assert!(Manifest::parse(&broken).is_err(), "{broken}");
        }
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
