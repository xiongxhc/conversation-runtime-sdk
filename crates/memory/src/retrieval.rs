use conversation_protocol::{
    MemoryContextItem, MemoryKind, MemoryRecord, MemoryRetrievalReason, MemoryRetrievalRequest,
    MemoryRetrievalTrace, MemoryTraceExclusions, PersonId,
};

use crate::{MemoryStoreError, MemoryStoreResult};

pub trait RetrievalCancellation: Send + Sync {
    fn is_cancelled(&self) -> bool;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NeverCancelled;

impl RetrievalCancellation for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryRetrieval {
    items: Vec<MemoryContextItem>,
    trace: MemoryRetrievalTrace,
}

impl MemoryRetrieval {
    pub(crate) fn new(items: Vec<MemoryContextItem>, trace: MemoryRetrievalTrace) -> Self {
        Self { items, trace }
    }

    pub fn items(&self) -> &[MemoryContextItem] {
        &self.items
    }

    pub const fn trace(&self) -> &MemoryRetrievalTrace {
        &self.trace
    }
}

#[derive(Clone)]
pub(crate) struct RankedMemory {
    pub(crate) record: MemoryRecord,
    pub(crate) reason: MemoryRetrievalReason,
}

pub(crate) struct RankedSelection {
    pub(crate) selected: Vec<RankedMemory>,
    pub(crate) exclusions: MemoryTraceExclusions,
}

/// Ranks the records against the query and keeps what fits.
///
/// A shared word counts for more the fewer records hold it, so a word in every record decides
/// next to nothing and a name in one record decides a lot. No word list is needed, which matters
/// because one store mixes languages.
///
/// With `background`, records that share no word fill room the matches leave: all of it when
/// nothing matched, at most half of the item limit otherwise, so an unrelated fact never
/// crowds out a related one. What someone pinned and who the person is keep up to a quarter of
/// the limit, so a question full of common words does not push out their name.
///
/// A request without a subject finds other people's records only by a shared word.
pub(crate) fn select_records(
    records: Vec<MemoryRecord>,
    request: &MemoryRetrievalRequest,
    cancellation: &dyn RetrievalCancellation,
) -> MemoryStoreResult<RankedSelection> {
    check_cancellation(cancellation)?;
    let now = request.now();
    let mut candidates = Vec::new();
    let mut excluded_by_state = 0;
    let mut excluded_by_expiry = 0;

    for record in records {
        check_cancellation(cancellation)?;
        if record.created_at() > now
            || record.updated_at() > now
            || record
                .last_used_at()
                .is_some_and(|last_used| last_used > now)
        {
            excluded_by_state += 1;
            continue;
        }
        if record.state() == conversation_protocol::MemoryState::Expired
            || record
                .retention()
                .expires_at()
                .is_some_and(|expires_at| now >= expires_at)
        {
            excluded_by_expiry += 1;
            continue;
        }
        if record.state() != conversation_protocol::MemoryState::Active {
            excluded_by_state += 1;
            continue;
        }
        candidates.push(record);
    }

    let overlaps = overlaps(
        &candidates
            .iter()
            .map(MemoryRecord::content)
            .collect::<Vec<_>>(),
        request.query(),
    );
    let mut ranked = Vec::new();
    let mut background = Vec::new();
    let mut excluded_by_relevance = 0;
    for (record, overlap) in candidates.into_iter().zip(overlaps) {
        let weight = overlap.weight;
        let reason = if record.pinned() && overlap.matched() {
            MemoryRetrievalReason::PinnedMatch
        } else if overlap.exact {
            MemoryRetrievalReason::ExactPhrase
        } else if overlap.matched() {
            MemoryRetrievalReason::SharedTerm
        } else if request.subject().is_none() && record.subject() != PersonId::OWNER {
            excluded_by_relevance += 1;
            continue;
        } else if record.kind() == MemoryKind::Working {
            MemoryRetrievalReason::RecentWorking
        } else {
            background.push(record);
            continue;
        };
        ranked.push((RankedMemory { record, reason }, weight));
    }

    ranked.sort_by(|(left, left_weight), (right, right_weight)| {
        reason_priority(right.reason)
            .cmp(&reason_priority(left.reason))
            .then_with(|| right_weight.total_cmp(left_weight))
            .then_with(|| {
                right
                    .record
                    .confidence()
                    .get()
                    .cmp(&left.record.confidence().get())
            })
            .then_with(|| {
                right
                    .record
                    .last_used_at()
                    .unwrap_or(right.record.created_at())
                    .cmp(
                        &left
                            .record
                            .last_used_at()
                            .unwrap_or(left.record.created_at()),
                    )
            })
            .then_with(|| left.record.id().cmp(&right.record.id()))
    });

    let kept = if request.background() {
        background
            .iter()
            .filter(|record| always_matters(record))
            .count()
            .min(request.maximum_items() / 4)
    } else {
        0
    };
    let mut room = Room {
        items: request.maximum_items() - kept,
        bytes: request.maximum_bytes(),
    };
    let mut selected = Vec::new();
    let mut excluded_by_item_limit = 0;
    let mut excluded_by_byte_limit = 0;
    for (item, _) in ranked {
        check_cancellation(cancellation)?;
        match room.take(&item.record) {
            Fit::Taken => selected.push(item),
            Fit::NoItems => excluded_by_item_limit += 1,
            Fit::NoBytes => excluded_by_byte_limit += 1,
        }
    }

    room.items += kept;
    excluded_by_relevance += background.len();
    if request.background() {
        if !selected.is_empty() {
            room.items = room.items.min(request.maximum_items() / 2);
        }
        // What someone pinned and who the person is come first, then what was noted last.
        background.sort_by_key(|record| {
            (
                !record.pinned(),
                record.kind() != MemoryKind::Identity,
                std::cmp::Reverse((record.updated_at(), record.id())),
            )
        });
        for record in background {
            check_cancellation(cancellation)?;
            if matches!(room.take(&record), Fit::Taken) {
                excluded_by_relevance -= 1;
                selected.push(RankedMemory {
                    record,
                    reason: MemoryRetrievalReason::RecentWorking,
                });
            }
        }
    }

    Ok(RankedSelection {
        selected,
        exclusions: MemoryTraceExclusions::new(
            excluded_by_state,
            excluded_by_expiry,
            excluded_by_relevance,
            excluded_by_item_limit,
            excluded_by_byte_limit,
        ),
    })
}

/// What someone pinned, and who the person is.
fn always_matters(record: &MemoryRecord) -> bool {
    record.pinned() || record.kind() == MemoryKind::Identity
}

/// How much one content shares with a query.
struct Overlap {
    exact: bool,
    weight: f64,
}

impl Overlap {
    fn matched(&self) -> bool {
        self.exact || self.weight > 0.0
    }
}

fn overlaps(contents: &[&str], query: &str) -> Vec<Overlap> {
    let query = normalize(query);
    let query_units = search_units(&query);
    let mut holders = vec![0_usize; query_units.len()];
    let shared = contents
        .iter()
        .map(|content| {
            let content = normalize(content);
            let units = search_units(&content);
            let shared = (0..query_units.len())
                .filter(|index| units.binary_search(&query_units[*index]).is_ok())
                .collect::<Vec<_>>();
            for index in &shared {
                holders[*index] += 1;
            }
            (content.contains(&query) || query.contains(&content), shared)
        })
        .collect::<Vec<_>>();
    let total = contents.len() as f64;
    shared
        .into_iter()
        .map(|(exact, shared)| Overlap {
            exact,
            weight: shared
                .into_iter()
                .map(|index| ((total + 1.0) / holders[index] as f64).ln())
                .sum(),
        })
        .collect()
}

/// The records closest to `text` in words, then the newest, at most `limit` of them. For a
/// caller that compares new text with what is already known; it leaves no trace.
pub fn closest_records(records: Vec<MemoryRecord>, text: &str, limit: usize) -> Vec<MemoryRecord> {
    let overlaps = overlaps(
        &records
            .iter()
            .map(MemoryRecord::content)
            .collect::<Vec<_>>(),
        text,
    );
    let mut ranked = records.into_iter().zip(overlaps).collect::<Vec<_>>();
    ranked.sort_by(|(left, left_overlap), (right, right_overlap)| {
        right_overlap
            .weight
            .total_cmp(&left_overlap.weight)
            .then_with(|| (right.updated_at(), right.id()).cmp(&(left.updated_at(), left.id())))
    });
    ranked
        .into_iter()
        .take(limit)
        .map(|(record, _)| record)
        .collect()
}

struct Room {
    items: usize,
    bytes: usize,
}

enum Fit {
    Taken,
    NoItems,
    NoBytes,
}

impl Room {
    /// Takes the whole record or leaves it out; content is never cut.
    fn take(&mut self, record: &MemoryRecord) -> Fit {
        if self.items == 0 {
            return Fit::NoItems;
        }
        let Some(bytes) = self.bytes.checked_sub(record.content().len()) else {
            return Fit::NoBytes;
        };
        self.items -= 1;
        self.bytes = bytes;
        Fit::Taken
    }
}

pub(crate) fn check_cancellation(
    cancellation: &dyn RetrievalCancellation,
) -> MemoryStoreResult<()> {
    if cancellation.is_cancelled() {
        return Err(MemoryStoreError::cancelled());
    }
    Ok(())
}

fn reason_priority(reason: MemoryRetrievalReason) -> u8 {
    match reason {
        MemoryRetrievalReason::PinnedMatch => 4,
        MemoryRetrievalReason::ExactPhrase => 3,
        MemoryRetrievalReason::SharedTerm => 2,
        MemoryRetrievalReason::RecentWorking => 1,
        _ => 0,
    }
}

fn normalize(value: &str) -> String {
    value.trim().to_lowercase()
}

fn search_units(value: &str) -> Vec<String> {
    let mut units = Vec::new();
    let mut run = String::new();
    for character in value.chars().chain([' ']) {
        if character.is_alphanumeric() {
            run.push(character);
            continue;
        }
        if run.is_empty() {
            continue;
        }
        if run.is_ascii() {
            units.push(std::mem::take(&mut run));
            continue;
        }
        let characters = run.chars().collect::<Vec<_>>();
        if characters.len() == 1 {
            units.push(characters[0].to_string());
        } else {
            units.extend(
                characters
                    .windows(2)
                    .map(|pair| pair.iter().collect::<String>()),
            );
        }
        run.clear();
    }
    units.sort();
    units.dedup();
    units
}
