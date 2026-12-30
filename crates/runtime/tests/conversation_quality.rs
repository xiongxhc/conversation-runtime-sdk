use conversation_protocol::{
    ContextSource, ConversationContextExchange, ConversationMode, ConversationRole,
    ConversationSignal, FollowUpPolicy, PersonaLevel, PersonaProfile, ResponseControls,
    SilencePolicy, SpeechPace, TurnId, MAX_HISTORY_BYTES,
};
use conversation_runtime::ConversationQualityController;

fn expansive_controller() -> ConversationQualityController {
    ConversationQualityController::new(
        PersonaProfile::new(
            level(95),
            level(50),
            level(30),
            level(40),
            level(25),
            level(95),
            level(85),
            level(40),
        ),
        ResponseControls::new(
            60,
            level(25),
            SpeechPace::Natural,
            FollowUpPolicy::Contextual,
            SilencePolicy::AllowWithoutFiller,
        )
        .unwrap(),
        ConversationMode::Companionship,
    )
}

#[test]
fn expansive_verbosity_keeps_short_prompts_at_half_the_default_budget() {
    let mut controller = expansive_controller();
    let resolved = controller
        .resolve_turn(TurnId::new(1), "Hello", None)
        .unwrap()
        .unwrap();

    assert_eq!(resolved.decision().controls().maximum_spoken_seconds(), 30);
}

#[test]
fn expansive_verbosity_keeps_interrupted_turns_proportional() {
    let mut controller = expansive_controller();
    let _ = controller
        .resolve_turn(TurnId::new(1), "Hello", None)
        .unwrap()
        .unwrap();
    controller.interrupt_turn(TurnId::new(1), "").unwrap();
    let resolved = controller
        .resolve_turn(TurnId::new(2), "Hello", None)
        .unwrap()
        .unwrap();

    assert!(resolved
        .decision()
        .signals()
        .contains(&ConversationSignal::Interrupted));
    assert_eq!(resolved.decision().controls().maximum_spoken_seconds(), 30);
}

#[test]
fn explicit_brevity_requests_stay_short_for_expansive_personas() {
    let mut controller = expansive_controller();
    let resolved = controller
        .resolve_turn(TurnId::new(1), "shorter", None)
        .unwrap()
        .unwrap();

    assert_eq!(resolved.decision().controls().maximum_spoken_seconds(), 8);
}

#[test]
fn short_prompts_resolve_to_short_spoken_controls_in_every_mode() {
    for mode in [
        ConversationMode::DirectAnswer,
        ConversationMode::Companionship,
        ConversationMode::Brainstorming,
        ConversationMode::Reflective,
    ] {
        let mut controller = controller();
        let resolved = controller
            .resolve_turn(TurnId::new(1), "Hello", Some(mode))
            .unwrap()
            .unwrap();

        assert_eq!(resolved.decision().mode(), mode);
        assert_eq!(resolved.decision().controls().maximum_spoken_seconds(), 8);
        assert_eq!(resolved.history_messages().len(), 0);
    }
}

#[test]
fn long_unsegmented_cjk_input_does_not_look_like_one_short_word() {
    let mut controller = controller();
    let resolved = controller
        .resolve_turn(
            TurnId::new(1),
            "这是一个明显超过二十四个汉字而且没有空格的详细说明请求请完整回答",
            None,
        )
        .unwrap()
        .unwrap();

    assert_eq!(resolved.decision().controls().maximum_spoken_seconds(), 20);
}

