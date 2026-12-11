//! The rules that decide which windows of a recording enrol a voice.
//!
//! Embeddings have five axes. Chris is stored on the first and Jack on the second unless a
//! test says otherwise. A new voice lives in the plane of the third and fourth axes, where
//! `plane(degrees)` is a unit vector at that angle; the cosine of two plane vectors is the
//! cosine of the angle between them. The fifth axis is a stranger nobody has stored.

use conversation_memory::{
    NewPerson, PeopleStore, PersonName, SignatureKey, SignatureModel, SignatureRole,
    SignatureSource, SqliteMemoryStore, VoiceSignatureDraft,
};
use conversation_protocol::{PersonId, SessionId, UnixTimestampMillis};
use conversation_runtime::{
    cosine, decide_file_enrolment, EnrolmentRefusal, EnrolmentRoom, FileEnrolmentDecision,
    IdentityPolicy, KeptWindow, TargetVoice, VoiceDirectory, WindowVoice,
};
use tempfile::{tempdir, TempDir};
use SignatureRole::{Anchor, Enrolment, Refinement};

const CHRIS: [f32; 5] = [1.0, 0.0, 0.0, 0.0, 0.0];
const JACK: [f32; 5] = [0.0, 1.0, 0.0, 0.0, 0.0];
const STRANGER: [f32; 5] = [0.0, 0.0, 0.0, 0.0, 1.0];
const SHARE: f32 = 0.75;
const ROOM: EnrolmentRoom = EnrolmentRoom {
    enrolment: 10,
    refinement: 3,
};

fn policy() -> IdentityPolicy {
    IdentityPolicy {
        confident_score: 0.80,
        possible_score: 0.60,
        margin: 0.10,
        anchor_score: 0.85,
        min_sample_ms: 1_500,
        maturity_speech_ms: 5_000,
        refinement_cap: 3,
    }
}

fn plane(degrees: f32) -> [f32; 5] {
    let radians = degrees.to_radians();
    [0.0, 0.0, radians.cos(), radians.sin(), 0.0]
}

fn windows(embeddings: &[[f32; 5]]) -> Vec<WindowVoice> {
    embeddings
        .iter()
        .map(|embedding| WindowVoice {
            embedding: embedding.to_vec(),
            speech_ms: 5_000,
        })
        .collect()
}

fn kept(entries: &[(usize, SignatureRole)]) -> Vec<KeptWindow> {
    entries
        .iter()
        .map(|&(index, role)| KeptWindow { index, role })
        .collect()
}

fn accepted(entries: &[(usize, SignatureRole)], not_matching: usize) -> FileEnrolmentDecision {
    FileEnrolmentDecision {
        kept: kept(entries),
        not_matching,
        over_limit: 0,
        refusal: None,
        resembles: None,
    }
}

fn refused(
    refusal: EnrolmentRefusal,
    not_matching: usize,
    over_limit: usize,
) -> FileEnrolmentDecision {
    FileEnrolmentDecision {
        kept: Vec::new(),
        not_matching,
        over_limit,
        refusal: Some(refusal),
        resembles: None,
    }
}

fn decide(
    target: TargetVoice,
    clip: &[[f32; 5]],
    directory: &VoiceDirectory,
    room: EnrolmentRoom,
) -> FileEnrolmentDecision {
    decide_file_enrolment(target, &windows(clip), directory, &policy(), SHARE, room)
}

struct Fixture {
    _temporary: TempDir,
    store: SqliteMemoryStore,
    key: SignatureKey,
    model: SignatureModel,
}

impl Fixture {
    fn new() -> Self {
        let temporary = tempdir().unwrap();
        let store =
            SqliteMemoryStore::initialize(temporary.path().join("runtime.sqlite3")).unwrap();
        Self {
            _temporary: temporary,
            store,
            key: SignatureKey::from_hex(&"11".repeat(32)).unwrap(),
            model: SignatureModel::new("ecapa", "1").unwrap(),
        }
    }

    fn person(&self, name: &str) -> PersonId {
        self.store
            .create_person(NewPerson::new(
                PersonName::new(name, name.to_lowercase()).unwrap(),
                false,
                UnixTimestampMillis::new(1_000).unwrap(),
            ))
            .unwrap()
            .id()
    }

    fn sample(&self, person: PersonId, role: SignatureRole, embedding: &[f32]) {
        self.store
            .add_signature(
                &self.key,
                person,
                VoiceSignatureDraft::new(
                    self.model.clone(),
                    role,
                    embedding.to_vec(),
                    2_000,
                    UnixTimestampMillis::new(1_000).unwrap(),
                    SignatureSource::Conversation(SessionId::new(1)),
                )
                .unwrap(),
            )
            .unwrap();
    }

    fn directory(&self) -> VoiceDirectory {
        VoiceDirectory::new(&self.store.signatures(&self.key, &self.model).unwrap()).unwrap()
    }
}

