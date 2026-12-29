//! The `score` and `anchors` measurements. Enrolment runs through the runtime's own file
//! enrolment into a throwaway store; items are scored by the runtime's own matcher and
//! classifier. Nothing here decides who a voice is.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use conversation_memory::{
    MemoryClock as _, PeopleStore, SignatureKey, SignatureModel, SqliteMemoryStore,
    SystemMemoryClock, MAX_SIGNATURES_PER_PERSON,
};
use conversation_protocol::{PersonId, RuntimeError};
use conversation_runtime::{
    classify, cosine, FileEnrolment, FileEnrolmentOutcome, FileEnrolmentRequest,
    FileEnrolmentTarget, IdentityPolicy, SpeakerFuture, VoiceDirectory, VoiceEmbedder,
    VoiceEvidence,
};
use conversation_speaker_embedding::ModelVoiceEmbedder;
use ring::digest::{Context, SHA256};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::Deserialize;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::manifest::{Enrol, Item, Manifest, Split};
use crate::measure::{AudioFiles, SAMPLES_PER_MS};
use crate::Failure;

/// The values a deployer writes. Every key is required; there are no defaults.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ValuesFile {
    confident_score: f32,
    possible_score: f32,
    margin: f32,
    anchor_score: f32,
    min_sample_ms: u32,
    maturity_speech_ms: u32,
    refinement_cap: usize,
    file_min_kept_share: f32,
    file_min_mature_windows: usize,
}

pub struct Values {
    policy: IdentityPolicy,
    min_kept_share: f32,
    min_mature_windows: usize,
}

impl Values {
    /// Checked by the runtime's own policy check and the file enrolment's share and window
    /// rules.
    pub fn parse(text: &str) -> Result<Self, Failure> {
        let file: ValuesFile = toml::from_str(text).map_err(|_| Failure::Values)?;
        let policy = IdentityPolicy {
            confident_score: file.confident_score,
            possible_score: file.possible_score,
            margin: file.margin,
            anchor_score: file.anchor_score,
            min_sample_ms: file.min_sample_ms,
            maturity_speech_ms: file.maturity_speech_ms,
            refinement_cap: file.refinement_cap,
            // Naming is what the probe measures; this value only decides about notes.
            owner_note_score: None,
        };
        policy.validate().map_err(|_| Failure::Values)?;
        let share = file.file_min_kept_share;
        if !(share > 0.0 && share <= 1.0) {
            return Err(Failure::Values);
        }
        // At least 1, and no more than a file run can store once the refinement room is left.
        let enrolment_room = MAX_SIGNATURES_PER_PERSON.saturating_sub(file.refinement_cap);
        if file.file_min_mature_windows == 0 || file.file_min_mature_windows > enrolment_room {
            return Err(Failure::Values);
        }
        Ok(Self {
            policy,
            min_kept_share: share,
            min_mature_windows: file.file_min_mature_windows,
        })
    }
}

pub struct Grid {
    pub confident_scores: Vec<f32>,
    pub margins: Vec<f32>,
}

pub struct ScoreRequest {
    pub enrol_set: String,
    pub leave_one_out: bool,
    pub grid: Option<Grid>,
}

/// The directory holding every store the probe makes. It lives here, not on a stack, so the
/// failure path, which exits from wherever it is, removes it too.
static TEMPORARY: Mutex<Option<TempDir>> = Mutex::new(None);

/// Removes the probe's temporary directory, if it made one.
pub fn remove_temporary() {
    let taken = TEMPORARY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(directory) = taken {
        let _ = directory.close();
    }
}

fn temporary_root() -> Result<PathBuf, Failure> {
    let directory = tempfile::Builder::new()
        .prefix("speaker-probe-")
        .tempdir()
        .map_err(|_| Failure::Measurement)?;
    let root = directory.path().to_path_buf();
    *TEMPORARY.lock().unwrap_or_else(PoisonError::into_inner) = Some(directory);
    Ok(root)
}