#[test]
fn explicit_multilingual_signals_resolve_conservative_turn_controls() {
    let scenarios = [
        ("shorter", ConversationSignal::ShorterRequested),
        ("简短一点", ConversationSignal::ShorterRequested),
        ("stop explaining", ConversationSignal::StopExplaining),
        ("别解释了", ConversationSignal::StopExplaining),
        ("um... maybe", ConversationSignal::Hesitation),
        ("换个话题，聊音乐", ConversationSignal::RapidTopicChange),
        (
            "Let's talk about something else",
            ConversationSignal::RapidTopicChange,
        ),
        ("不聊这个了，说点别的", ConversationSignal::RapidTopicChange),
    ];

    for (input, expected_signal) in scenarios {
        let mut controller = controller();
        let resolved = controller
            .resolve_turn(TurnId::new(1), input, None)
            .unwrap()
            .unwrap();

        assert!(resolved.decision().signals().contains(&expected_signal));
        if matches!(
            expected_signal,
            ConversationSignal::ShorterRequested | ConversationSignal::StopExplaining
        ) {
            assert_eq!(resolved.decision().controls().maximum_spoken_seconds(), 8);
        }
        if expected_signal == ConversationSignal::Hesitation {
            assert_eq!(resolved.decision().controls().pace(), SpeechPace::Measured);
            assert_eq!(
                resolved.decision().controls().follow_up_policy(),
                FollowUpPolicy::Never
            );
        }
    }
}

#[test]
fn explicit_topic_change_omits_prior_topic_from_the_generation_context() {
    let mut controller = controller();
    controller
        .resolve_turn(
            TurnId::new(1),
            "Explain why the database migration failed",
            None,
        )
        .unwrap()
        .unwrap();
    controller
        .complete_turn(
            TurnId::new(1),
            "The migration failed because the schema version was stale.",
        )
        .unwrap();

    let resolved = controller
        .resolve_turn(TurnId::new(2), "换个话题，聊音乐", None)
        .unwrap()
        .unwrap();

    assert!(resolved
        .decision()
        .signals()
        .contains(&ConversationSignal::RapidTopicChange));
    assert!(resolved.history_messages().is_empty());
    assert_eq!(resolved.decision().history_message_count(), 0);
    assert!(!resolved
        .decision()
        .context_sources()
        .contains(&ContextSource::RecentHistory));
    assert!(resolved
        .decision()
        .context_sources()
        .contains(&ContextSource::TemporaryCorrection));
    assert!(controller.history_messages().is_empty());

    controller
        .complete_turn(TurnId::new(2), "Let's discuss rhythm and melody.")
        .unwrap();
    let following = controller
        .resolve_turn(TurnId::new(3), "Start with rhythm", None)
        .unwrap()
        .unwrap();
    assert_eq!(following.history_messages().len(), 2);
    assert!(following
        .history_messages()
        .iter()
        .all(|message| !message.text().contains("migration")));
}

#[test]
fn additive_transitions_preserve_relevant_conversation_history() {
    for input in [
        "By the way, which migration version did we use?",
        "另外，我们还要检查回滚方案",
    ] {
        let mut controller = controller();
        controller
            .resolve_turn(TurnId::new(1), "Review the database migration", None)
            .unwrap()
            .unwrap();
        controller
            .complete_turn(TurnId::new(1), "The migration uses schema version seven.")
            .unwrap();

        let resolved = controller
            .resolve_turn(TurnId::new(2), input, None)
            .unwrap()
            .unwrap();

        assert!(!resolved
            .decision()
            .signals()
            .contains(&ConversationSignal::RapidTopicChange));
        assert_eq!(resolved.history_messages().len(), 2);
    }
}

#[test]
fn rejected_question_is_not_inferred_without_a_completed_question() {
    let mut with_question = controller();
    let first = with_question
        .resolve_turn(TurnId::new(1), "Tell me something", None)
        .unwrap()
        .unwrap();
    assert!(!first
        .decision()
        .signals()
        .contains(&ConversationSignal::QuestionRejected));
    with_question
        .complete_turn(TurnId::new(1), "What would you like to discuss?")
        .unwrap();

    let rejected = with_question
        .resolve_turn(TurnId::new(2), "I'd rather not", None)
        .unwrap()
        .unwrap();
    assert!(rejected
        .decision()
        .signals()
        .contains(&ConversationSignal::QuestionRejected));
    assert_eq!(
        rejected.decision().controls().follow_up_policy(),
        FollowUpPolicy::Never
    );
    assert!(rejected
        .turn_guidance()
        .contains("Do not repeat or rephrase the rejected question"));

    let mut fresh = controller();
    let not_rejected = fresh
        .resolve_turn(TurnId::new(1), "I'd rather not", None)
        .unwrap()
        .unwrap();
    assert!(!not_rejected
        .decision()
        .signals()
        .contains(&ConversationSignal::QuestionRejected));
}

