use std::collections::VecDeque;

use conversation_protocol::{
    ContextSource, ConversationContextExchange, ConversationMessage, ConversationMode,
    ConversationRole, ConversationSignal, FollowUpPolicy, PersonaProfile, QualityDecision,
    ResponseControls, RuntimeError, RuntimeErrorKind, RuntimeStage, SilencePolicy, SpeakerTag,
    SpeechPace, TurnId, MAX_HISTORY_BYTES, MAX_HISTORY_MESSAGE_COUNT,
};

const _: () = assert!(MAX_HISTORY_MESSAGE_COUNT.is_multiple_of(2));
const MAX_HISTORY_EXCHANGES: usize = MAX_HISTORY_MESSAGE_COUNT / 2;
/// Of a passed history limit, the part that stays. A local model reads its prompt again from the
/// first change on, so the start of the history moves once in many turns and not on each one.
const RETAINED_QUARTERS: usize = 3;
const SHORT_PROMPT_CHARACTERS: usize = 24;
const SHORT_PROMPT_WORDS: usize = 6;
const SHORT_RESPONSE_SECONDS: u16 = 8;
const EXPANSIVE_VERBOSITY_THRESHOLD: u8 = 60;
/// Marks where an interrupted reply stopped.
const CUT_OFF: char = '…';

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedConversationQuality {
    saved_persona: PersonaProfile,
    decision: QualityDecision,
    history_messages: Vec<ConversationMessage>,
    standing_guidance: String,
    turn_guidance: String,
    relationship_guidance: String,
}

impl ResolvedConversationQuality {
    pub const fn saved_persona(&self) -> &PersonaProfile {
        &self.saved_persona
    }

    pub const fn decision(&self) -> &QualityDecision {
        &self.decision
    }

    pub fn history_messages(&self) -> &[ConversationMessage] {
        &self.history_messages
    }

    /// The guidance that stays the same until the persona or the mode changes.
    pub fn standing_guidance(&self) -> &str {
        &self.standing_guidance
    }

    /// The guidance for this turn only, such as the length of the reply.
    pub fn turn_guidance(&self) -> &str {
        &self.turn_guidance
    }

    pub fn relationship_guidance(&self) -> &str {
        &self.relationship_guidance
    }
}

#[derive(Clone, Debug)]
pub struct ConversationQualityController {
    saved_persona: PersonaProfile,
    default_controls: ResponseControls,
    default_mode: ConversationMode,
    history: VecDeque<CompletedExchange>,
    history_bytes: usize,
    history_budget: usize,
    pending_turn: Option<PendingTurn>,
    interruption_pending: bool,
    last_decision: Option<QualityDecision>,
}

#[derive(Clone, Debug)]
struct CompletedExchange {
    user: ConversationMessage,
    assistant: ConversationMessage,
    bytes: usize,
}

#[derive(Clone, Debug)]
struct PendingTurn {
    turn_id: TurnId,
    user: ConversationMessage,
}

impl ConversationQualityController {
    pub fn new(
        saved_persona: PersonaProfile,
        default_controls: ResponseControls,
        default_mode: ConversationMode,
    ) -> Self {
        Self {
            saved_persona,
            default_controls,
            default_mode,
            history: VecDeque::new(),
            history_bytes: 0,
            history_budget: MAX_HISTORY_BYTES,
            pending_turn: None,
            interruption_pending: false,
            last_decision: None,
        }
    }

    /// Keeps the history within `bytes`, for a model whose window holds less than the most a
    /// history may be. Never raises that maximum.
    pub fn with_history_budget(mut self, bytes: usize) -> Self {
        self.history_budget = bytes.min(MAX_HISTORY_BYTES);
        self
    }

    pub const fn saved_persona(&self) -> &PersonaProfile {
        &self.saved_persona
    }

    pub const fn default_controls(&self) -> &ResponseControls {
        &self.default_controls
    }

    pub const fn default_mode(&self) -> ConversationMode {
        self.default_mode
    }

    pub const fn last_decision(&self) -> Option<&QualityDecision> {
        self.last_decision.as_ref()
    }

    pub const fn history_bytes(&self) -> usize {
        self.history_bytes
    }

