//! Decides which windows of a recording enrol a person's voice, or why the run is
//! refused. A pure decision: it reads nothing but its arguments and never logs.

use conversation_memory::SignatureRole;
use conversation_protocol::PersonId;

use crate::speaker_matching::{
    classify, cosine, normalized, IdentityPolicy, VoiceDirectory, VoiceEvidence,
};

/// The voice of one window of speech cut from the clip.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowVoice {
    pub embedding: Vec<f32>,
    pub speech_ms: u32,
}

/// What the store already holds for the run's target.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetVoice {
    /// No sample from the current model.
    None,
    Provisional(PersonId),
    /// A mature person, or the owner, who has a voice.
    Trusted(PersonId),
}

/// How many samples of each role the target can still take.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EnrolmentRoom {
    pub enrolment: usize,
    pub refinement: usize,
}

/// A window to store, by its position in the clip.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeptWindow {
    pub index: usize,
    pub role: SignatureRole,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnrolmentRefusal {
    NoSpeech,
    InvalidName,
    NameTaken,
    UnknownPerson,
    MatureWithoutCurrentModel,
    MatchesAnotherPerson(PersonId),
    NotOneVoice,
    DoesNotMatchTarget { closest: Option<PersonId> },
    NoRoom,
    PeopleLimit,
    StoreChanged,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileEnrolmentDecision {
    /// In storing order; the anchor first when there is one.
    pub kept: Vec<KeptWindow>,
    /// Windows that were judged and did not pass. Zero when the run is refused before any
    /// window is judged.
    pub not_matching: usize,
    /// Passing windows beyond the room.
    pub over_limit: usize,
    /// `Some` means `kept` is empty.
    pub refusal: Option<EnrolmentRefusal>,
    /// The known person the clip also sounds like, for the caller to flag a possible
    /// duplicate. Only a target with no voice resembles anyone: the clip is a possible
    /// match for this person, short of the confident match that refuses the run. Set
    /// whether or not the run is then refused for the share or the room.
    pub resembles: Option<PersonId>,
}

/// Every window's embedding is usable and has the directory's dimension; the caller checks.
pub fn decide_file_enrolment(
    target: TargetVoice,
    windows: &[WindowVoice],
    directory: &VoiceDirectory,
    policy: &IdentityPolicy,
    min_kept_share: f32,
    room: EnrolmentRoom,
) -> FileEnrolmentDecision {
    if windows.is_empty() {
        return refused(EnrolmentRefusal::NoSpeech, 0, 0, None);
    }
    let evidence = |embedding: &[f32]| {
        directory
            .scores(embedding)
            .map_or(VoiceEvidence::Unknown, |scores| classify(&scores, policy))
    };
    let clip = evidence(&clip_voice(windows));
    let resembles = match (target, &clip) {
        (TargetVoice::None, &VoiceEvidence::Possible { person, .. }) => Some(person),
        _ => None,
    };

    // Passing windows in storing order.
    let passed: Vec<usize> = match target {
        TargetVoice::None => {
            if let VoiceEvidence::Confident { person, .. } = clip {
                return refused(EnrolmentRefusal::MatchesAnotherPerson(person), 0, 0, None);
            }
            let anchor = most_typical(windows);
            let anchor_voice = &windows[anchor].embedding;
            // The anchor's cosine to itself is 1, which no known person can exceed, so it
            // always passes; it is placed first rather than re-tested against rounding.
            let others = (0..windows.len()).filter(|&index| {
                if index == anchor {
                    return false;
                }
                let embedding = &windows[index].embedding;
                let score = cosine(embedding, anchor_voice);
                let someone_better = directory
                    .scores(embedding)
                    .is_some_and(|scores| scores.first().is_some_and(|&(_, best)| best > score));
                score >= policy.anchor_score && !someone_better
            });
            std::iter::once(anchor).chain(others).collect()
        }
        TargetVoice::Provisional(person) => (0..windows.len())
            .filter(|&index| {
                let embedding = &windows[index].embedding;
                let near_anchor = directory
                    .anchor(person)
                    .is_some_and(|anchor| cosine(embedding, anchor) >= policy.anchor_score);
                let best = directory
                    .scores(embedding)
                    .is_some_and(|scores| scores.first().is_some_and(|&(best, _)| best == person));
                near_anchor && best
            })
            .collect(),
        TargetVoice::Trusted(person) => (0..windows.len())
            .filter(|&index| {
                matches!(
                    evidence(&windows[index].embedding),
                    VoiceEvidence::Confident { person: matched, .. } if matched == person
                )
            })
            .collect(),
    };

    let not_matching = windows.len() - passed.len();
    // Nothing passing never meets the share, whatever the share; and the comparison is
    // written so that a share that is not a number fails rather than passes.
    let share_met =
        !passed.is_empty() && passed.len() as f32 / windows.len() as f32 >= min_kept_share;
    if !share_met {
        let refusal = match target {
            TargetVoice::None => EnrolmentRefusal::NotOneVoice,
            TargetVoice::Provisional(person) | TargetVoice::Trusted(person) => {
                EnrolmentRefusal::DoesNotMatchTarget {
                    closest: closest_other(&clip, person),
                }
            }
        };
        return refused(refusal, not_matching, 0, resembles);
    }

    let room = match target {
        TargetVoice::None | TargetVoice::Provisional(_) => room.enrolment,
        TargetVoice::Trusted(_) => room.refinement,
    };
    if room == 0 {
        return refused(
            EnrolmentRefusal::NoRoom,
            not_matching,
            passed.len(),
            resembles,
        );
    }
    let over_limit = passed.len().saturating_sub(room);
    let kept = passed
        .into_iter()
        .take(room)
        .enumerate()
        .map(|(position, index)| KeptWindow {
            index,
            role: match target {
                TargetVoice::None if position == 0 => SignatureRole::Anchor,
                TargetVoice::None | TargetVoice::Provisional(_) => SignatureRole::Enrolment,
                TargetVoice::Trusted(_) => SignatureRole::Refinement,
            },
        })
        .collect();
    FileEnrolmentDecision {
        kept,
        not_matching,
        over_limit,
        refusal: None,
        resembles,
    }
}

fn refused(
    refusal: EnrolmentRefusal,
    not_matching: usize,
    over_limit: usize,
    resembles: Option<PersonId>,
) -> FileEnrolmentDecision {
    FileEnrolmentDecision {
        kept: Vec::new(),
        not_matching,
        over_limit,
        refusal: Some(refusal),
        resembles,
    }
}

/// The person the clip is confident or possible for, when that is not the target.
fn closest_other(clip: &VoiceEvidence, target: PersonId) -> Option<PersonId> {
    match *clip {
        VoiceEvidence::Confident { person, .. } | VoiceEvidence::Possible { person, .. }
            if person != target =>
        {
            Some(person)
        }
        _ => None,
    }
}

/// The window with the highest mean cosine to all windows; ties go to the lowest index.
/// The sum ranks the windows the same as the mean.
fn most_typical(windows: &[WindowVoice]) -> usize {
    let typicality = |window: &WindowVoice| -> f32 {
        windows
            .iter()
            .map(|other| cosine(&window.embedding, &other.embedding))
            .sum()
    };
    let mut best = 0;
    let mut best_total = typicality(&windows[0]);
    for (index, window) in windows.iter().enumerate().skip(1) {
        let total = typicality(window);
        if total > best_total {
            best = index;
            best_total = total;
        }
    }
    best
}

/// The normalised mean of the normalised window embeddings.
fn clip_voice(windows: &[WindowVoice]) -> Vec<f32> {
    let mut sum = vec![0.0; windows[0].embedding.len()];
    for window in windows {
        for (total, value) in sum.iter_mut().zip(normalized(&window.embedding)) {
            *total += value;
        }
    }
    normalized(&sum)
}