/// Chris on the first axis and Jack on the second, each with only an anchor.
fn chris_and_jack() -> (Fixture, PersonId, PersonId) {
    let fixture = Fixture::new();
    let chris = fixture.person("Chris");
    let jack = fixture.person("Jack");
    fixture.sample(chris, SignatureRole::Anchor, &CHRIS);
    fixture.sample(jack, SignatureRole::Anchor, &JACK);
    (fixture, chris, jack)
}

#[test]
fn no_windows_is_no_speech() {
    let (fixture, chris, _jack) = chris_and_jack();
    let directory = fixture.directory();
    for target in [
        TargetVoice::None,
        TargetVoice::Provisional(chris),
        TargetVoice::Trusted(chris),
    ] {
        assert_eq!(
            decide(target, &[], &directory, ROOM),
            refused(EnrolmentRefusal::NoSpeech, 0, 0),
            "{target:?}"
        );
    }
}

#[test]
fn a_clean_clip_for_a_new_person_keeps_every_window_with_one_anchor_first() {
    let (fixture, _chris, _jack) = chris_and_jack();
    // Windows at 10, 0 and -10 degrees. Summed cosine to all windows:
    // 10 deg: 1 + cos 10 + cos 20 = 1 + 0.985 + 0.940 = 2.925
    //  0 deg: cos 10 + 1 + cos 10 = 2.970 (the anchor)
    // -10 deg: 2.925. Both others are cos 10 = 0.985 >= 0.85 from the anchor, and Chris
    // and Jack score 0 for every window.
    let decision = decide(
        TargetVoice::None,
        &[plane(10.0), plane(0.0), plane(-10.0)],
        &fixture.directory(),
        ROOM,
    );
    assert_eq!(
        decision,
        accepted(&[(1, Anchor), (0, Enrolment), (2, Enrolment)], 0)
    );
    let anchors = decision
        .kept
        .iter()
        .filter(|window| window.role == Anchor)
        .count();
    assert_eq!(anchors, 1);
}

#[test]
fn the_anchor_is_the_most_typical_window_not_the_first() {
    let (fixture, _chris, _jack) = chris_and_jack();
    // An outlier first window at 30 degrees, then 0 and -10. Summed cosines:
    //  30 deg: 1 + cos 30 + cos 40 = 1 + 0.866 + 0.766 = 2.632
    //   0 deg: cos 30 + 1 + cos 10 = 0.866 + 1 + 0.985 = 2.851 (the anchor)
    // -10 deg: cos 40 + cos 10 + 1 = 2.751
    // From the 0 degree anchor both others pass (0.866 and 0.985 >= 0.85). Had the first
    // window been the anchor, the -10 degree window (cos 40 = 0.766) would have failed.
    let decision = decide(
        TargetVoice::None,
        &[plane(30.0), plane(0.0), plane(-10.0)],
        &fixture.directory(),
        ROOM,
    );
    assert_eq!(
        decision,
        accepted(&[(1, Anchor), (0, Enrolment), (2, Enrolment)], 0)
    );
}

#[test]
fn a_clip_that_is_confidently_someone_else_is_refused_and_names_them() {
    let (fixture, _chris, jack) = chris_and_jack();
    // Each window is Jack's axis plus 0.05 on one other axis. The clip's voice scores
    // about 0.9996 for Jack and 0.017 for Chris: confident for Jack.
    let decision = decide(
        TargetVoice::None,
        &[
            [0.05, 1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.05, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.05, 0.0],
        ],
        &fixture.directory(),
        ROOM,
    );
    assert_eq!(
        decision,
        refused(EnrolmentRefusal::MatchesAnotherPerson(jack), 0, 0)
    );
}

#[test]
fn a_two_voice_clip_is_not_one_voice() {
    let (fixture, _chris, _jack) = chris_and_jack();
    // Two windows on the third axis and two on the stranger's fifth axis. Every window's
    // summed cosine is 1 + 1 + 0 + 0 = 2, so the tie goes to window 0. Windows 0 and 2
    // pass (cos 1), windows 1 and 3 do not (cos 0): 2 of 4 = 0.5 < 0.75. The clip's voice
    // scores 0 for Chris and Jack, so it is not refused as someone else.
    let decision = decide(
        TargetVoice::None,
        &[plane(0.0), STRANGER, plane(0.0), STRANGER],
        &fixture.directory(),
        ROOM,
    );
    assert_eq!(decision, refused(EnrolmentRefusal::NotOneVoice, 2, 0));
}