/// Embeddings by the SHA-256 of their samples, each with the engine's time in microseconds.
type Cache = HashMap<[u8; 32], (Vec<f32>, u128)>;

/// The engine behind a cache keyed by the SHA-256 of the samples, so a leave-one-out pass
/// re-runs enrolment without embedding anything twice. Every miss goes to the engine.
pub struct CachedEmbedder {
    inner: ModelVoiceEmbedder,
    cache: Mutex<Cache>,
}

impl CachedEmbedder {
    pub fn new(inner: ModelVoiceEmbedder) -> Self {
        Self {
            inner,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// The embedding and how long the engine took to make it, in microseconds.
    async fn embed_timed(
        &self,
        samples: Vec<f32>,
        cancellation: CancellationToken,
    ) -> Result<(Vec<f32>, u128), RuntimeError> {
        let mut context = Context::new(&SHA256);
        for sample in &samples {
            context.update(&sample.to_le_bytes());
        }
        let mut key = [0_u8; 32];
        key.copy_from_slice(context.finish().as_ref());
        if let Some(hit) = self.lock().get(&key) {
            return Ok(hit.clone());
        }
        let started = Instant::now();
        let embedding = self.inner.embed(samples, cancellation).await?;
        let entry = (embedding, started.elapsed().as_micros());
        self.lock().insert(key, entry.clone());
        Ok(entry)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl VoiceEmbedder for CachedEmbedder {
    fn model(&self) -> &SignatureModel {
        self.inner.model()
    }

    fn embed(
        &self,
        samples: Vec<f32>,
        cancellation: CancellationToken,
    ) -> SpeakerFuture<'_, Result<Vec<f32>, RuntimeError>> {
        Box::pin(async move {
            self.embed_timed(samples, cancellation)
                .await
                .map(|(embedding, _)| embedding)
        })
    }
}

/// An item's embedding, or `None` when the engine refused it.
struct Embedded {
    ms: usize,
    embedding: Option<Vec<f32>>,
    embed_us: u128,
}

async fn embed_items(
    embedder: &CachedEmbedder,
    manifest: &Manifest,
    files: &mut AudioFiles,
) -> Result<Vec<Embedded>, Failure> {
    let mut embedded = Vec::with_capacity(manifest.items.len());
    for item in &manifest.items {
        let samples = files.item(manifest, item)?;
        let ms = samples.len() / SAMPLES_PER_MS;
        embedded.push(
            match embedder
                .embed_timed(samples, CancellationToken::new())
                .await
            {
                Ok((embedding, embed_us)) => Embedded {
                    ms,
                    embedding: Some(embedding),
                    embed_us,
                },
                Err(_) => Embedded {
                    ms,
                    embedding: None,
                    embed_us: 0,
                },
            },
        );
    }
    Ok(embedded)
}

/// One store: a database file in the temporary directory under a key of 32 random bytes.
struct Store {
    store: Arc<SqliteMemoryStore>,
    key: Arc<SignatureKey>,
    /// Who each label became.
    people: BTreeMap<u32, PersonId>,
}

impl Store {
    fn new(root: &std::path::Path, number: usize) -> Result<Self, Failure> {
        let mut key = [0_u8; 32];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| Failure::Measurement)?;
        let hex: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
        let key = SignatureKey::from_hex(&hex).map_err(|_| Failure::Measurement)?;
        let store = SqliteMemoryStore::initialize(root.join(format!("store-{number}.sqlite3")))
            .map_err(|_| Failure::Measurement)?;
        Ok(Self {
            store: Arc::new(store),
            key: Arc::new(key),
            people: BTreeMap::new(),
        })
    }

    /// One `FileEnrolment::run` per entry, in order, as `people enrol` runs it.
    async fn enrol(
        &mut self,
        embedder: &Arc<CachedEmbedder>,
        values: &Values,
        manifest: &Manifest,
        files: &mut AudioFiles,
        entries: &[(usize, &Enrol)],
        mut output: Option<&mut String>,
    ) -> Result<(), Failure> {
        let enrolment = FileEnrolment {
            store: self.store.clone(),
            key: self.key.clone(),
            embedder: embedder.clone(),
            policy: values.policy.clone(),
            min_kept_share: values.min_kept_share,
            min_mature_windows: values.min_mature_windows,
        };
        for &(index, entry) in entries {
            let samples = files.range_16k(manifest, entry.audio, (entry.start, entry.end))?;
            let target = self.people.get(&entry.label).map_or_else(
                || FileEnrolmentTarget::NewPerson {
                    display: format!("probe {}", entry.label),
                },
                |person| FileEnrolmentTarget::Person(*person),
            );
            let at = SystemMemoryClock.now().map_err(|_| Failure::Measurement)?;
            let report = enrolment
                .run(
                    FileEnrolmentRequest {
                        target,
                        samples,
                        at,
                        check: false,
                    },
                    CancellationToken::new(),
                )
                .await
                .map_err(|_| Failure::Measurement)?;
            let (outcome, reason) = match report.outcome {
                FileEnrolmentOutcome::Stored => {
                    let person = report.person.ok_or(Failure::Measurement)?;
                    self.people.entry(entry.label).or_insert(person);
                    ("stored", "-")
                }
                FileEnrolmentOutcome::Refused(refusal) => ("refused", refusal.code()),
                FileEnrolmentOutcome::WouldStore => return Err(Failure::Measurement),
            };
            if let Some(output) = output.as_deref_mut() {
                let maturity = match report.maturity {
                    None => "-",
                    Some(conversation_memory::PersonMaturity::Provisional) => "provisional",
                    Some(conversation_memory::PersonMaturity::Mature) => "mature",
                };
                let _ = writeln!(
                    output,
                    "enrol index={index} label={} set={} outcome={outcome} reason={reason} \
                     windows={} kept={} not_matching={} over_limit={} dropped_ms={} \
                     stored_speech_ms={} maturity={maturity}",
                    entry.label,
                    entry.set,
                    report.windows,
                    report.kept,
                    report.not_matching,
                    report.over_limit,
                    report.dropped_ms,
                    report.stored_speech_ms,
                );
            }
        }
        Ok(())
    }

    /// The runtime's directory over everyone this store holds.
    fn directory(&self, embedder: &CachedEmbedder) -> Result<VoiceDirectory, Failure> {
        let signatures = self
            .store
            .signatures(&self.key, embedder.model())
            .map_err(|_| Failure::Measurement)?;
        VoiceDirectory::new(&signatures).map_err(|_| Failure::Measurement)
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Length {
    Short,
    Medium,
    Long,
    All,
}

impl Length {
    const fn of(ms: usize) -> Self {
        if ms < 1_500 {
            Self::Short
        } else if ms <= 3_000 {
            Self::Medium
        } else {
            Self::Long
        }
    }

    const fn word(self) -> &'static str {
        match self {
            Self::Short => "short",
            Self::Medium => "medium",
            Self::Long => "long",
            Self::All => "all",
        }
    }
}

/// One scored item line, kept so the counts can be taken again under other values.
struct Scored<'a> {
    item: &'a Item,
    length: Length,
    known: bool,
    /// The item's own person in the store it was scored against.
    own: Option<PersonId>,
    /// `None` when the engine refused the item.
    scores: Option<Vec<(PersonId, f32)>>,
}

#[derive(Default)]
struct Counts {
    items: usize,
    confident_correct: usize,
    confident_wrong: usize,
    possible: usize,
    unknown: usize,
    left_out_items: usize,
    left_out_confident: usize,
    left_out_possible: usize,
    left_out_unknown: usize,
}

impl Counts {
    fn add(&mut self, scored: &Scored<'_>, policy: &IdentityPolicy) {
        let evidence = scored
            .scores
            .as_deref()
            .map(|scores| classify(scores, policy));
        if scored.known {
            self.items += 1;
            match evidence {
                Some(VoiceEvidence::Confident { person, .. }) if Some(person) == scored.own => {
                    self.confident_correct += 1;
                }
                Some(VoiceEvidence::Confident { .. }) => self.confident_wrong += 1,
                Some(VoiceEvidence::Possible { .. }) => self.possible += 1,
                Some(VoiceEvidence::Unknown) => self.unknown += 1,
                None => {}
            }
        } else {
            self.left_out_items += 1;
            match evidence {
                Some(VoiceEvidence::Confident { .. }) => self.left_out_confident += 1,
                Some(VoiceEvidence::Possible { .. }) => self.left_out_possible += 1,
                Some(VoiceEvidence::Unknown) => self.left_out_unknown += 1,
                None => {}
            }
        }
    }

    fn fields(&self) -> String {
        format!(
            "items={} confident_correct={} confident_wrong={} possible={} unknown={} \
             left_out_items={} left_out_confident={} left_out_possible={} left_out_unknown={}",
            self.items,
            self.confident_correct,
            self.confident_wrong,
            self.possible,
            self.unknown,
            self.left_out_items,
            self.left_out_confident,
            self.left_out_possible,
            self.left_out_unknown
        )
    }
}

/// Scores `items` against everyone `store` holds and prints one line each.
fn score_items<'a>(
    store: &Store,
    embedder: &CachedEmbedder,
    policy: &IdentityPolicy,
    items: impl Iterator<Item = (usize, &'a Item, &'a Embedded)>,
    left_out: bool,
    output: &mut String,
    scored: &mut Vec<Scored<'a>>,
) -> Result<(), Failure> {
    let directory = store.directory(embedder)?;
    let labels: BTreeMap<PersonId, u32> = store
        .people
        .iter()
        .map(|(label, person)| (*person, *label))
        .collect();
    for (index, item, embedded) in items {
        let own = store.people.get(&item.label).copied();
        let known = !left_out && own.is_some();
        let scores = match &embedded.embedding {
            None => None,
            // An empty directory scores nobody; any other refusal would be a size mismatch.
            Some(embedding) => Some(match directory.scores(embedding) {
                Some(scores) => scores,
                None if directory.dimension().is_none() => Vec::new(),
                None => return Err(Failure::Measurement),
            }),
        };
        let (best, best_score, runner_up, evidence) = match &scores {
            None => ("-".to_owned(), "-".to_owned(), "-".to_owned(), "none"),
            Some(scores) => {
                let best = match scores.first() {
                    None => "-".to_owned(),
                    Some((person, _)) => {
                        labels.get(person).ok_or(Failure::Measurement)?.to_string()
                    }
                };
                let score = |position: usize| {
                    scores
                        .get(position)
                        .map_or_else(|| "-".to_owned(), |(_, score)| format!("{score:.4}"))
                };
                let evidence = match classify(scores, policy) {
                    VoiceEvidence::Confident { .. } => "confident",
                    VoiceEvidence::Possible { .. } => "possible",
                    VoiceEvidence::Unknown => "unknown",
                };
                (best, score(0), score(1), evidence)
            }
        };
        let _ = writeln!(
            output,
            "item index={index} label={} known={} split={} condition={} group={} ms={} \
             best={best} best_score={best_score} runner_up={runner_up} evidence={evidence} \
             embed_us={}",
            item.label,
            u8::from(known),
            item.split.word(),
            item.condition,
            item.group,
            embedded.ms,
            embedded.embed_us,
        );
        scored.push(Scored {
            item,
            length: Length::of(embedded.ms),
            known,
            own,
            scores,
        });
    }
    Ok(())
}

pub async fn score(
    embedder: Arc<CachedEmbedder>,
    manifest: &Manifest,
    values: &Values,
    request: &ScoreRequest,
) -> Result<String, Failure> {
    let mut files = AudioFiles::default();
    let mut output = String::new();
    let entries: Vec<(usize, &Enrol)> = manifest
        .enrol
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.set == request.enrol_set)
        .collect();

