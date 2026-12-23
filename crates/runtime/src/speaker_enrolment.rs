//! Enrols a person's voice from a recording. `decide_file_enrolment` is the pure decision
//! of which windows to keep, or why the run is refused; `FileEnrolment` runs it against
//! the people store, writing the whole run in one store operation or nothing at all.
//! This module never logs.

use std::sync::Arc;

use conversation_memory::{
    EnrolmentBatch, EnrolmentRunId, EnrolmentSubject, MemoryStoreErrorKind, NewPerson, PeopleStore,
    Person, PersonMaturity, PersonName, SignatureKey, SignatureRole, SignatureSource,
    VoiceSignatureDraft, MAX_PEOPLE, MAX_SIGNATURES_PER_PERSON,
};
use conversation_protocol::{
    PersonId, RuntimeError, RuntimeErrorKind, RuntimeStage, UnixTimestampMillis,
};
use tokio_util::sync::CancellationToken;

use crate::speaker_identity::usable;
use crate::speaker_matching::{
    classify, cosine, normalized, IdentityPolicy, VoiceDirectory, VoiceEvidence,
};
use crate::speaker_names::clean_name;
use crate::speaker_windows::{speech_windows, SpeechWindow};
use crate::{name_key, SpeakerIdentityError, VoiceEmbedder};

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
    /// A mature person or the owner with no voice from the current model, and a clip whose
    /// kept speech is under `maturity_speech_ms` or whose kept windows are fewer than the
    /// run's minimum for maturity.
    ShortOfMaturity,
    MatchesAnotherPerson(PersonId),
    NotOneVoice,
    DoesNotMatchTarget {
        closest: Option<PersonId>,
    },
    NoRoom,
    PeopleLimit,
    StoreChanged,
}

impl EnrolmentRefusal {
    /// The fixed word a report prints for the refusal.
    pub const fn code(self) -> &'static str {
        match self {
            Self::NoSpeech => "no-speech",
            Self::InvalidName => "invalid-name",
            Self::NameTaken => "name-taken",
            Self::UnknownPerson => "unknown-person",
            Self::ShortOfMaturity => "short-of-maturity",
            Self::MatchesAnotherPerson(_) => "matches-another-person",
            Self::NotOneVoice => "not-one-voice",
            Self::DoesNotMatchTarget { .. } => "does-not-match-target",
            Self::NoRoom => "no-room",
            Self::PeopleLimit => "people-limit",
            Self::StoreChanged => "store-changed",
        }
    }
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

/// The name a file enrolment stores for a new person, cleaned as a spoken name is: trimmed,
/// with no control character, and with something comparable in it. `None` when it cannot be
/// stored.
pub fn enrolment_name(display: &str) -> Option<PersonName> {
    let display = clean_name(display)?;
    PersonName::new(display, name_key(display)?).ok()
}

/// Embeds each window of speech in order. Every embedding must be usable and of one size:
/// `dimension` when the store already holds signatures of this model, otherwise the first
/// window's. A size the directory cannot score would read as nobody stored and skip every
/// check against other people.
pub async fn embed_speech_windows(
    embedder: &dyn VoiceEmbedder,
    windows: Vec<SpeechWindow>,
    dimension: Option<usize>,
    cancellation: &CancellationToken,
) -> Result<Vec<WindowVoice>, SpeakerIdentityError> {
    let mut voices: Vec<WindowVoice> = Vec::with_capacity(windows.len());
    for window in windows {
        let embedding = embedder
            .embed(window.samples, cancellation.clone())
            .await
            .map_err(SpeakerIdentityError::Embedder)?;
        if !usable(&embedding) {
            return Err(configuration_error(
                "the voice embedding of a window is empty, not finite or silent",
            ));
        }
        let expected = dimension.or_else(|| voices.first().map(|first| first.embedding.len()));
        if expected.is_some_and(|expected| expected != embedding.len()) {
            return Err(configuration_error(
                "the voice embeddings of a clip differ in size from each other or from the stored signatures",
            ));
        }
        voices.push(WindowVoice {
            embedding,
            speech_ms: window.speech_ms,
        });
    }
    Ok(voices)
}

/// Who a file enrolment is for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileEnrolmentTarget {
    /// A person the run creates under this name.
    NewPerson {
        display: String,
    },
    /// An existing person, by identifier. `PersonId::OWNER` is the owner.
    Person(PersonId),
    Owner,
}