#[test]
fn a_window_another_known_person_matches_better_is_not_kept() {
    // Jack is stored in the new voice's plane at 50 degrees.
    let fixture = Fixture::new();
    let jack = fixture.person("Jack");
    fixture.sample(jack, SignatureRole::Anchor, &plane(50.0));
    // Windows at 0, 30, 2 and -2 degrees. Summed cosines:
    //   0 deg: 1 + cos 30 + cos 2 + cos 2 = 1 + 0.866 + 0.999 + 0.999 = 3.865
    //  30 deg: cos 30 + 1 + cos 28 + cos 32 = 0.866 + 1 + 0.883 + 0.848 = 3.597
    //   2 deg: cos 2 + cos 28 + 1 + cos 4 = 0.999 + 0.883 + 1 + 0.998 = 3.880 (the anchor)
    //  -2 deg: cos 2 + cos 32 + cos 4 + 1 = 3.845
    // The 30 degree window is cos 28 = 0.883 >= 0.85 from the anchor, but Jack scores it
    // cos 20 = 0.940, above 0.883, so it is not kept. Jack scores the others cos 50 = 0.643
    // and cos 52 = 0.616, below their 0.999 and 0.998. The clip's voice is at about 7.4
    // degrees: Jack scores it cos 42.6 = 0.736, only possible, so no refusal as Jack, and
    // the clip resembles him.
    let clip = [plane(0.0), plane(30.0), plane(2.0), plane(-2.0)];
    assert_eq!(
        decide(TargetVoice::None, &clip, &fixture.directory(), ROOM),
        FileEnrolmentDecision {
            resembles: Some(jack),
            ..accepted(&[(2, Anchor), (0, Enrolment), (3, Enrolment)], 1)
        }
    );
    // Without Jack the same window is kept.
    assert_eq!(
        decide(
            TargetVoice::None,
            &clip,
            &VoiceDirectory::new(&[]).unwrap(),
            ROOM
        ),
        accepted(
            &[(2, Anchor), (0, Enrolment), (1, Enrolment), (3, Enrolment)],
            0
        )
    );
}

#[test]
fn one_stray_window_in_four_still_passes_the_share_and_is_counted() {
    let (fixture, _chris, _jack) = chris_and_jack();
    // Windows at 0 degrees, the stranger, 10 and -10 degrees. Summed cosines:
    //   0 deg: 1 + 0 + cos 10 + cos 10 = 2.970 (the anchor)
    //  stranger: 0 + 1 + 0 + 0 = 1
    //  10 deg and -10 deg: cos 10 + 0 + 1 + cos 20 = 2.925
    // The stranger is cos 0 from the anchor and fails; the others pass at cos 10 = 0.985.
    // 3 of 4 = 0.75, exactly the share.
    let clip = [plane(0.0), STRANGER, plane(10.0), plane(-10.0)];
    let directory = fixture.directory();
    assert_eq!(
        decide(TargetVoice::None, &clip, &directory, ROOM),
        accepted(&[(0, Anchor), (2, Enrolment), (3, Enrolment)], 1)
    );
    // Just above the share, the same clip is refused.
    assert_eq!(
        decide_file_enrolment(
            TargetVoice::None,
            &windows(&clip),
            &directory,
            &policy(),
            0.76,
            ROOM
        ),
        refused(EnrolmentRefusal::NotOneVoice, 1, 0)
    );
}

#[test]
fn window_order_does_not_change_which_windows_are_kept() {
    // The clip and directory of the Jack-shadowed test, forwards and reversed.
    let fixture = Fixture::new();
    let jack = fixture.person("Jack");
    fixture.sample(jack, SignatureRole::Anchor, &plane(50.0));
    let directory = fixture.directory();
    let clip = [plane(0.0), plane(30.0), plane(2.0), plane(-2.0)];
    let mut reversed = clip;
    reversed.reverse();

    let forwards = decide(TargetVoice::None, &clip, &directory, ROOM);
    let backwards = decide(TargetVoice::None, &reversed, &directory, ROOM);

    let last = clip.len() - 1;
    let mut forwards_kept: Vec<(usize, SignatureRole)> = forwards
        .kept
        .iter()
        .map(|window| (window.index, window.role))
        .collect();
    let mut backwards_kept: Vec<(usize, SignatureRole)> = backwards
        .kept
        .iter()
        .map(|window| (last - window.index, window.role))
        .collect();
    forwards_kept.sort_by_key(|(index, _)| *index);
    backwards_kept.sort_by_key(|(index, _)| *index);
    assert_eq!(
        forwards_kept,
        vec![(0, Enrolment), (2, Anchor), (3, Enrolment)]
    );
    assert_eq!(backwards_kept, forwards_kept);
    assert_eq!(backwards.not_matching, forwards.not_matching);
    assert_eq!(backwards.resembles, forwards.resembles);
    assert_eq!(backwards.refusal, None);
}