    pub fn history_messages(&self) -> Vec<ConversationMessage> {
        self.history
            .iter()
            .flat_map(|exchange| [exchange.user.clone(), exchange.assistant.clone()])
            .collect()
    }

    pub fn replace_completed_history(
        &mut self,
        exchanges: &[ConversationContextExchange],
    ) -> Result<(), RuntimeError> {
        if self.pending_turn.is_some() {
            return Err(state_error("a quality-controlled turn is still pending"));
        }
        if exchanges.is_empty() || exchanges.len() > MAX_HISTORY_EXCHANGES {
            return Err(state_error(format!(
                "completed history must contain between one and {MAX_HISTORY_EXCHANGES} exchanges"
            )));
        }

        let mut replacement = VecDeque::with_capacity(exchanges.len());
        let mut replacement_bytes = 0usize;
        for exchange in exchanges {
            let user = ConversationMessage::new(ConversationRole::User, exchange.user())?;
            let assistant =
                ConversationMessage::new(ConversationRole::Assistant, exchange.assistant())?;
            let bytes = user
                .text()
                .len()
                .checked_add(assistant.text().len())
                .ok_or_else(|| state_error("completed history byte count overflowed"))?;
            replacement_bytes = replacement_bytes
                .checked_add(bytes)
                .ok_or_else(|| state_error("completed history byte count overflowed"))?;
            if replacement_bytes > MAX_HISTORY_BYTES {
                return Err(state_error("completed history exceeded 32768 UTF-8 bytes"));
            }
            replacement.push_back(CompletedExchange {
                user,
                assistant,
                bytes,
            });
        }

        self.history = replacement;
        self.history_bytes = replacement_bytes;
        self.enforce_history_bounds();
        Ok(())
    }

    /// Replaces the saved persona, default mode, and default response
    /// controls used by future turns. An actual change starts a fresh
    /// in-session conversation context. Rejected while a turn is pending, the
    /// same guard `resolve_turn` enforces, so a mutation can never land
    /// mid-turn.
    pub fn set_persona(
        &mut self,
        persona: PersonaProfile,
        mode: ConversationMode,
    ) -> Result<(), RuntimeError> {
        if self.pending_turn.is_some() {
            return Err(state_error("a quality-controlled turn is still pending"));
        }
        let default_controls = ResponseControls::new(
            persona.maximum_spoken_seconds(),
            persona.directness(),
            SpeechPace::Natural,
            FollowUpPolicy::Contextual,
            SilencePolicy::AllowWithoutFiller,
        )?;
        let changed = self.saved_persona != persona || self.default_mode != mode;
        self.saved_persona = persona;
        self.default_mode = mode;
        self.default_controls = default_controls;
        if changed {
            self.clear_history();
        }
        Ok(())
    }

    pub fn resolve_turn(
        &mut self,
        turn_id: TurnId,
        transcript: impl Into<String>,
        mode: Option<ConversationMode>,
    ) -> Result<Option<ResolvedConversationQuality>, RuntimeError> {
        if self.pending_turn.is_some() {
            return Err(state_error("a quality-controlled turn is still pending"));
        }

        let transcript = transcript.into();
        if transcript.trim().is_empty() {
            return Ok(None);
        }
        let user = ConversationMessage::new(ConversationRole::User, transcript)?;
        let mut signals =
            detect_signals(user.text(), self.previous_assistant_ended_with_question());
        if self.interruption_pending {
            signals.insert(0, ConversationSignal::Interrupted);
            self.interruption_pending = false;
        }
        if signals.contains(&ConversationSignal::RapidTopicChange) {
            self.clear_history();
        }

        let controls = self.resolve_controls(user.text(), &signals)?;
        let mode = mode.unwrap_or(self.default_mode);
        let history_messages = self.history_messages();
        let context_sources = context_sources(&signals, history_messages.is_empty());
        let decision = QualityDecision::new(
            turn_id,
            mode,
            controls,
            signals,
            history_messages.len(),
            context_sources,
        )?;
        let relationship_guidance = relationship_guidance(history_messages.is_empty());
        let standing_guidance = standing_guidance(&self.saved_persona, mode);
        let turn_guidance = turn_guidance(&decision, relationship_guidance);

        self.pending_turn = Some(PendingTurn { turn_id, user });
        self.last_decision = Some(decision.clone());

        Ok(Some(ResolvedConversationQuality {
            saved_persona: self.saved_persona.clone(),
            decision,
            history_messages,
            standing_guidance,
            turn_guidance,
            relationship_guidance: relationship_guidance.to_owned(),
        }))
    }