#[test]
fn interruption_constrains_exactly_the_next_resolved_turn() {
    let mut controller = controller();
    controller
        .resolve_turn(TurnId::new(1), "Explain the architecture in detail", None)
        .unwrap()
        .unwrap();
    controller.interrupt_turn(TurnId::new(1), "").unwrap();

    let constrained = controller
        .resolve_turn(TurnId::new(2), "Continue", None)
        .unwrap()
        .unwrap();
    assert!(constrained
        .decision()
        .signals()
        .contains(&ConversationSignal::Interrupted));
    assert_eq!(
        constrained.decision().controls().maximum_spoken_seconds(),
        8
    );
    assert!(constrained
        .decision()
        .context_sources()
        .contains(&ContextSource::BargeIn));
    controller.discard_turn(TurnId::new(2)).unwrap();

    let following = controller
        .resolve_turn(
            TurnId::new(3),
            "Now continue normally with enough detail",
            None,
        )
        .unwrap()
        .unwrap();
    assert!(!following
        .decision()
        .signals()
        .contains(&ConversationSignal::Interrupted));
}

#[test]
fn temporary_corrections_never_mutate_saved_persona() {
    let persona = PersonaProfile::new(
        level(91),
        level(62),
        level(33),
        level(44),
        level(85),
        level(21),
        level(17),
        level(29),
    );
    let mut controller = ConversationQualityController::new(
        persona.clone(),
        ResponseControls::default(),
        ConversationMode::DirectAnswer,
    );

    controller
        .resolve_turn(TurnId::new(1), "shorter", None)
        .unwrap()
        .unwrap();

    assert_eq!(controller.saved_persona(), &persona);
    assert_eq!(controller.default_controls(), &ResponseControls::default());
    assert_eq!(controller.default_mode(), ConversationMode::DirectAnswer);
}

#[test]
fn only_completed_turns_enter_bounded_history() {
    let mut controller = controller();
    controller
        .resolve_turn(TurnId::new(1), "cancelled user text", None)
        .unwrap()
        .unwrap();
    controller.discard_turn(TurnId::new(1)).unwrap();
    assert!(controller.history_messages().is_empty());

    controller
        .resolve_turn(TurnId::new(2), "completed user text", None)
        .unwrap()
        .unwrap();
    controller
        .complete_turn(TurnId::new(2), "completed assistant text")
        .unwrap();
    let history = controller.history_messages();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].role(), ConversationRole::User);
    assert_eq!(history[0].text(), "completed user text");
    assert_eq!(history[1].role(), ConversationRole::Assistant);
    assert_eq!(history[1].text(), "completed assistant text");
}

#[test]
fn passing_the_exchange_limit_drops_the_oldest_quarter_at_once() {
    let mut controller = controller();
    for turn in 1..=64 {
        complete_exchange(&mut controller, turn, "user", "assistant");
    }
    let history = controller.history_messages();
    assert_eq!(history.len(), 128);
    assert_eq!(history[0].text(), "user 1");

    complete_exchange(&mut controller, 65, "user", "assistant");
    let history = controller.history_messages();
    assert_eq!(history.len(), 96);
    assert_eq!(history[0].text(), "user 18");
    assert_eq!(history[95].text(), "assistant 65");

    // The start of the prompt then stays the same, so the model does not read it again.
    for turn in 66..=81 {
        complete_exchange(&mut controller, turn, "user", "assistant");
        assert_eq!(controller.history_messages()[0].text(), "user 18");
    }
    assert_eq!(controller.history_messages().len(), 128);
}