#[test]
fn a_provisional_person_keeps_windows_near_their_stored_anchor() {
    // Jack is provisional with an anchor on the third axis; Chris is on the first.
    let fixture = Fixture::new();
    let chris = fixture.person("Chris");
    let jack = fixture.person("Jack");
    fixture.sample(chris, SignatureRole::Anchor, &CHRIS);
    fixture.sample(jack, SignatureRole::Anchor, &plane(0.0));
    // [1, 1, 17, 10, 3] has length sqrt(1 + 1 + 289 + 100 + 9) = 20, so its cosine to the
    // anchor is exactly 17 / 20 = 0.85, the anchor score. Chris scores it 1 / 20 = 0.05.
    let at_threshold = [1.0, 1.0, 17.0, 10.0, 3.0];
    assert_eq!(cosine(&at_threshold, &plane(0.0)), policy().anchor_score);
    // [0, 0, 16, 12, 0] has length 20: cosine 16 / 20 = 0.80 to the anchor, below 0.85,
    // even though Jack is still its best match.
    let below_threshold = [0.0, 0.0, 16.0, 12.0, 0.0];
    let decision = decide(
        TargetVoice::Provisional(jack),
        &[plane(0.0), at_threshold, below_threshold, plane(5.0)],
        &fixture.directory(),
        ROOM,
    );
    assert_eq!(
        decision,
        accepted(&[(0, Enrolment), (1, Enrolment), (3, Enrolment)], 1)
    );
}

#[test]
fn a_provisional_person_with_no_stored_anchor_keeps_nothing() {
    // Jack holds an enrolment sample from this model but no anchor from it.
    let fixture = Fixture::new();
    let chris = fixture.person("Chris");
    let jack = fixture.person("Jack");
    fixture.sample(chris, SignatureRole::Anchor, &CHRIS);
    fixture.sample(jack, SignatureRole::Enrolment, &plane(0.0));
    // Jack is every window's best match (cos 5 = 0.996 or more), but there is no anchor
    // to be near. The clip's voice is confidently Jack, the target, so no one is named.
    let decision = decide(
        TargetVoice::Provisional(jack),
        &[plane(0.0), plane(5.0), plane(-5.0)],
        &fixture.directory(),
        ROOM,
    );
    assert_eq!(
        decision,
        refused(EnrolmentRefusal::DoesNotMatchTarget { closest: None }, 3, 0)
    );
}

#[test]
fn a_window_near_the_anchor_but_best_matched_by_someone_else_is_not_kept() {
    // Jack is provisional with an anchor at 0 degrees; Guest is stored at 40 degrees.
    let fixture = Fixture::new();
    let jack = fixture.person("Jack");
    let guest = fixture.person("Guest");
    fixture.sample(jack, SignatureRole::Anchor, &plane(0.0));
    fixture.sample(guest, SignatureRole::Anchor, &plane(40.0));
    // The 25 degree window is cos 25 = 0.906 >= 0.85 from Jack's anchor, but Guest scores
    // it cos 15 = 0.966, so Jack is not its best match. Jack leads the others:
    //   0 deg: Jack 1, Guest cos 40 = 0.766
    //   5 deg: Jack cos 5 = 0.996, Guest cos 35 = 0.819
    //  -5 deg: Jack 0.996, Guest cos 45 = 0.707
    let decision = decide(
        TargetVoice::Provisional(jack),
        &[plane(0.0), plane(25.0), plane(5.0), plane(-5.0)],
        &fixture.directory(),
        ROOM,
    );
    assert_eq!(
        decision,
        accepted(&[(0, Enrolment), (2, Enrolment), (3, Enrolment)], 1)
    );
}

#[test]
fn a_mature_person_keeps_only_confident_windows_as_refinement() {
    let (fixture, chris, _jack) = chris_and_jack();
    // Window scores (Chris, Jack):
    //  [1, 0, ...]:         1,     0     confident
    //  [0.9, 0.1, ...]:     0.994, 0.110 confident (lead 0.884)
    //  [1, 1, ...]:         0.707, 0.707 possible: below 0.80 and no lead
    //  [4, 0, 3, ...]:      4 / 5 = 0.80 exactly, lead 0.80: confident at the threshold,
    //                       though below the 0.85 anchor score
    let at_confident = [4.0, 0.0, 3.0, 0.0, 0.0];
    assert_eq!(cosine(&at_confident, &CHRIS), policy().confident_score);
    let decision = decide(
        TargetVoice::Trusted(chris),
        &[
            CHRIS,
            [0.9, 0.1, 0.0, 0.0, 0.0],
            [1.0, 1.0, 0.0, 0.0, 0.0],
            at_confident,
        ],
        &fixture.directory(),
        EnrolmentRoom {
            enrolment: 0,
            refinement: 3,
        },
    );
    assert_eq!(
        decision,
        accepted(&[(0, Refinement), (1, Refinement), (3, Refinement)], 1)
    );
}

#[test]
fn a_similar_voice_that_is_only_possible_for_a_mature_person_is_refused() {
    let (fixture, chris, _jack) = chris_and_jack();
    // Each window has length sqrt(49 + 49 + 1) = 9.95, so Chris scores 7 / 9.95 = 0.704:
    // possible, not confident. Jack scores 0. The clip's voice is along [7, 0, 7, 0, 0]:
    // Chris 0.707, still only possible, and Chris is the target, so no one is named.
    let decision = decide(
        TargetVoice::Trusted(chris),
        &[
            [7.0, 0.0, 7.0, 1.0, 0.0],
            [7.0, 0.0, 7.0, -1.0, 0.0],
            [7.0, 0.0, 7.0, 0.0, 1.0],
            [7.0, 0.0, 7.0, 0.0, -1.0],
        ],
        &fixture.directory(),
        ROOM,
    );
    assert_eq!(
        decision,
        refused(EnrolmentRefusal::DoesNotMatchTarget { closest: None }, 4, 0)
    );
}