    pub fn complete_turn(
        &mut self,
        turn_id: TurnId,
        assistant_output: impl Into<String>,
    ) -> Result<(), RuntimeError> {
        let pending = self.take_pending(turn_id)?;
        self.remember(pending.user, assistant_output.into())
    }

    fn remember(
        &mut self,
        user: ConversationMessage,
        assistant_output: String,
    ) -> Result<(), RuntimeError> {
        if assistant_output.len() > MAX_HISTORY_BYTES {
            return Ok(());
        }
        let assistant = ConversationMessage::new(ConversationRole::Assistant, assistant_output)?;
        let bytes = user.text().len() + assistant.text().len();
        if bytes > MAX_HISTORY_BYTES {
            return Ok(());
        }

        self.history.push_back(CompletedExchange {
            user,
            assistant,
            bytes,
        });
        self.history_bytes += bytes;
        self.enforce_history_bounds();
        Ok(())
    }

    pub fn discard_turn(&mut self, turn_id: TurnId) -> Result<(), RuntimeError> {
        self.take_pending(turn_id).map(|_| ())
    }

    /// Records who said the pending turn, so its exchange keeps the tag in history.
    pub fn label_pending_turn(
        &mut self,
        turn_id: TurnId,
        speaker: SpeakerTag,
    ) -> Result<(), RuntimeError> {
        match self.pending_turn.as_mut() {
            Some(pending) if pending.turn_id == turn_id => {
                pending.user = pending.user.clone().with_speaker(speaker);
                Ok(())
            }
            _ => Err(state_error("no pending turn to label")),
        }
    }

    /// Ends a turn the person cut off. Their words and the part of the reply that reached them
    /// stay in history: the next thing they say often refers to it. `heard` is empty when they
    /// spoke before the reply did.
    pub fn interrupt_turn(&mut self, turn_id: TurnId, heard: &str) -> Result<(), RuntimeError> {
        let pending = self.take_pending(turn_id)?;
        self.interruption_pending = true;
        self.remember(pending.user, format!("{}{CUT_OFF}", heard.trim_end()))
    }

    fn previous_assistant_ended_with_question(&self) -> bool {
        self.history.back().is_some_and(|exchange| {
            exchange
                .assistant
                .text()
                .trim_end()
                .trim_end_matches(CUT_OFF)
                .ends_with(['?', '？'])
        })
    }

    fn resolve_controls(
        &self,
        transcript: &str,
        signals: &[ConversationSignal],
    ) -> Result<ResponseControls, RuntimeError> {
        let mut maximum_spoken_seconds = self.default_controls.maximum_spoken_seconds();
        // An expansive persona has explicitly chosen long-form speech, so a
        // terse prompt or an incidental interruption reduces the budget
        // proportionally instead of forcing the absolute short cap. An
        // explicit request for brevity always wins.
        let expansive = self.saved_persona.verbosity().get() >= EXPANSIVE_VERBOSITY_THRESHOLD;
        let reduced_budget = if expansive {
            (self.default_controls.maximum_spoken_seconds() / 2).max(SHORT_RESPONSE_SECONDS)
        } else {
            SHORT_RESPONSE_SECONDS
        };
        if is_short_prompt(transcript) {
            maximum_spoken_seconds = maximum_spoken_seconds.min(reduced_budget);
        }
        let explicit_brevity = signals.iter().any(|signal| {
            matches!(
                signal,
                ConversationSignal::ShorterRequested | ConversationSignal::StopExplaining
            )
        });
        if explicit_brevity {
            maximum_spoken_seconds = maximum_spoken_seconds
                .min(SHORT_RESPONSE_SECONDS)
                .min((self.default_controls.maximum_spoken_seconds() / 2).max(1));
        } else if signals.contains(&ConversationSignal::Interrupted) {
            maximum_spoken_seconds = maximum_spoken_seconds
                .min(reduced_budget)
                .min((self.default_controls.maximum_spoken_seconds() / 2).max(1));
        }

        let hesitant = signals.contains(&ConversationSignal::Hesitation);
        let rejected = signals.contains(&ConversationSignal::QuestionRejected);
        ResponseControls::new(
            maximum_spoken_seconds,
            self.default_controls.directness(),
            if hesitant {
                SpeechPace::Measured
            } else {
                self.default_controls.pace()
            },
            if hesitant || rejected {
                FollowUpPolicy::Never
            } else {
                self.default_controls.follow_up_policy()
            },
            self.default_controls.silence_policy(),
        )
    }