/// Enrols voices from recordings under the live identity rules.
pub struct FileEnrolment {
    pub store: Arc<dyn PeopleStore>,
    pub key: Arc<SignatureKey>,
    pub embedder: Arc<dyn VoiceEmbedder>,
    pub policy: IdentityPolicy,
    /// The share of a clip's windows that must be kept for the run to store anything.
    pub min_kept_share: f32,
    /// The kept windows one clip needs before it can make a person mature, or give the
    /// owner a first voice from the current model.
    pub min_mature_windows: usize,
}

pub struct FileEnrolmentRequest {
    pub target: FileEnrolmentTarget,
    /// 16 kHz mono.
    pub samples: Vec<f32>,
    /// When the run started: every stored sample's time and the run's identifier.
    pub at: UnixTimestampMillis,
    /// Reports what the run would store and stores nothing.
    pub check: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileEnrolmentOutcome {
    Stored,
    WouldStore,
    Refused(EnrolmentRefusal),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileEnrolmentReport {
    /// `None` for a new person who was not created and for an unknown person.
    pub person: Option<PersonId>,
    /// Windows of speech cut from the clip.
    pub windows: usize,
    /// Windows stored, or that would be stored; zero for a refused run.
    pub kept: usize,
    pub not_matching: usize,
    pub over_limit: usize,
    /// Speech at the end of each stretch too short to make a window, summed.
    pub dropped_ms: u32,
    /// Speech of the kept windows; zero for a refused run.
    pub stored_speech_ms: u32,
    /// What the person is, or would be, after the run; `None` without a person.
    pub maturity: Option<PersonMaturity>,
    /// A known person the clip also sounds like.
    pub resembles: Option<PersonId>,
    pub outcome: FileEnrolmentOutcome,
}

impl FileEnrolmentReport {
    fn refused(
        person: Option<PersonId>,
        maturity: Option<PersonMaturity>,
        refusal: EnrolmentRefusal,
    ) -> Self {
        Self {
            person,
            windows: 0,
            kept: 0,
            not_matching: 0,
            over_limit: 0,
            dropped_ms: 0,
            stored_speech_ms: 0,
            maturity,
            resembles: None,
            outcome: FileEnrolmentOutcome::Refused(refusal),
        }
    }
}

/// The run's target once it is known to be enrollable.
enum Target {
    New(PersonName),
    Existing(Person),
}

impl FileEnrolment {
    /// Stores the whole run in one store operation, or nothing. A refusal is a report; an
    /// error means the run could not be judged or written. A run whose token is cancelled
    /// before the rules have judged it stores nothing.
    pub async fn run(
        &self,
        request: FileEnrolmentRequest,
        cancellation: CancellationToken,
    ) -> Result<FileEnrolmentReport, SpeakerIdentityError> {
        // A run entered already cancelled is cancelled, not judged.
        if cancellation.is_cancelled() {
            return Err(SpeakerIdentityError::Cancelled);
        }

        // 1. Configuration. Written so that a share that is not a number fails.
        self.policy
            .validate()
            .map_err(SpeakerIdentityError::Configuration)?;
        if !(self.min_kept_share > 0.0 && self.min_kept_share <= 1.0) {
            return Err(configuration_error(
                "speaker identity file kept share must be above 0 and at most 1",
            ));
        }
        if self.min_mature_windows == 0 {
            return Err(configuration_error(
                "speaker identity file mature windows must be at least 1",
            ));
        }

        // 2. The target, before any audio is processed.
        let target = match &request.target {
            FileEnrolmentTarget::NewPerson { display } => {
                let Some(name) = enrolment_name(display) else {
                    return Ok(FileEnrolmentReport::refused(
                        None,
                        None,
                        EnrolmentRefusal::InvalidName,
                    ));
                };
                if !self.store.people_named(name.key())?.is_empty() {
                    return Ok(FileEnrolmentReport::refused(
                        None,
                        None,
                        EnrolmentRefusal::NameTaken,
                    ));
                }
                if self.store.people()?.len() >= MAX_PEOPLE {
                    return Ok(FileEnrolmentReport::refused(
                        None,
                        None,
                        EnrolmentRefusal::PeopleLimit,
                    ));
                }
                Ok(Target::New(name))
            }
            FileEnrolmentTarget::Owner => self.existing(PersonId::OWNER)?,
            FileEnrolmentTarget::Person(person) => self.existing(*person)?,
        };
        let target = match target {
            Ok(target) => target,
            Err(refusal) => return Ok(refusal),
        };
        let (person, owner, maturity) = match &target {
            Target::New(_) => (None, false, PersonMaturity::Provisional),
            Target::Existing(person) => (Some(person.id()), person.is_owner(), person.maturity()),
        };
        // The owner is trusted without being mature, as the identity engine treats them.
        let trusted = owner || maturity == PersonMaturity::Mature;
        let existing_maturity = person.map(|_| maturity);

        // 3. What the store holds. The count, of every model, is read before the signatures:
        // a sample added between the two reads is then judged against but not counted, so the
        // write sees a changed count and refuses, rather than storing against a voice the
        // rules never saw.
        let held = match person {
            None => 0,
            Some(person) => self
                .store
                .signature_source_counts()?
                .into_iter()
                .find(|(holder, _)| *holder == person)
                .map_or(0, |(_, counts)| counts.conversation + counts.file),
        };
        let model = self.embedder.model();
        let signatures = self.store.signatures(&self.key, model)?;
        let directory =
            VoiceDirectory::new(&signatures).map_err(SpeakerIdentityError::Configuration)?;
        let held_of_model = person.map_or(0, |person| {
            signatures
                .iter()
                .filter(|sample| sample.person() == person)
                .count()
        });
        // A target with no sample from the current model, a mature person or the owner
        // included, has no voice: after a change of model they are enrolled again as such.
        let voice = match person {
            Some(person) if held_of_model > 0 => {
                if trusted {
                    TargetVoice::Trusted(person)
                } else {
                    TargetVoice::Provisional(person)
                }
            }
            _ => TargetVoice::None,
        };

        // 4. Cut and embed the clip. The rules rely on every embedding being usable and of
        // one size with the stored signatures.
        let cut = speech_windows(&request.samples, self.policy.min_sample_ms);
        let windows = embed_speech_windows(
            self.embedder.as_ref(),
            cut.windows,
            directory.dimension(),
            &cancellation,
        )
        .await?;

        // 5. Room. The per-person limit bounds the samples of one model.
        let free = MAX_SIGNATURES_PER_PERSON.saturating_sub(held_of_model);
        let cap = self.policy.refinement_cap;
        let room = match voice {
            TargetVoice::Trusted(person) => EnrolmentRoom {
                enrolment: 0,
                refinement: cap.saturating_sub(directory.refinements(person)).min(free),
            },
            TargetVoice::None | TargetVoice::Provisional(_) => EnrolmentRoom {
                enrolment: free.saturating_sub(cap),
                refinement: 0,
            },
        };

        // 6. The rules.
        let decision = decide_file_enrolment(
            voice,
            &windows,
            &directory,
            &self.policy,
            self.min_kept_share,
            room,
        );
        // Nothing after this point waits, so a run not cancelled here is written whole.
        if cancellation.is_cancelled() {
            return Err(SpeakerIdentityError::Cancelled);
        }
        let refused = |refusal| FileEnrolmentReport {
            windows: windows.len(),
            not_matching: decision.not_matching,
            over_limit: decision.over_limit,
            dropped_ms: cut.dropped_ms,
            resembles: decision.resembles,
            ..FileEnrolmentReport::refused(person, existing_maturity, refusal)
        };
        if let Some(refusal) = decision.refusal {
            return Ok(refused(refusal));
        }
        // The owner cannot be marked for review and an owner enrolment cannot be undone, so
        // a clip that resembles a known person is refused for the owner instead.
        if let (true, Some(resembled)) = (owner, decision.resembles) {
            return Ok(refused(EnrolmentRefusal::MatchesAnotherPerson(resembled)));
        }

        // 7. Maturity. One clip makes a person mature only from enough kept windows. The
        // owner is never marked mature, and a mature person is never made provisional: one
        // with no voice from the current model is enrolled again only from a clip whose kept
        // speech and windows reach maturity on their own. The owner, trusted without
        // maturity, gets a first voice from the current model only from such a clip too.
        let kept_speech_ms: u64 = decision
            .kept
            .iter()
            .map(|kept| u64::from(windows[kept.index].speech_ms))
            .sum();
        let enough_windows = decision.kept.len() >= self.min_mature_windows;
        let enrolled_again = person.is_some() && !owner && voice == TargetVoice::None;
        let owners_first_voice = owner && voice == TargetVoice::None;
        if ((enrolled_again && maturity == PersonMaturity::Mature) || owners_first_voice)
            && (kept_speech_ms < u64::from(self.policy.maturity_speech_ms) || !enough_windows)
        {
            return Ok(refused(EnrolmentRefusal::ShortOfMaturity));
        }
        let stored_speech_ms = person.map_or(0, |person| directory.speech_ms(person));
        let mark_mature = !trusted
            && enough_windows
            && stored_speech_ms + kept_speech_ms >= u64::from(self.policy.maturity_speech_ms);

        // 8. Write once, or not at all.
        let run = SignatureSource::File(EnrolmentRunId::new(request.at.get().unsigned_abs()));
        let samples = decision
            .kept
            .iter()
            .map(|kept| {
                let window = &windows[kept.index];
                VoiceSignatureDraft::new(
                    model.clone(),
                    kept.role,
                    window.embedding.clone(),
                    window.speech_ms,
                    request.at,
                    run,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut report = FileEnrolmentReport {
            person,
            windows: windows.len(),
            kept: decision.kept.len(),
            not_matching: decision.not_matching,
            over_limit: decision.over_limit,
            dropped_ms: cut.dropped_ms,
            stored_speech_ms: u32::try_from(kept_speech_ms).unwrap_or(u32::MAX),
            maturity: Some(if mark_mature {
                PersonMaturity::Mature
            } else {
                maturity
            }),
            resembles: decision.resembles,
            outcome: FileEnrolmentOutcome::WouldStore,
        };
        if request.check {
            return Ok(report);
        }

        let new = matches!(target, Target::New(_));
        let subject = match target {
            Target::New(name) => EnrolmentSubject::New(NewPerson::new(
                name,
                decision.resembles.is_some(),
                request.at,
            )),
            Target::Existing(person) => EnrolmentSubject::Existing {
                person: person.id(),
                expected_signatures: held,
                expected_maturity: person.maturity(),
            },
        };
        let batch = EnrolmentBatch {
            subject,
            samples,
            mark_mature,
            // A person with no voice from the current model whose clip also sounds like
            // someone known. A new person carries the same flag in `NewPerson`.
            mark_for_review: enrolled_again && decision.resembles.is_some(),
        };
        match self.store.apply_enrolment(&self.key, batch) {
            Ok(stored) => {
                report.person = Some(stored.id());
                report.maturity = Some(stored.maturity());
                report.outcome = FileEnrolmentOutcome::Stored;
                Ok(report)
            }
            Err(error) => {
                let refusal = match (error.kind(), new) {
                    (MemoryStoreErrorKind::Conflict, true) => EnrolmentRefusal::NameTaken,
                    (MemoryStoreErrorKind::Conflict, false) => EnrolmentRefusal::StoreChanged,
                    (MemoryStoreErrorKind::LimitExceeded, true) => EnrolmentRefusal::PeopleLimit,
                    (MemoryStoreErrorKind::LimitExceeded, false) => EnrolmentRefusal::NoRoom,
                    (MemoryStoreErrorKind::NotFound, _) => {
                        return Ok(FileEnrolmentReport {
                            person: None,
                            maturity: None,
                            ..refused(EnrolmentRefusal::UnknownPerson)
                        });
                    }
                    _ => return Err(error.into()),
                };
                Ok(refused(refusal))
            }
        }
    }

    /// An existing person, or the report refusing an unknown one.
    fn existing(
        &self,
        person: PersonId,
    ) -> Result<Result<Target, FileEnrolmentReport>, SpeakerIdentityError> {
        match self.store.person(person) {
            Ok(person) => Ok(Ok(Target::Existing(person))),
            Err(error) if error.kind() == MemoryStoreErrorKind::NotFound => Ok(Err(
                FileEnrolmentReport::refused(None, None, EnrolmentRefusal::UnknownPerson),
            )),
            Err(error) => Err(error.into()),
        }
    }
}

fn configuration_error(message: &'static str) -> SpeakerIdentityError {
    SpeakerIdentityError::Configuration(RuntimeError::new(
        RuntimeErrorKind::Configuration,
        RuntimeStage::Memory,
        message,
    ))
}