#[test]
fn a_clip_of_someone_else_names_the_closer_person_in_the_refusal() {
    let (fixture, chris, jack) = chris_and_jack();
    let directory = fixture.directory();
    // A clip confidently Jack's (Jack about 0.999, Chris 0) offered as more of mature Chris.
    let jacks_clip = [
        [0.0, 1.0, 0.05, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.05, 0.0],
        [0.0, 1.0, 0.0, 0.0, 0.05],
    ];
    assert_eq!(
        decide(TargetVoice::Trusted(chris), &jacks_clip, &directory, ROOM),
        refused(
            EnrolmentRefusal::DoesNotMatchTarget {
                closest: Some(jack)
            },
            3,
            0
        )
    );
    // A clip only possible for Jack (7 / 9.95 = 0.704, Chris 0) offered as provisional
    // Chris, whose anchor is the first axis: no window is near it, and Jack is named.
    let like_jack = [
        [0.0, 7.0, 7.0, 1.0, 0.0],
        [0.0, 7.0, 7.0, -1.0, 0.0],
        [0.0, 7.0, 7.0, 0.0, 1.0],
    ];
    assert_eq!(
        decide(
            TargetVoice::Provisional(chris),
            &like_jack,
            &directory,
            ROOM
        ),
        refused(
            EnrolmentRefusal::DoesNotMatchTarget {
                closest: Some(jack)
            },
            3,
            0
        )
    );
}

#[test]
fn kept_windows_stop_at_the_room_and_the_rest_are_over_limit() {
    let (fixture, chris, _jack) = chris_and_jack();
    let directory = fixture.directory();
    // Windows at 0, stranger, 10, -10 and 5 degrees. Summed cosines:
    //   0 deg: 1 + 0 + cos 10 + cos 10 + cos 5 = 1 + 0.985 + 0.985 + 0.996 = 3.966 (anchor)
    //  10 deg: cos 10 + 0 + 1 + cos 20 + cos 5 = 0.985 + 1 + 0.940 + 0.996 = 3.921
    // -10 deg: cos 10 + cos 20 + 1 + cos 15 = 0.985 + 0.940 + 1 + 0.966 = 3.891
    //   5 deg: cos 5 + cos 5 + cos 15 + 1 = 0.996 + 0.996 + 0.966 + 1 = 3.958
    // 4 of 5 pass (0.8 >= 0.75). Room for 2: the anchor and the next passing window in clip
    // order; the other two passing windows are over the limit.
    assert_eq!(
        decide(
            TargetVoice::None,
            &[plane(0.0), STRANGER, plane(10.0), plane(-10.0), plane(5.0)],
            &directory,
            EnrolmentRoom {
                enrolment: 2,
                refinement: 0,
            },
        ),
        FileEnrolmentDecision {
            kept: kept(&[(0, Anchor), (2, Enrolment)]),
            not_matching: 1,
            over_limit: 2,
            refusal: None,
            resembles: None,
        }
    );
    // Three confident windows for mature Chris with room for one refinement.
    assert_eq!(
        decide(
            TargetVoice::Trusted(chris),
            &[CHRIS, [0.9, 0.1, 0.0, 0.0, 0.0], [4.0, 0.0, 3.0, 0.0, 0.0]],
            &directory,
            EnrolmentRoom {
                enrolment: 0,
                refinement: 1,
            },
        ),
        FileEnrolmentDecision {
            kept: kept(&[(0, Refinement)]),
            not_matching: 0,
            over_limit: 2,
            refusal: None,
            resembles: None,
        }
    );
}

#[test]
fn no_room_for_the_targets_role_is_a_refusal() {
    let (fixture, chris, jack) = chris_and_jack();
    let directory = fixture.directory();
    // A clean new voice (see the clean clip test) with room only for refinement.
    assert_eq!(
        decide(
            TargetVoice::None,
            &[plane(10.0), plane(0.0), plane(-10.0)],
            &directory,
            EnrolmentRoom {
                enrolment: 0,
                refinement: 5,
            },
        ),
        refused(EnrolmentRefusal::NoRoom, 0, 3)
    );
    // Confident windows for mature Chris with room only for enrolment.
    let chris_clip = [CHRIS, [0.9, 0.1, 0.0, 0.0, 0.0]];
    let enrolment_only = EnrolmentRoom {
        enrolment: 5,
        refinement: 0,
    };
    assert_eq!(
        decide(
            TargetVoice::Trusted(chris),
            &chris_clip,
            &directory,
            enrolment_only
        ),
        refused(EnrolmentRefusal::NoRoom, 0, 2)
    );
    // The share is judged before the room: Jack's voice is refused as not Chris.
    assert_eq!(
        decide(
            TargetVoice::Trusted(chris),
            &[JACK, JACK],
            &directory,
            enrolment_only
        ),
        refused(
            EnrolmentRefusal::DoesNotMatchTarget {
                closest: Some(jack)
            },
            2,
            0
        )
    );
}