    fn take_pending(&mut self, turn_id: TurnId) -> Result<PendingTurn, RuntimeError> {
        match self.pending_turn.take() {
            Some(pending) if pending.turn_id == turn_id => Ok(pending),
            Some(pending) => {
                let active_turn_id = pending.turn_id;
                self.pending_turn = Some(pending);
                Err(state_error(format!(
                    "quality turn {active_turn_id} is pending, not turn {turn_id}"
                )))
            }
            None => Err(state_error("there is no pending quality-controlled turn")),
        }
    }

    /// Drops the oldest exchanges once a limit is passed, and enough of them that the next drop
    /// is many turns away. The newest exchange always stays: the next thing the person says
    /// refers to it more than to anything else.
    fn enforce_history_bounds(&mut self) {
        if self.history.len() <= MAX_HISTORY_EXCHANGES && self.history_bytes <= self.history_budget
        {
            return;
        }
        let exchanges = MAX_HISTORY_EXCHANGES * RETAINED_QUARTERS / 4;
        let bytes = self.history_budget * RETAINED_QUARTERS / 4;
        while self.history.len() > 1
            && (self.history.len() > exchanges || self.history_bytes > bytes)
        {
            let removed = self
                .history
                .pop_front()
                .expect("more than one exchange is retained");
            self.history_bytes -= removed.bytes;
        }
    }

    fn clear_history(&mut self) {
        self.history.clear();
        self.history_bytes = 0;
    }
}

fn detect_signals(
    transcript: &str,
    previous_assistant_asked_question: bool,
) -> Vec<ConversationSignal> {
    let normalized = normalize(transcript);
    let mut signals = Vec::new();

    if contains_any(
        &normalized,
        &["shorter", "briefly", "keep it short", "简短一点", "说短点"],
    ) {
        signals.push(ConversationSignal::ShorterRequested);
    }
    if contains_any(
        &normalized,
        &[
            "stop explaining",
            "don't explain",
            "do not explain",
            "no more explanation",
            "别解释了",
            "不要解释",
        ],
    ) {
        signals.push(ConversationSignal::StopExplaining);
    }
    if previous_assistant_asked_question && is_explicit_question_rejection(&normalized) {
        signals.push(ConversationSignal::QuestionRejected);
    }
    if normalized.contains("...")
        || normalized.contains('…')
        || contains_token(&normalized, &["um", "uh", "hmm", "呃", "嗯"])
    {
        signals.push(ConversationSignal::Hesitation);
    }
    if contains_any(
        &normalized,
        &[
            "different topic",
            "change the subject",
            "switch topics",
            "new topic",
            "talk about something else",
            "let's move on",
            "换个话题",
            "换一个话题",
            "不聊这个",
            "先不说这个",
            "说点别的",
            "聊点别的",
        ],
    ) {
        signals.push(ConversationSignal::RapidTopicChange);
    }

    signals
}

fn normalize(input: &str) -> String {
    input
        .trim()
        .trim_matches(|character: char| {
            matches!(
                character,
                '.' | ',' | '!' | '?' | ';' | ':' | '。' | '，' | '！' | '？' | '；' | '：'
            )
        })
        .to_lowercase()
}

fn contains_any(input: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|phrase| input.contains(phrase))
}

fn contains_token(input: &str, tokens: &[&str]) -> bool {
    input
        .split(|character: char| !character.is_alphanumeric())
        .any(|word| tokens.contains(&word))
}

fn is_explicit_question_rejection(input: &str) -> bool {
    matches!(
        input,
        "no" | "no thanks"
            | "i'd rather not"
            | "i would rather not"
            | "don't ask me that"
            | "do not ask me that"
            | "not answering that"
            | "不想回答"
            | "别问了"
    )
}