    let root = temporary_root()?;
    let mut store = Store::new(&root, 0)?;
    store
        .enrol(
            &embedder,
            values,
            manifest,
            &mut files,
            &entries,
            Some(&mut output),
        )
        .await?;

    let embedded = embed_items(&embedder, manifest, &mut files).await?;
    let items = || manifest.items.iter().zip(&embedded).enumerate();
    let mut scored = Vec::new();
    score_items(
        &store,
        &embedder,
        &values.policy,
        items().map(|(index, (item, embedded))| (index, item, embedded)),
        false,
        &mut output,
        &mut scored,
    )?;
    drop(store);

    if request.leave_one_out {
        // A label with no person in the full store was already scored as unknown.
        let labels: BTreeSet<u32> = scored
            .iter()
            .filter(|scored| scored.known)
            .map(|scored| scored.item.label)
            .collect();
        for (number, label) in labels.into_iter().enumerate() {
            let mut store = Store::new(&root, number + 1)?;
            let others: Vec<(usize, &Enrol)> = entries
                .iter()
                .copied()
                .filter(|(_, entry)| entry.label != label)
                .collect();
            store
                .enrol(&embedder, values, manifest, &mut files, &others, None)
                .await?;
            score_items(
                &store,
                &embedder,
                &values.policy,
                items()
                    .filter(|(_, (item, _))| item.label == label)
                    .map(|(index, (item, embedded))| (index, item, embedded)),
                true,
                &mut output,
                &mut scored,
            )?;
        }
    }