#[test]
fn an_empty_directory_never_refuses_a_new_person_as_someone_else() {
    let directory = VoiceDirectory::new(&[]).unwrap();
    assert_eq!(directory.dimension(), None);
    // The clean clip: with nobody stored, nobody can match the clip or any window better.
    assert_eq!(
        decide(
            TargetVoice::None,
            &[plane(10.0), plane(0.0), plane(-10.0)],
            &directory,
            ROOM
        ),
        accepted(&[(1, Anchor), (0, Enrolment), (2, Enrolment)], 0)
    );
}

#[test]
fn a_new_persons_window_exactly_at_the_anchor_score_is_kept() {
    let (fixture, _chris, _jack) = chris_and_jack();
    // [1, 1, 17, +-10, 3] have length sqrt(1 + 1 + 289 + 100 + 9) = 20, so each is exactly
    // 17 / 20 = 0.85 from the anchor on the third axis. Summed cosines:
    //  third axis: 1 + 0.85 + 0.85 = 2.70 (the anchor)
    //  either other: 0.85 + 1 + (1 + 1 + 289 - 100 + 9) / 400 = 0.85 + 1 + 0.5 = 2.35
    // Chris and Jack score each of them 1 / 20 = 0.05.
    let above = [1.0, 1.0, 17.0, 10.0, 3.0];
    let below = [1.0, 1.0, 17.0, -10.0, 3.0];
    assert_eq!(cosine(&above, &plane(0.0)), policy().anchor_score);
    assert_eq!(cosine(&below, &plane(0.0)), policy().anchor_score);
    assert_eq!(
        decide(
            TargetVoice::None,
            &[plane(0.0), above, below],
            &fixture.directory(),
            ROOM
        ),
        accepted(&[(0, Anchor), (1, Enrolment), (2, Enrolment)], 0)
    );
}

#[test]
fn a_known_person_who_only_ties_the_anchor_does_not_take_the_window() {
    // W = [1, 1, 7, 3, 2] has length 8 and is 7 / 8 = 0.875 from the anchor on the third
    // axis. Jack is stored as the anchor mirrored across W: 2 * 7 * W - 64 * e3 =
    // [14, 14, 34, 42, 28], length 64, so his centroid is that divided by 64, which f32 holds
    // exactly. W . centroid = (14 + 14 + 238 + 126 + 56) / 64 = 7, so Jack scores W exactly
    // 7 / 8 = 0.875 too: a tie, not "above", and W is kept. Every term is a short binary
    // fraction, so f32 computes both cosines without rounding; the test asserts the tie.
    let fixture = Fixture::new();
    let jack = fixture.person("Jack");
    fixture.sample(jack, SignatureRole::Anchor, &[14.0, 14.0, 34.0, 42.0, 28.0]);
    let directory = fixture.directory();
    let tied = [1.0, 1.0, 7.0, 3.0, 2.0];
    let other = [1.0, 1.0, 7.0, -3.0, -2.0];
    assert_eq!(
        directory.scores(&tied).unwrap()[0],
        (jack, cosine(&tied, &plane(0.0)))
    );
    // Summed cosines:
    //  third axis: 1 + 0.875 + 0.875 = 2.75 (the anchor)
    //  W or its partner: 0.875 + 1 + (1 + 1 + 49 - 9 - 4) / 64 = 0.875 + 1 + 0.594 = 2.469
    // Jack scores the partner (14 + 14 + 238 - 126 - 56) / 512 = 0.164 and the anchor 34 / 64
    // = 0.531. The clip's voice is along [0.25, 0.25, 2.75, 0, 0]: Jack 0.566, unknown.
    assert_eq!(
        decide(
            TargetVoice::None,
            &[plane(0.0), tied, other],
            &directory,
            ROOM
        ),
        accepted(&[(0, Anchor), (1, Enrolment), (2, Enrolment)], 0)
    );
}

#[test]
fn equally_typical_windows_make_the_first_the_anchor() {
    let (fixture, _chris, _jack) = chris_and_jack();
    // 10 and -10 degrees: each sums 1 + cos 20, computed from the same products in the same
    // order, so the tie is exact and goes to window 0. Each is cos 20 = 0.940 from the other.
    assert_eq!(
        decide(
            TargetVoice::None,
            &[plane(10.0), plane(-10.0)],
            &fixture.directory(),
            ROOM
        ),
        accepted(&[(0, Anchor), (1, Enrolment)], 0)
    );
}

#[test]
fn a_strangers_clip_offered_as_a_mature_person_names_no_one() {
    let (fixture, chris, _jack) = chris_and_jack();
    // Chris and Jack both score the stranger's axis 0: the clip is unknown, so the refusal
    // names no one.
    assert_eq!(
        decide(
            TargetVoice::Trusted(chris),
            &[STRANGER, STRANGER],
            &fixture.directory(),
            ROOM
        ),
        refused(EnrolmentRefusal::DoesNotMatchTarget { closest: None }, 2, 0)
    );
}