#[test]
fn passing_the_byte_budget_drops_to_three_quarters_of_it() {
    let mut controller = controller().with_history_budget(8 * 1024);
    for turn in 11..=18 {
        complete_exchange(&mut controller, turn, &"u".repeat(509), &"a".repeat(509));
    }
    assert_eq!(controller.history_bytes(), 8 * 1024);

    complete_exchange(&mut controller, 19, &"u".repeat(509), &"a".repeat(509));

    assert_eq!(controller.history_bytes(), 6 * 1024);
    let history = controller.history_messages();
    assert!(history[0].text().ends_with(" 14"));
    assert!(history[11].text().ends_with(" 19"));
}

#[test]
fn the_newest_exchange_stays_even_when_it_is_larger_than_the_budget() {
    let mut controller = controller().with_history_budget(8 * 1024);
    complete_exchange(&mut controller, 1, "earlier", "reply");
    complete_exchange(&mut controller, 2, &"u".repeat(5_000), &"a".repeat(5_000));

    let history = controller.history_messages();
    assert_eq!(history.len(), 2);
    assert!(history[1].text().ends_with(" 2"));

    complete_exchange(&mut controller, 3, "next", "reply");
    let history = controller.history_messages();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].text(), "next 3");
}

#[test]
fn a_seed_larger_than_the_budget_is_accepted_and_trimmed() {
    let mut controller = controller().with_history_budget(8 * 1024);
    let seed = (10..26)
        .map(|index| {
            ConversationContextExchange::new(
                format!("{} {index}", "u".repeat(509)),
                format!("{} {index}", "a".repeat(509)),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();

    controller.replace_completed_history(&seed).unwrap();

    assert_eq!(controller.history_bytes(), 6 * 1024);
    let history = controller.history_messages();
    assert!(history[0].text().ends_with(" 20"));
    assert!(history[11].text().ends_with(" 25"));
}

#[test]
fn a_history_budget_never_exceeds_the_history_limit() {
    let mut controller = controller().with_history_budget(usize::MAX);
    for turn in 1..=5 {
        complete_exchange(
            &mut controller,
            turn,
            &"u".repeat(5_000),
            &"a".repeat(5_000),
        );
    }
    assert!(controller.history_bytes() <= MAX_HISTORY_BYTES);
}

#[test]
fn history_byte_budget_evicts_whole_old_exchanges() {
    let mut controller = controller();
    for turn in 1..=8 {
        controller
            .resolve_turn(
                TurnId::new(turn),
                format!("user-{turn}-{}", "u".repeat(2_100)),
                None,
            )
            .unwrap()
            .unwrap();
        controller
            .complete_turn(
                TurnId::new(turn),
                format!("assistant-{turn}-{}", "a".repeat(2_100)),
            )
            .unwrap();
    }

    let history = controller.history_messages();
    assert!(history.len() < 16);
    assert_eq!(history.len() % 2, 0);
    assert!(controller.history_bytes() <= 32 * 1024);
    assert!(!history
        .iter()
        .any(|message| message.text().starts_with("user-1-")));
}

#[test]
fn history_byte_budget_counts_multibyte_utf8_bytes_and_evicts_whole_exchanges() {
    let mut controller = controller();
    let max_message = format!("{}x", "界".repeat(5_461));
    assert_eq!(max_message.len(), 16 * 1024);

    controller
        .resolve_turn(TurnId::new(1), max_message.clone(), None)
        .unwrap()
        .unwrap();
    controller
        .complete_turn(TurnId::new(1), max_message)
        .unwrap();
    assert_eq!(controller.history_bytes(), 32 * 1024);

    controller
        .resolve_turn(TurnId::new(2), "next", None)
        .unwrap()
        .unwrap();
    controller.complete_turn(TurnId::new(2), "reply").unwrap();

    let history = controller.history_messages();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].text(), "next");
    assert_eq!(history[1].text(), "reply");
    assert_eq!(controller.history_bytes(), "next".len() + "reply".len());
}

#[test]
fn completed_history_replacement_accepts_exact_count_and_byte_boundaries() {
    let mut controller = controller();
    let sixteen = (0..16)
        .map(|index| {
            ConversationContextExchange::new(
                format!("seeded user {index}"),
                format!("seeded assistant {index}"),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();

    controller.replace_completed_history(&sixteen).unwrap();

    let messages = controller.history_messages();
    assert_eq!(messages.len(), 32);
    assert_eq!(messages[0].text(), "seeded user 0");
    assert_eq!(messages[1].text(), "seeded assistant 0");
    assert_eq!(messages[30].text(), "seeded user 15");
    assert_eq!(messages[31].text(), "seeded assistant 15");

    let exact_bytes = vec![ConversationContextExchange::new(
        "u".repeat(MAX_HISTORY_BYTES / 2),
        "a".repeat(MAX_HISTORY_BYTES / 2),
    )
    .unwrap()];
    controller.replace_completed_history(&exact_bytes).unwrap();

    assert_eq!(controller.history_bytes(), MAX_HISTORY_BYTES);
    assert_eq!(controller.history_messages().len(), 2);
}

#[test]
fn completed_history_replacement_validates_every_exchange_before_mutating() {
    let mut controller = controller();
    let original =
        [ConversationContextExchange::new("original user", "original assistant").unwrap()];
    controller.replace_completed_history(&original).unwrap();
    let expected = controller.history_messages();

    let too_many = (0..65)
        .map(|index| {
            ConversationContextExchange::new(format!("user {index}"), "assistant").unwrap()
        })
        .collect::<Vec<_>>();
    assert!(controller.replace_completed_history(&too_many).is_err());
    assert_eq!(controller.history_messages(), expected);

    let too_large = [
        ConversationContextExchange::new(
            "u".repeat(MAX_HISTORY_BYTES / 2),
            "a".repeat(MAX_HISTORY_BYTES / 2),
        )
        .unwrap(),
        ConversationContextExchange::new("later user", "later assistant").unwrap(),
    ];
    assert!(controller.replace_completed_history(&too_large).is_err());
    assert_eq!(controller.history_messages(), expected);
}

#[test]
fn completed_history_replacement_rejects_pending_turn_without_changing_state() {
    let mut controller = controller();
    let persona = controller.saved_persona().clone();
    controller
        .resolve_turn(TurnId::new(1), "pending user", None)
        .unwrap()
        .unwrap();

    let seed = [ConversationContextExchange::new("seeded user", "seeded assistant").unwrap()];
    let error = controller.replace_completed_history(&seed).unwrap_err();

    assert!(error.message().contains("pending"));
    assert_eq!(controller.saved_persona(), &persona);
    controller
        .complete_turn(TurnId::new(1), "completed assistant")
        .unwrap();
    let messages = controller.history_messages();
    assert_eq!(messages[0].text(), "pending user");
    assert_eq!(messages[1].text(), "completed assistant");
}

#[test]
fn relationship_guidance_uses_context_without_scripts_unlocks_or_quotas() {
    let mut controller = controller();
    let first = controller
        .resolve_turn(TurnId::new(1), "Hello", None)
        .unwrap()
        .unwrap();
    assert!(first.relationship_guidance().contains("current turn"));
    controller
        .complete_turn(TurnId::new(1), "Hello, good to meet you.")
        .unwrap();

    let contextual = controller
        .resolve_turn(TurnId::new(2), "Thanks", None)
        .unwrap()
        .unwrap();
    assert!(contextual
        .relationship_guidance()
        .contains("shared context, user reciprocity, pacing, and rapport"));
    for forbidden in [
        "script",
        "unlock",
        "quota",
        "frequency target",
        "special moment",
    ] {
        assert!(!contextual
            .relationship_guidance()
            .to_lowercase()
            .contains(forbidden));
    }
}

#[test]
fn standing_guidance_exposes_all_persona_levels_without_intimacy_authorizing_affection() {
    let persona = PersonaProfile::new(
        level(91),
        level(62),
        level(33),
        level(44),
        level(85),
        level(21),
        level(17),
        level(29),
    );
    let mut controller = ConversationQualityController::new(
        persona,
        ResponseControls::default(),
        ConversationMode::DirectAnswer,
    );

    let resolved = controller
        .resolve_turn(TurnId::new(1), "Hello", None)
        .unwrap()
        .unwrap();
    let guidance = resolved.standing_guidance().to_lowercase();

    for expected in [
        "warmth=91",
        "humor=62",
        "teasing=33",
        "initiative=44",
        "directness=85",
        "intimacy=21",
        "verbosity=17",
        "follow_up_frequency=29",
    ] {
        assert!(guidance.contains(expected));
    }
    assert!(guidance.contains("intimacy never authorizes affection by itself"));
    for forbidden in [
        "script",
        "unlock",
        "quota",
        "frequency target",
        "special moment",
    ] {
        assert!(!guidance.contains(forbidden));
    }
}

/// The model reads again everything after the first byte that changed, so what differs from turn
/// to turn must stay out of the part that comes before the history.
#[test]
fn only_the_turn_guidance_changes_from_turn_to_turn() {
    let mut controller = controller();
    let long = controller
        .resolve_turn(
            TurnId::new(1),
            "Tell me about the history of this old house and the people in it",
            None,
        )
        .unwrap()
        .unwrap();
    controller.complete_turn(TurnId::new(1), "answer").unwrap();
    let short = controller
        .resolve_turn(TurnId::new(2), "um, shorter please", None)
        .unwrap()
        .unwrap();

    assert_eq!(long.standing_guidance(), short.standing_guidance());
    assert!(long.turn_guidance().contains("within 20 seconds"));
    assert!(short.turn_guidance().contains("within 8 seconds"));
    assert!(short.turn_guidance().contains("measured pace"));
    assert!(short
        .turn_guidance()
        .contains("Leave the user room to continue"));
}

#[test]
fn the_reply_length_is_given_in_seconds_words_and_characters() {
    let mut controller = controller();
    let resolved = controller
        .resolve_turn(TurnId::new(1), "Hello", None)
        .unwrap()
        .unwrap();

    assert!(resolved.turn_guidance().starts_with(
        "Finish this reply within 8 seconds of speech: at most 16 English words or 28 Chinese \
         characters, in complete sentences, and much less when little was asked."
    ));
    assert!(resolved
        .turn_guidance()
        .contains("reply in the language of the person's message."));
}

#[test]
fn a_reply_that_was_cut_off_stays_unsaid_unless_the_person_asks_for_it() {
    let mut controller = controller();
    controller
        .resolve_turn(TurnId::new(1), "How do I make ice cream?", None)
        .unwrap()
        .unwrap();
    controller
        .interrupt_turn(TurnId::new(1), "Warm two cups of cream")
        .unwrap();

    let next = controller
        .resolve_turn(TurnId::new(2), "hi", None)
        .unwrap()
        .unwrap();

    assert!(next
        .turn_guidance()
        .contains("leave the rest of it unsaid unless they ask for it."));
    // A model reads "resume" as a request to go on.
    assert!(!next.turn_guidance().contains("Resume"));
    assert!(next
        .standing_guidance()
        .contains("return to the old subject only when they do."));
}

#[test]
fn set_persona_is_rejected_while_a_turn_is_pending() {
    let mut controller = controller();
    controller
        .resolve_turn(TurnId::new(1), "Hello", None)
        .unwrap()
        .unwrap();

    let new_persona = PersonaProfile::new(
        level(10),
        level(10),
        level(10),
        level(10),
        level(10),
        level(10),
        level(90),
        level(10),
    );
    let error = controller
        .set_persona(new_persona.clone(), ConversationMode::Brainstorming)
        .unwrap_err();
    assert!(error.message().contains("pending"));

    // The rejected mutation must not have taken effect.
    assert_eq!(controller.saved_persona(), &PersonaProfile::default());
    assert_eq!(controller.default_mode(), ConversationMode::DirectAnswer);

    controller.complete_turn(TurnId::new(1), "answer").unwrap();
    controller
        .set_persona(new_persona.clone(), ConversationMode::Brainstorming)
        .unwrap();
    assert_eq!(controller.saved_persona(), &new_persona);
}

#[test]
fn set_persona_takes_effect_in_the_next_resolved_turn() {
    let mut controller = controller();
    let expansive_persona = PersonaProfile::new(
        level(50),
        level(50),
        level(50),
        level(50),
        level(50),
        level(50),
        level(85),
        level(50),
    );

    controller
        .set_persona(expansive_persona.clone(), ConversationMode::Reflective)
        .unwrap();

    assert_eq!(
        controller.default_controls().maximum_spoken_seconds(),
        expansive_persona.maximum_spoken_seconds()
    );
    assert_eq!(controller.default_mode(), ConversationMode::Reflective);

    let resolved = controller
        .resolve_turn(
            TurnId::new(1),
            "Tell me a long story about the history of this old house",
            None,
        )
        .unwrap()
        .unwrap();

    assert_eq!(resolved.decision().mode(), ConversationMode::Reflective);
    assert_eq!(
        resolved.decision().controls().maximum_spoken_seconds(),
        expansive_persona.maximum_spoken_seconds()
    );
    assert!(resolved.standing_guidance().contains("verbosity=85"));
}

#[test]
fn changing_conversation_mode_clears_prior_conversation_history() {
    let mut controller = controller();
    controller
        .resolve_turn(
            TurnId::new(1),
            "Keep discussing the database migration",
            None,
        )
        .unwrap()
        .unwrap();
    controller
        .complete_turn(TurnId::new(1), "The migration still needs a schema update.")
        .unwrap();
    assert_eq!(controller.history_messages().len(), 2);

    controller
        .set_persona(PersonaProfile::default(), ConversationMode::Brainstorming)
        .unwrap();

    assert!(controller.history_messages().is_empty());
    let resolved = controller
        .resolve_turn(TurnId::new(2), "Let's explore a new product idea", None)
        .unwrap()
        .unwrap();
    assert_eq!(resolved.decision().mode(), ConversationMode::Brainstorming);
    assert!(resolved.history_messages().is_empty());
}

#[test]
fn silence_creates_no_pending_turn_or_quality_decision() {
    let mut controller = controller();

    assert!(controller
        .resolve_turn(TurnId::new(1), "  \t\n", None)
        .unwrap()
        .is_none());
    assert!(controller.last_decision().is_none());
    assert!(controller.history_messages().is_empty());
}

/// Completes one exchange whose two messages end with the turn number.
fn complete_exchange(
    controller: &mut ConversationQualityController,
    turn: u64,
    user: &str,
    assistant: &str,
) {
    controller
        .resolve_turn(TurnId::new(turn), format!("{user} {turn}"), None)
        .unwrap()
        .unwrap();
    controller
        .complete_turn(TurnId::new(turn), format!("{assistant} {turn}"))
        .unwrap();
}

fn controller() -> ConversationQualityController {
    ConversationQualityController::new(
        PersonaProfile::default(),
        ResponseControls::default(),
        ConversationMode::DirectAnswer,
    )
}

fn level(value: u8) -> PersonaLevel {
    PersonaLevel::new(value).unwrap()
}

#[test]
fn an_interrupted_question_still_counts_as_asked() {
    let mut controller = controller();
    controller
        .resolve_turn(TurnId::new(1), "I had a long day", None)
        .unwrap()
        .unwrap();
    controller
        .interrupt_turn(TurnId::new(1), "Do you want to talk about it?")
        .unwrap();

    let rejected = controller
        .resolve_turn(TurnId::new(2), "Don't ask me that", None)
        .unwrap()
        .unwrap();
    assert!(rejected
        .decision()
        .signals()
        .contains(&ConversationSignal::QuestionRejected));
}