    summaries(&scored, &values.policy, &mut output);
    if let Some(grid) = &request.grid {
        let splits: BTreeSet<Split> = scored.iter().map(|scored| scored.item.split).collect();
        for &confident_score in &grid.confident_scores {
            for &margin in &grid.margins {
                let policy = IdentityPolicy {
                    confident_score,
                    margin,
                    ..values.policy.clone()
                };
                // Whether the gateway would accept this pair with the file's other values.
                let valid = u8::from(policy.validate().is_ok());
                for &split in &splits {
                    let mut counts = Counts::default();
                    for scored in scored.iter().filter(|scored| scored.item.split == split) {
                        counts.add(scored, &policy);
                    }
                    let _ = writeln!(
                        output,
                        "grid confident_score={confident_score:.4} margin={margin:.4} split={} {} \
                         valid={valid}",
                        split.word(),
                        counts.fields()
                    );
                }
            }
        }
    }
    Ok(output)
}

fn summaries(scored: &[Scored<'_>], policy: &IdentityPolicy, output: &mut String) {
    let mut lines: BTreeMap<(Split, &str, &str, Length), Counts> = BTreeMap::new();
    for scored in scored {
        let item = scored.item;
        for length in [scored.length, Length::All] {
            lines
                .entry((item.split, &item.group, &item.condition, length))
                .or_default()
                .add(scored, policy);
        }
    }
    for ((split, group, condition, length), counts) in lines {
        let _ = writeln!(
            output,
            "summary split={} group={group} condition={condition} length={} {}",
            split.word(),
            length.word(),
            counts.fields()
        );
    }
}

/// The cosine of each anchor item's embedding with every other item's.
pub async fn anchors(embedder: &CachedEmbedder, manifest: &Manifest) -> Result<String, Failure> {
    let mut files = AudioFiles::default();
    let embedded = embed_items(embedder, manifest, &mut files).await?;
    let mut output = String::new();
    for (anchor, (anchor_item, anchor_embedded)) in manifest.items.iter().zip(&embedded).enumerate()
    {
        if !anchor_item.anchor {
            continue;
        }
        for (index, (item, embedded)) in manifest.items.iter().zip(&embedded).enumerate() {
            if index == anchor {
                continue;
            }
            let score = match (&anchor_embedded.embedding, &embedded.embedding) {
                (Some(left), Some(right)) => format!("{:.4}", cosine(left, right)),
                _ => "-".to_owned(),
            };
            let _ = writeln!(
                output,
                "pair anchor={anchor} item={index} same={} score={score}",
                u8::from(anchor_item.label == item.label)
            );
        }
    }
    Ok(output)
}