#[test]
fn nothing_passing_is_refused_whatever_the_share() {
    let (fixture, chris, jack) = chris_and_jack();
    let directory = fixture.directory();
    // Jack's voice offered as Chris: no window passes, and 0 of 2 meets a share of 0 or
    // less arithmetically, but nothing to store is still a refusal.
    for share in [0.0, -1.0] {
        for target in [TargetVoice::Provisional(chris), TargetVoice::Trusted(chris)] {
            assert_eq!(
                decide_file_enrolment(
                    target,
                    &windows(&[JACK, JACK]),
                    &directory,
                    &policy(),
                    share,
                    ROOM
                ),
                refused(
                    EnrolmentRefusal::DoesNotMatchTarget {
                        closest: Some(jack)
                    },
                    2,
                    0
                ),
                "{target:?} at share {share}"
            );
        }
    }
}

#[test]
fn a_clip_that_is_only_possible_for_a_known_person_is_kept_and_says_who_it_resembles() {
    // Chris is on the first axis; Jack is stored in the new voice's plane at 40 degrees.
    let fixture = Fixture::new();
    let chris = fixture.person("Chris");
    let jack = fixture.person("Jack");
    fixture.sample(chris, SignatureRole::Anchor, &CHRIS);
    fixture.sample(jack, SignatureRole::Anchor, &plane(40.0));
    let directory = fixture.directory();
    // Windows at 0, 5 and -5 degrees. Summed cosines:
    //   0 deg: 1 + cos 5 + cos 5 = 1 + 0.996 + 0.996 = 2.992 (the anchor)
    //   5 deg and -5 deg: cos 5 + 1 + cos 10 = 0.996 + 1 + 0.985 = 2.981
    // Jack scores the 5 degree window cos 35 = 0.819 and the -5 degree one cos 45 = 0.707,
    // both below their 0.996 to the anchor, so every window is kept. The clip's voice is at
    // 0 degrees: Jack cos 40 = 0.766, at least 0.60 and below 0.80, so possible; Chris 0.
    let clip = [plane(0.0), plane(5.0), plane(-5.0)];
    assert_eq!(
        decide(TargetVoice::None, &clip, &directory, ROOM),
        FileEnrolmentDecision {
            resembles: Some(jack),
            ..accepted(&[(0, Anchor), (1, Enrolment), (2, Enrolment)], 0)
        }
    );
    // A run then refused for the room still says whom the clip resembles.
    assert_eq!(
        decide(
            TargetVoice::None,
            &clip,
            &directory,
            EnrolmentRoom {
                enrolment: 0,
                refinement: 3,
            },
        ),
        FileEnrolmentDecision {
            resembles: Some(jack),
            ..refused(EnrolmentRefusal::NoRoom, 0, 3)
        }
    );
}

#[test]
fn a_target_with_a_voice_never_reports_a_resemblance() {
    // The clip and directory of the possible-for-Jack test: Chris on the first axis, Jack at
    // 40 degrees, a clip at 0, 5 and -5 degrees that Jack scores cos 40 = 0.766 (possible).
    let fixture = Fixture::new();
    let chris = fixture.person("Chris");
    let jack = fixture.person("Jack");
    fixture.sample(chris, SignatureRole::Anchor, &CHRIS);
    fixture.sample(jack, SignatureRole::Anchor, &plane(40.0));
    let directory = fixture.directory();
    let clip = [plane(0.0), plane(5.0), plane(-5.0)];
    // Offered as Chris, provisional or mature: Chris scores every window 0, so none is near
    // his anchor or confident for him. The refusal names Jack as closest, but only a target
    // with no voice resembles anyone, so `resembles` stays empty.
    for target in [TargetVoice::Provisional(chris), TargetVoice::Trusted(chris)] {
        assert_eq!(
            decide(target, &clip, &directory, ROOM),
            refused(
                EnrolmentRefusal::DoesNotMatchTarget {
                    closest: Some(jack)
                },
                3,
                0
            ),
            "{target:?}"
        );
    }
}

#[test]
fn a_clean_clip_resembles_nobody() {
    // The clean clip of the first new-person test: Chris and Jack score it 0, unknown.
    let clip = [plane(10.0), plane(0.0), plane(-10.0)];
    let (fixture, _chris, _jack) = chris_and_jack();
    let decision = decide(TargetVoice::None, &clip, &fixture.directory(), ROOM);
    assert_eq!(decision.refusal, None);
    assert_eq!(decision.resembles, None);
    // Nor does any clip when nobody is stored.
    let empty = decide(
        TargetVoice::None,
        &clip,
        &VoiceDirectory::new(&[]).unwrap(),
        ROOM,
    );
    assert_eq!(empty.resembles, None);
}