fn is_short_prompt(input: &str) -> bool {
    let word_count = input.split_whitespace().count();
    input.chars().count() <= SHORT_PROMPT_CHARACTERS
        || (word_count > 1 && word_count <= SHORT_PROMPT_WORDS)
}

fn context_sources(signals: &[ConversationSignal], history_is_empty: bool) -> Vec<ContextSource> {
    let mut sources = vec![ContextSource::SavedPersona];
    if !history_is_empty {
        sources.push(ContextSource::RecentHistory);
    }
    sources.push(ContextSource::CurrentTurn);
    if signals.contains(&ConversationSignal::Interrupted) {
        sources.push(ContextSource::BargeIn);
    }
    if signals.iter().any(|signal| {
        matches!(
            signal,
            ConversationSignal::ShorterRequested
                | ConversationSignal::StopExplaining
                | ConversationSignal::QuestionRejected
                | ConversationSignal::RapidTopicChange
        )
    }) {
        sources.push(ContextSource::TemporaryCorrection);
    }
    sources
}

fn relationship_guidance(history_is_empty: bool) -> &'static str {
    if history_is_empty {
        "Use only the current turn to establish tone; do not imply shared history or earned familiarity."
    } else {
        "Let warmth and familiarity reflect only the supplied shared context, user reciprocity, pacing, and rapport; do not manufacture closeness."
    }
}

fn standing_guidance(persona: &PersonaProfile, mode: ConversationMode) -> String {
    format!(
        concat!(
            "Saved persona levels (0-100): warmth={}, humor={}, teasing={}, initiative={}, ",
            "directness={}, intimacy={}, verbosity={}, follow_up_frequency={}. ",
            "Intimacy may shape tone only when supported by shared context and reciprocity; ",
            "intimacy never authorizes affection by itself. ",
            "Use {} mode. ",
            "Talk the way people talk. Answer what the person says now. When they change the ",
            "subject, go along with it: do not remark on it, and return to the old subject only ",
            "when they do. A greeting gets a short greeting back."
        ),
        persona.warmth().get(),
        persona.humor().get(),
        persona.teasing().get(),
        persona.initiative().get(),
        persona.directness().get(),
        persona.intimacy().get(),
        persona.verbosity().get(),
        persona.follow_up_frequency().get(),
        mode.as_str(),
    )
}

/// A model keeps to a length better when it is also given as a count. The counts are a little less
/// than a voice says in that time: 2 English words or 3.5 Chinese characters a second.
fn turn_guidance(decision: &QualityDecision, relationship: &str) -> String {
    let controls = decision.controls();
    let seconds = u32::from(controls.maximum_spoken_seconds());
    let mut guidance = format!(
        concat!(
            "Finish this reply within {} seconds of speech: at most {} English words or {} ",
            "Chinese characters, in complete sentences, and much less when little was asked. ",
            "Use {} pace and {} directness. ",
            "Follow-up policy is {}. Silence may remain without filler. {} ",
            // This text is English and comes last; without the sentence some replies were too.
            "Unless told otherwise, reply in the language of the person's message."
        ),
        seconds,
        seconds * 2,
        seconds * 7 / 2,
        controls.pace().as_str(),
        controls.directness().get(),
        controls.follow_up_policy().as_str(),
        relationship,
    );
    if decision
        .signals()
        .contains(&ConversationSignal::QuestionRejected)
    {
        guidance.push_str(" Do not repeat or rephrase the rejected question.");
    }
    if decision
        .signals()
        .contains(&ConversationSignal::RapidTopicChange)
    {
        guidance.push_str(" Follow the new topic without returning to the previous one.");
    }
    if decision.signals().contains(&ConversationSignal::Hesitation) {
        guidance.push_str(" Leave the user room to continue without pressure.");
    }
    if decision
        .signals()
        .contains(&ConversationSignal::Interrupted)
    {
        // Not "resume": a model then goes on with the reply it was stopped in.
        guidance.push_str(
            " They cut your last answer short: leave the rest of it unsaid unless they ask for it.",
        );
    }
    guidance
}

fn state_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::new(
        RuntimeErrorKind::InvalidState,
        RuntimeStage::Runtime,
        message,
    )
}