#[test]
fn two_similar_stored_voices_keep_a_clip_from_being_confident_and_it_resembles_the_best_match() {
    // Two similar stored voices in the new voice's plane: Chris at -20 and Jack at 10
    // degrees.
    let fixture = Fixture::new();
    let chris = fixture.person("Chris");
    let jack = fixture.person("Jack");
    fixture.sample(chris, SignatureRole::Anchor, &plane(-20.0));
    fixture.sample(jack, SignatureRole::Anchor, &plane(10.0));
    let directory = fixture.directory();
    // The windows are the third axis and that axis tilted 10 degrees either way towards
    // the stranger's fifth axis. Summed cosines:
    //   third axis: 1 + cos 10 + cos 10 = 2.970 (the anchor)
    //   either tilt: cos 10 + 1 + cos 20 = 0.985 + 1 + 0.940 = 2.925
    // A tilted window is cos 10 = 0.985 from the anchor; Jack scores it cos 10 * cos 10 =
    // 0.970 and Chris cos 10 * cos 20 = 0.925, both lower, so every window is kept.
    let (sin, cos) = 10.0_f32.to_radians().sin_cos();
    let clip = [
        plane(0.0),
        [0.0, 0.0, cos, 0.0, sin],
        [0.0, 0.0, cos, 0.0, -sin],
    ];
    // The tilts cancel, so the clip's voice is the third axis: Jack cos 10 = 0.985, at or
    // above 0.80, but Chris cos 20 = 0.940 is only 0.045 behind, under the 0.10 margin, so
    // the clip is possible for Jack, not confident.
    let scores = directory.scores(&plane(0.0)).unwrap();
    assert_eq!((scores[0].0, scores[1].0), (jack, chris));
    assert!(scores[0].1 >= policy().confident_score, "{scores:?}");
    assert!(scores[0].1 - scores[1].1 < policy().margin, "{scores:?}");
    assert_eq!(
        decide(TargetVoice::None, &clip, &directory, ROOM),
        FileEnrolmentDecision {
            resembles: Some(jack),
            ..accepted(&[(0, Anchor), (1, Enrolment), (2, Enrolment)], 0)
        }
    );
    // With Jack stored alone the same clip is confident for him (0.985, leading 0 by more
    // than 0.10) and refused.
    let alone = Fixture::new();
    let jack_alone = alone.person("Jack");
    alone.sample(jack_alone, SignatureRole::Anchor, &plane(10.0));
    assert_eq!(
        decide(TargetVoice::None, &clip, &alone.directory(), ROOM),
        refused(EnrolmentRefusal::MatchesAnotherPerson(jack_alone), 0, 0)
    );
}

#[test]
fn a_clip_refused_as_not_one_voice_still_says_who_it_resembles() {
    // Jack is stored as [cos 40, sin 40] in the new voice's plane plus 1 on the stranger's
    // axis: length sqrt 2.
    let fixture = Fixture::new();
    let jack = fixture.person("Jack");
    let (sin, cos) = 40.0_f32.to_radians().sin_cos();
    fixture.sample(jack, SignatureRole::Anchor, &[0.0, 0.0, cos, sin, 1.0]);
    // Two windows at 0 and two at 80 degrees. Whichever wins the anchor, the other pair is
    // cos 80 = 0.174 from it: 2 of 4 = 0.5 < 0.75. The clip's voice is at 40 degrees, so
    // Jack scores it 1 / sqrt 2 = 0.707: possible, not confident.
    assert_eq!(
        decide(
            TargetVoice::None,
            &[plane(0.0), plane(0.0), plane(80.0), plane(80.0)],
            &fixture.directory(),
            ROOM
        ),
        FileEnrolmentDecision {
            resembles: Some(jack),
            ..refused(EnrolmentRefusal::NotOneVoice, 2, 0)
        }
    );
}

#[test]
fn every_refusal_has_its_report_code() {
    let person = PersonId::new(2).unwrap();
    let codes = [
        (EnrolmentRefusal::NoSpeech, "no-speech"),
        (EnrolmentRefusal::InvalidName, "invalid-name"),
        (EnrolmentRefusal::NameTaken, "name-taken"),
        (EnrolmentRefusal::UnknownPerson, "unknown-person"),
        (
            EnrolmentRefusal::MatureWithoutCurrentModel,
            "mature-without-current-model",
        ),
        (
            EnrolmentRefusal::MatchesAnotherPerson(person),
            "matches-another-person",
        ),
        (EnrolmentRefusal::NotOneVoice, "not-one-voice"),
        (
            EnrolmentRefusal::DoesNotMatchTarget {
                closest: Some(person),
            },
            "does-not-match-target",
        ),
        (
            EnrolmentRefusal::DoesNotMatchTarget { closest: None },
            "does-not-match-target",
        ),
        (EnrolmentRefusal::NoRoom, "no-room"),
        (EnrolmentRefusal::PeopleLimit, "people-limit"),
        (EnrolmentRefusal::StoreChanged, "store-changed"),
    ];
    for (refusal, code) in codes {
        assert_eq!(refusal.code(), code, "{refusal:?}");
    }
}
