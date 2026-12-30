mod support;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use conversation_memory::{
    MemoryClock, MemoryContextProvider, MemoryProviderFuture, MemoryStore, MemoryStoreResult,
    SqliteMemoryContextProvider, SqliteMemoryStore,
};
use conversation_model_adapters::{
    AdapterError, AdapterFuture, AudioDeviceStatus, AudioFrame, CaptureClockPair, CaptureEpoch,
    CaptureEvent, CaptureFinish, CaptureFinishBoundary, CaptureMetadata, ContinuousAudioOutput,
    FinalizedUtterance, GenerationLanguageModel, GenerationLanguageRequest, GenerationTextDelta,
    MockContinuousAudioOutput, MockGenerationLanguageModel, MockStreamingSpeechSynthesizer,
    MockVoiceCaptureControl, PcmFormat, PcmSampleFormat, PlaybackReceipt, RecognitionEvent,
    StreamingSpeechRequest, StreamingSpeechSynthesizer, VoiceCaptureControl, VoiceInput,
    VoiceInputEvent, VoiceIoFactory, VoiceIoSession,
};
use conversation_protocol::{
    ClientVoiceSessionEvent, ComponentDescriptor, ComponentKind, ConversationContextExchange,
    ExecutionLocation, GenerationId, MemoryConfidence, MemoryDraft, MemoryKind, MemoryProvenance,
    MemoryProvenanceKind, MemoryRetention, PersonaProfile, PlaybackState, PrivacyMode,
    RecoveryDisposition, ResponseControls, RuntimeEvent, RuntimeStage, SessionId, TurnId,
    UnixTimestampMillis, UtteranceId, VoiceActivity, VoiceResponseMode, VoiceSessionEvent,
    VoiceSessionPolicy, VoiceTimingMilestone,
};
use conversation_runtime::{
    ConversationContext, ConversationQualityController, ConversationTurnSource, RecordingSettings,
    SessionRecorder, TextTurnEventStream, TextTurnRuntime, TranscriptCleanupRemovals,
    TranscriptCleanupStats, VoiceSessionAdapters, VoiceSessionEventStream, VoiceSessionRuntime,
};
use tempfile::TempDir;
use tokio::sync::{mpsc, Notify};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const SESSION_ID: SessionId = SessionId::new(1);

#[tokio::test]
async fn capture_finish_completes_only_after_the_voice_fifo_reaches_the_recorder() {
    let directory = tempfile::tempdir().unwrap();
    let key_env = "RUNTIME_CAPTURE_FINISH_VOICE_TEST_KEY";
    std::env::set_var(
        key_env,
        "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
    );
    let settings = RecordingSettings::new(directory.path(), key_env).unwrap();
    let recorder = Arc::new(tokio::sync::Mutex::new(
        SessionRecorder::start_timed(&settings, SESSION_ID).unwrap(),
    ));
    let (input, input_receiver) = mpsc::channel(32);
    let factory = Arc::new(TestVoiceIoFactory::new(
        input_receiver,
        Arc::new(MockContinuousAudioOutput::new()),
    ));
    let runtime = VoiceSessionRuntime::new(
        conversation_context(),
        VoiceSessionAdapters::new(
            factory.clone(),
            Arc::new(MockGenerationLanguageModel::new(Vec::<String>::new())),
            Arc::new(MockStreamingSpeechSynthesizer::new([])),
        )
        .with_recorder(recorder.clone()),
    );
    let mut events = runtime.start(policy()).await.unwrap();
    timeout(Duration::from_secs(1), factory.wait_for_input_start())
        .await
        .unwrap();
    assert_session_started(events.recv().await);

    let guard = recorder.lock().await;
    input
        .send(Ok(VoiceInputEvent::CaptureMetadata(
            CaptureMetadata::Epoch(CaptureEpoch {
                bridge_session_id: "bridge-independent".into(),
                clock_domain_id: "source-process".into(),
                capture_epoch: 1,
            }),
        )))
        .await
        .unwrap();
    input
        .send(Ok(VoiceInputEvent::CaptureMetadata(
            CaptureMetadata::ClockPair(CaptureClockPair {
                clock_domain_id: "source-process".into(),
                wall_epoch: 1,
                sequence: 1,
                host_before_ns: 1_000_000_000,
                local_unix_ns: 2_000_000_000,
                host_after_ns: 1_000_000_000,
                wall_resolution_ns: 1,
                external_utc_accuracy_ns: None,
            }),
        )))
        .await
        .unwrap();
    let (finish, mut completion) =
        CaptureFinish::new(CaptureFinishBoundary::new(SESSION_ID, 1, false, 0, 0, 1).unwrap());
    input
        .send(Ok(VoiceInputEvent::CaptureFinish(finish)))
        .await
        .unwrap();
    tokio::task::yield_now().await;
    assert!(matches!(
        completion.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    drop(guard);
    timeout(Duration::from_secs(1), &mut completion)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    runtime.shutdown().await.unwrap();
    while events
        .recv()
        .await
        .is_some_and(|event| !event.is_session_terminal())
    {}
    std::env::remove_var(key_env);
}

#[tokio::test]
async fn capture_finish_fails_when_the_voice_session_has_no_timed_recorder() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);
    let (finish, completion) =
        CaptureFinish::new(CaptureFinishBoundary::new(SESSION_ID, 1, false, 0, 0, 1).unwrap());
    harness.send(VoiceInputEvent::CaptureFinish(finish)).await;
    assert_eq!(
        timeout(Duration::from_secs(1), completion)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err()
            .message(),
        "timed recording is unavailable"
    );
    harness.shutdown(&mut events).await;
}

/// Loading a model takes longer than the first sentence, so it starts with the session. One that
/// may only be recorded leaves the model alone.
#[tokio::test]
async fn a_session_that_answers_prepares_the_model_before_anyone_speaks() {
    struct Prepared(MockGenerationLanguageModel, AtomicUsize);
    impl GenerationLanguageModel for Prepared {
        fn stream(
            &self,
            request: GenerationLanguageRequest,
            cancellation: CancellationToken,
        ) -> mpsc::Receiver<Result<GenerationTextDelta, AdapterError>> {
            self.0.stream(request, cancellation)
        }

        fn prepare(&self) {
            self.1.fetch_add(1, Ordering::SeqCst);
        }
    }
    for (mode, prepared) in [
        (VoiceResponseMode::Automatic, 1),
        (VoiceResponseMode::ExternalGate, 0),
    ] {
        let language = Arc::new(Prepared(
            MockGenerationLanguageModel::new(["unused"]),
            AtomicUsize::new(0),
        ));
        let mut harness = VoiceSessionHarness::new();
        harness.runtime = VoiceSessionRuntime::new(
            conversation_context(),
            VoiceSessionAdapters::new(
                harness.factory.clone(),
                language.clone(),
                Arc::new(PerTurnSpeech),
            ),
        );

        let started = harness
            .runtime
            .start_with_response_mode(policy(), mode)
            .await;
        let mut events = started.unwrap();
        assert_session_started(events.recv().await);

        assert_eq!(language.1.load(Ordering::SeqCst), prepared);
        assert!(language.0.requests().is_empty());
        harness.shutdown(&mut events).await;
    }
}

#[tokio::test]
async fn active_audio_devices_are_published_as_session_status() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness
        .send(VoiceInputEvent::DeviceStatus(
            AudioDeviceStatus::new("MacBook Pro Microphone", "Chris 的 AirPods").unwrap(),
        ))
        .await;

    assert!(matches!(
        events.recv().await,
        Some(VoiceSessionEvent::DeviceStatus {
            input_label,
            output_label,
            ..
        }) if input_label == "MacBook Pro Microphone"
            && output_label == "Chris 的 AirPods"
    ));
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn typed_voice_typed_turns_share_history_and_monotonic_ids() {
    let context = conversation_context();
    let first_language = Arc::new(MockGenerationLanguageModel::new(["answer one"]));
    let text = TextTurnRuntime::new(context.clone(), first_language);

    let first_text = text.start_turn("typed one").await.unwrap();
    assert_eq!(first_text.identity().turn_id(), TurnId::new(1));
    drain_text_turn(first_text.into_events()).await;

    let voice = VoiceSessionHarness::with_context(
        context.clone(),
        Arc::new(MockGenerationLanguageModel::new(["answer two"])),
    );
    let mut voice_events = voice.start().await;
    assert_session_started(voice_events.recv().await);
    voice.engine_final(1, "spoken").await;
    voice.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    let observed = drain_until_turn_terminal(&mut voice_events).await;
    assert_final_and_completed(&observed, TurnId::new(2), "spoken");
    voice.shutdown(&mut voice_events).await;

    let second_language = Arc::new(MockGenerationLanguageModel::new(["answer three"]));
    let second_text = TextTurnRuntime::new(context, second_language.clone())
        .start_turn("typed two")
        .await
        .unwrap();
    assert_eq!(second_text.identity().turn_id(), TurnId::new(3));
    drain_text_turn(second_text.into_events()).await;

    let requests = second_language.requests();
    assert_eq!(
        requests[0]
            .input()
            .recent_messages()
            .iter()
            .map(|message| message.text())
            .collect::<Vec<_>>(),
        ["typed one", "answer one", "spoken", "answer two"]
    );
}

#[tokio::test(start_paused = true)]
async fn restarted_voice_sessions_continue_context_identities() {
    let context = conversation_context();
    let first = VoiceSessionHarness::with_context_for_turn(
        context.clone(),
        Arc::new(MockGenerationLanguageModel::new(["first answer"])),
        TurnId::new(1),
    );
    let mut first_events = first.start().await;
    assert_session_started(first_events.recv().await);
    first.engine_final(1, "first spoken turn").await;
    first.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    assert_final_and_completed(
        &drain_until_turn_terminal(&mut first_events).await,
        TurnId::new(1),
        "first spoken turn",
    );
    first.shutdown(&mut first_events).await;

    let second = VoiceSessionHarness::with_context_for_turn(
        context,
        Arc::new(MockGenerationLanguageModel::new(["second answer"])),
        TurnId::new(2),
    );
    let mut second_events = second.start().await;
    assert_session_started(second_events.recv().await);
    second.engine_final(1, "second spoken turn").await;
    second.speech_ended(600).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    assert_final_and_completed(
        &drain_until_turn_terminal(&mut second_events).await,
        TurnId::new(2),
        "second spoken turn",
    );
    second.shutdown(&mut second_events).await;
}

#[tokio::test(start_paused = true)]
async fn finalizes_each_utterance_from_the_silence_timer_with_increasing_identities() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.partial(1, "hel").await;
    harness.partial(1, "hello").await;
    assert_partial(events.recv().await, 1, "hel");
    assert_partial(events.recv().await, 1, "hello");
    harness.engine_final(1, "hello").await;
    harness.speech_ended(0).await;

    tokio::time::advance(Duration::from_millis(599)).await;
    tokio::task::yield_now().await;
    assert!(harness.language.requests().is_empty());

    tokio::time::advance(Duration::from_millis(1)).await;
    let first = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&first, TurnId::new(1), "hello");
    assert_eq!(harness.language.requests().len(), 1);
    assert_eq!(harness.language.requests()[0].turn_id(), TurnId::new(1));
    assert_eq!(
        harness.language.requests()[0].generation_id(),
        GenerationId::new(1)
    );

    harness.speech_started(600).await;
    assert!(matches!(
        events.recv().await,
        Some(VoiceSessionEvent::VoiceActivity {
            activity: VoiceActivity::SpeechStarted { .. },
            ..
        })
    ));
    harness.partial(2, "again").await;
    assert_partial(events.recv().await, 2, "again");
    harness.engine_final(2, "again").await;
    harness.speech_ended(600).await;
    tokio::time::advance(Duration::from_millis(600)).await;

    let second = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&second, TurnId::new(2), "again");
    assert_eq!(harness.language.requests().len(), 2);
    assert_eq!(harness.language.requests()[1].turn_id(), TurnId::new(2));
    assert_eq!(
        harness.language.requests()[1].generation_id(),
        GenerationId::new(2)
    );

    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn speech_after_a_completed_turn_flushes_its_unplayed_tail_once() {
    let output = Arc::new(MockContinuousAudioOutput::new());
    let harness = VoiceSessionHarness::with_output(output.clone());
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);
    harness.engine_final(1, "short question").await;
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    drain_until_turn_terminal(&mut events).await;
    assert!(output.flushed_generations().is_empty());

    for at_ms in [700, 900] {
        harness.speech_started(at_ms).await;
        assert_voice_activity(events.recv().await, VoiceActivity::SpeechStarted { at_ms });
        tokio::task::yield_now().await;
        assert_eq!(
            output.flushed_generations(),
            [(SESSION_ID, GenerationId::new(1))]
        );
    }

    harness.runtime.shutdown().await.unwrap();
    let rest = drain_until_session_terminal(&mut events).await;
    assert!(
        !rest
            .iter()
            .any(|event| matches!(event, VoiceSessionEvent::BargeIn { .. })),
        "a turn the client saw complete is not reported as interrupted"
    );
}

#[tokio::test(start_paused = true)]
async fn a_client_barge_in_after_completion_flushes_that_turn_only() {
    let output = Arc::new(MockContinuousAudioOutput::new());
    let harness = VoiceSessionHarness::with_output(output.clone());
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);
    harness.engine_final(1, "short question").await;
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    drain_until_turn_terminal(&mut events).await;

    let barge_in = |id| {
        harness
            .runtime
            .barge_in(TurnId::new(id), GenerationId::new(id))
    };
    barge_in(2).await.unwrap();
    assert!(output.flushed_generations().is_empty());
    barge_in(1).await.unwrap();
    assert_eq!(
        output.flushed_generations(),
        [(SESSION_ID, GenerationId::new(1))]
    );
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn speech_that_ends_during_a_typed_turn_is_answered_after_it() {
    for provider_finalized in [false, true] {
        let context = conversation_context();
        let harness = VoiceSessionHarness::with_context(
            context.clone(),
            Arc::new(MockGenerationLanguageModel::new(["Voice response."])),
        );
        let mut events = harness.start().await;
        assert_session_started(events.recv().await);
        if provider_finalized {
            harness.runtime.pause_capture().await.unwrap();
        }
        let typed = context
            .begin_turn(ConversationTurnSource::Text, "typed question")
            .await
            .unwrap()
            .identity();
        if provider_finalized {
            harness
                .send(VoiceInputEvent::Recognition(
                    RecognitionEvent::FinalizedUtterance(
                        FinalizedUtterance::new(1, "spoken question").unwrap(),
                    ),
                ))
                .await;
        } else {
            harness.engine_final(1, "spoken question").await;
            harness.speech_ended(0).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(harness.language.requests().is_empty());

        context.complete_turn(typed, "typed answer").await.unwrap();
        let observed = drain_until_turn_terminal(&mut events).await;

        assert!(
            !observed
                .iter()
                .any(|event| matches!(event, VoiceSessionEvent::SessionFailed { .. })),
            "a typed turn in progress is not a voice failure: {observed:?}"
        );
        assert_eq!(harness.language.requests().len(), 1);
        assert_eq!(
            harness.language.requests()[0].transcript(),
            "spoken question"
        );
        harness.shutdown(&mut events).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_later_session_authorizes_the_same_segment_number_with_its_own_context() {
    let context = conversation_context();
    for (turn, prior) in [(1, "first context"), (2, "second context")] {
        let harness = VoiceSessionHarness::with_context_for_turn(
            context.clone(),
            Arc::new(MockGenerationLanguageModel::new(["Voice response."])),
            TurnId::new(turn),
        );
        let mut events = harness
            .runtime
            .start_with_response_mode(policy(), VoiceResponseMode::ExternalGate)
            .await
            .unwrap();
        assert_session_started(events.recv().await);
        harness.engine_final(1, "spoken question").await;
        harness.speech_ended(0).await;
        tokio::time::sleep(Duration::from_millis(700)).await;

        harness
            .runtime
            .authorize_response(
                SESSION_ID,
                1,
                vec![ConversationContextExchange::new(prior, "answer").unwrap()],
            )
            .await
            .expect("each session authorizes its own first segment");
        drain_until_turn_terminal(&mut events).await;
        harness.shutdown(&mut events).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_queued_reply_waits_until_the_person_has_finished_speaking() {
    let started = VoiceActivity::SpeechStarted { at_ms: 0 };
    let ended = VoiceInputEvent::Activity(VoiceActivity::SpeechEnded { at_ms: 0 });
    let recognition_failure = || {
        AdapterError::new("recognition stream failed").with_stage(RuntimeStage::SpeechRecognizer)
    };
    for speech_over in [
        Some(Ok(ended)),
        Some(Ok(VoiceInputEvent::Capture(CaptureEvent::Discontinuity {
            at_ms: 0,
        }))),
        Some(Err(recognition_failure())),
        // Pausing capture: no end of speech will follow.
        None,
    ] {
        let (input, input_receiver) = mpsc::channel(32);
        let language = Arc::new(MultiTurnLanguage::new([
            LanguageOutcome::Hang,
            LanguageOutcome::Text("Second reply."),
        ]));
        let runtime = VoiceSessionRuntime::new(
            conversation_context(),
            VoiceSessionAdapters::new(
                Arc::new(TestVoiceIoFactory::new(
                    input_receiver,
                    Arc::new(MockContinuousAudioOutput::new()),
                )),
                language.clone(),
                Arc::new(PerTurnSpeech),
            ),
        );
        let mut events = runtime.start(policy()).await.unwrap();
        assert_session_started(events.recv().await);
        for (segment_id, text) in [(1, "first"), (2, "second")] {
            input
                .send(Ok(VoiceInputEvent::Recognition(
                    RecognitionEvent::FinalizedUtterance(
                        FinalizedUtterance::new(segment_id, text).unwrap(),
                    ),
                )))
                .await
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;

        input
            .send(Ok(VoiceInputEvent::Activity(started)))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(
            language.requests().len(),
            1,
            "the queued reply started over the person speaking"
        );

        match speech_over {
            Some(event) => input.send(event).await.unwrap(),
            None => runtime.pause_capture().await.unwrap(),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let requests = language.requests();
        assert_eq!(requests.len(), 2, "the queued reply is kept");
        assert_eq!(requests[1].transcript(), "second");
        runtime.shutdown().await.unwrap();
        drain_until_session_terminal(&mut events).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_burst_of_text_reaches_a_client_that_was_not_reading_whole_and_in_order() {
    let words: Vec<_> = (0..600).map(|word| format!("w{word} ")).collect();
    let mut harness = VoiceSessionHarness::new();
    harness.language = Arc::new(MockGenerationLanguageModel::new(words.clone()));
    harness.runtime = VoiceSessionRuntime::new(
        conversation_context(),
        VoiceSessionAdapters::new(
            harness.factory.clone(),
            harness.language.clone(),
            Arc::new(PerTurnSpeech),
        ),
    );
    let mut events = harness.start().await;
    harness.engine_final(1, "a long question").await;
    harness.speech_ended(0).await;
    tokio::time::sleep(Duration::from_secs(5)).await;

    let observed: Vec<_> = drain_until_turn_terminal(&mut events)
        .await
        .into_iter()
        .filter_map(|event| match event {
            VoiceSessionEvent::Turn { event, .. } => Some(event),
            _ => None,
        })
        .collect();
    assert!(matches!(
        observed.first(),
        Some(RuntimeEvent::TurnStarted { .. })
    ));
    let mut published = String::new();
    let mut deltas = 0;
    let mut completed = None;
    for event in &observed {
        match event {
            RuntimeEvent::TextDelta { delta, .. } => {
                assert_eq!(completed, None, "a delta followed the completed text");
                published.push_str(delta);
                deltas += 1;
            }
            RuntimeEvent::TextCompleted { text, .. } => completed = Some(text.clone()),
            _ => {}
        }
    }
    assert_eq!(published, words.concat());
    assert_eq!(completed.as_deref(), Some(published.as_str()));
    assert!(
        deltas <= 33,
        "{deltas} deltas were held for a stalled client"
    );
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn a_client_that_stopped_reading_does_not_delay_a_barge_in() {
    let output = Arc::new(MockContinuousAudioOutput::new());
    let harness = VoiceSessionHarness::with_output(output.clone());
    let events = harness.start().await;

    for segment_id in 1..=12 {
        harness.engine_final(segment_id, "question").await;
        harness.speech_ended(0).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        harness.speech_started(0).await;
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(
            output
                .flushed_generations()
                .last()
                .map(|(_, generation)| *generation),
            output.frames().last().map(AudioFrame::generation_id),
            "reply {segment_id} kept playing over the person speaking"
        );
    }
    drop(events);
}

#[tokio::test(start_paused = true)]
async fn an_empty_reply_fails_its_turn_with_events_the_wire_accepts() {
    let harness = VoiceSessionHarness::with_context_for_turn(
        conversation_context(),
        Arc::new(MockGenerationLanguageModel::new(Vec::<String>::new())),
        TurnId::new(1),
    );
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.engine_final(1, "anyone there").await;
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    let observed = drain_until_turn_terminal(&mut events).await;

    for event in &observed {
        ClientVoiceSessionEvent::try_from(event.clone())
            .unwrap_or_else(|error| panic!("the wire refused {event:?}: {error}"));
    }
    assert!(matches!(
        observed.last(),
        Some(VoiceSessionEvent::Turn {
            event: RuntimeEvent::TurnFailed { error, .. },
            ..
        }) if error.stage() == RuntimeStage::LanguageModel
    ));
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn a_noise_only_final_is_dropped_and_a_cleaned_final_keeps_its_turn() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.engine_final(1, "[BLANK_AUDIO]").await;
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    tokio::task::yield_now().await;
    assert!(
        harness.language.requests().is_empty(),
        "a final with nothing left after cleanup must not start a turn"
    );

    harness.speech_started(700).await;
    harness.engine_final(2, "Hello (laughter) there.").await;
    harness.speech_ended(700).await;
    tokio::time::advance(Duration::from_millis(600)).await;

    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "Hello there.");
    assert!(observed.iter().any(|event| matches!(
        event,
        VoiceSessionEvent::TranscriptFinal { segment_id: 2, .. }
    )));
    assert_eq!(harness.language.requests().len(), 1);
    assert_eq!(
        harness.runtime.transcript_cleanup_stats(),
        TranscriptCleanupStats {
            finals_cleaned: 1,
            finals_dropped: 1,
            removals: TranscriptCleanupRemovals {
                trailing_noise_units: 1,
                noise_markers: 1,
                ..TranscriptCleanupRemovals::default()
            },
        }
    );

    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn five_turn_session_recovers_after_one_language_failure() {
    let (input, input_receiver) = mpsc::channel(32);
    let output = Arc::new(MockContinuousAudioOutput::new());
    let factory = Arc::new(TestVoiceIoFactory::new(input_receiver, output));
    let language = Arc::new(MultiTurnLanguage::new([
        LanguageOutcome::Text("answer one."),
        LanguageOutcome::Failure("temporary local model failure"),
        LanguageOutcome::Text("answer three."),
        LanguageOutcome::Text("answer four."),
        LanguageOutcome::Text("answer five."),
    ]));
    let runtime = VoiceSessionRuntime::new(
        conversation_context(),
        VoiceSessionAdapters::new(factory.clone(), language.clone(), Arc::new(PerTurnSpeech)),
    );
    let mut events = runtime.start(policy()).await.unwrap();
    timeout(Duration::from_secs(1), factory.wait_for_input_start())
        .await
        .expect("voice input did not start");
    assert_session_started(events.recv().await);

    for turn_number in 1..=5_u64 {
        let at_ms = (turn_number - 1) * 600;
        input
            .send(Ok(VoiceInputEvent::Activity(
                VoiceActivity::SpeechStarted { at_ms },
            )))
            .await
            .unwrap();
        input
            .send(Ok(VoiceInputEvent::Recognition(
                conversation_model_adapters::RecognitionEvent::Hypothesis(
                    conversation_model_adapters::RecognitionHypothesis::engine_final(
                        turn_number,
                        format!("question {turn_number}"),
                    ),
                ),
            )))
            .await
            .unwrap();
        input
            .send(Ok(VoiceInputEvent::Activity(VoiceActivity::SpeechEnded {
                at_ms,
            })))
            .await
            .unwrap();
        tokio::time::advance(Duration::from_millis(600)).await;

        let observed = drain_until_turn_terminal(&mut events).await;
        let expected_turn = TurnId::new(turn_number);
        assert_eq!(
            observed
                .iter()
                .filter(|event| matches!(event, VoiceSessionEvent::Turn { event, .. } if event.is_terminal()))
                .count(),
            1
        );
        if turn_number == 2 {
            assert!(observed.iter().any(|event| matches!(
                event,
                VoiceSessionEvent::Turn {
                    event: RuntimeEvent::TurnFailed { turn_id, error },
                    ..
                } if *turn_id == expected_turn && error.stage() == RuntimeStage::LanguageModel
            )));
            assert!(matches!(
                events.recv().await,
                Some(VoiceSessionEvent::SessionFailed {
                    recovery: RecoveryDisposition::ContinueSession,
                    ..
                })
            ));
        } else {
            assert!(
                observed.iter().any(|event| matches!(
                    event,
                    VoiceSessionEvent::Turn {
                        event: RuntimeEvent::TurnCompleted { turn_id },
                        ..
                    } if *turn_id == expected_turn
                )),
                "turn {turn_number} did not complete: {observed:?}"
            );
        }
    }

    assert_eq!(
        language
            .requests()
            .iter()
            .map(GenerationLanguageRequest::turn_id)
            .collect::<Vec<_>>(),
        (1..=5).map(TurnId::new).collect::<Vec<_>>()
    );
    runtime.shutdown().await.unwrap();
    let _ = drain_until_session_terminal(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn late_recognition_waits_for_the_next_speech_window() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.engine_final(1, "first").await;
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    assert_final_and_completed(
        &drain_until_turn_terminal(&mut events).await,
        TurnId::new(1),
        "first",
    );

    harness.partial(2, "stale partial").await;
    harness.engine_final(2, "stale final").await;
    tokio::time::advance(Duration::from_millis(600)).await;
    tokio::task::yield_now().await;

    assert_eq!(harness.language.requests().len(), 1);
    tokio::select! {
        event = events.recv() => panic!("late recognition was published: {event:?}"),
        _ = tokio::time::sleep(Duration::from_millis(1)) => {}
    }

    harness.speech_started(1_200).await;
    assert!(matches!(
        events.recv().await,
        Some(VoiceSessionEvent::VoiceActivity {
            activity: VoiceActivity::SpeechStarted { .. },
            ..
        })
    ));
    harness.engine_final(3, "second").await;
    harness.speech_ended(1_200).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    assert_final_and_completed(
        &drain_until_turn_terminal(&mut events).await,
        TurnId::new(2),
        "second",
    );

    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn deadline_fires_without_any_subsequent_input_event() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.engine_final(4, "timer only").await;
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;

    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "timer only");
    assert_eq!(harness.language.requests().len(), 1);

    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn recognizer_final_arriving_after_elapsed_silence_starts_the_turn() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.partial(4, "late final").await;
    assert_partial(events.recv().await, 4, "late final");
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    tokio::task::yield_now().await;
    assert!(harness.language.requests().is_empty());

    harness.engine_final(4, "late final").await;
    tokio::time::advance(Duration::from_millis(119)).await;
    tokio::task::yield_now().await;
    assert!(harness.language.requests().is_empty());
    tokio::time::advance(Duration::from_millis(1)).await;
    harness.wait_for_request_count(1).await;

    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "late final");
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn adjacent_late_engine_finals_restart_the_short_debounce() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    tokio::task::yield_now().await;

    harness.engine_final(1, "first").await;
    tokio::time::advance(Duration::from_millis(100)).await;
    harness.engine_final(2, " second").await;
    tokio::time::advance(Duration::from_millis(119)).await;
    tokio::task::yield_now().await;
    assert!(harness.language.requests().is_empty());
    tokio::time::advance(Duration::from_millis(1)).await;
    harness.wait_for_request_count(1).await;

    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "first second");
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn resumed_speech_disarms_the_short_late_recognition_debounce() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    tokio::task::yield_now().await;
    harness.engine_final(1, "not final yet").await;

    tokio::time::advance(Duration::from_millis(119)).await;
    harness.speech_started(719).await;
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;

    assert!(harness.language.requests().is_empty());

    harness.engine_final(2, ", now it is").await;
    harness.speech_ended(1_719).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "not final yet, now it is");
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn sidecar_timestamp_skew_does_not_move_the_session_deadline() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    tokio::time::advance(Duration::from_millis(250)).await;
    harness.engine_final(4, "clock domain").await;
    harness.speech_ended(9_000_000).await;
    tokio::time::advance(Duration::from_millis(600)).await;

    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "clock domain");
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn runtime_clock_separates_new_speech_from_an_expired_partial() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.engine_final(1, "old").await;
    harness.speech_ended(9_000_000).await;
    assert_voice_activity(
        events.recv().await,
        VoiceActivity::SpeechEnded { at_ms: 9_000_000 },
    );
    assert_speech_end_timing(events.recv().await);
    harness.partial(2, " tail").await;
    assert_partial(events.recv().await, 2, " tail");
    tokio::time::advance(Duration::from_millis(600)).await;
    tokio::task::yield_now().await;
    assert!(harness.language.requests().is_empty());

    harness.speech_started(0).await;
    assert_voice_activity(
        events.recv().await,
        VoiceActivity::SpeechStarted { at_ms: 0 },
    );
    harness.engine_final(1, "new").await;
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;

    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "new");
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn capture_discontinuity_isolates_the_next_recognition_result() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.engine_final(1, "old").await;
    harness.partial(2, " tail").await;
    assert_partial(events.recv().await, 2, " tail");
    harness.discontinuity(100).await;
    harness.speech_started(101).await;
    assert_voice_activity(
        events.recv().await,
        VoiceActivity::SpeechStarted { at_ms: 101 },
    );
    harness.engine_final(1, "new").await;
    harness.speech_ended(200).await;
    tokio::time::advance(Duration::from_millis(600)).await;

    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "new");
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn resumed_speech_disarms_and_rearms_the_deadline() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.engine_final(5, "keep listening").await;
    harness.speech_ended(0).await;
    assert_voice_activity(events.recv().await, VoiceActivity::SpeechEnded { at_ms: 0 });
    assert_speech_end_timing(events.recv().await);
    tokio::time::advance(Duration::from_millis(599)).await;
    harness.speech_started(599).await;
    assert_voice_activity(
        events.recv().await,
        VoiceActivity::SpeechStarted { at_ms: 599 },
    );
    tokio::time::advance(Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    assert!(harness.language.requests().is_empty());

    harness.speech_ended(600).await;
    tokio::time::advance(Duration::from_millis(599)).await;
    tokio::task::yield_now().await;
    assert!(harness.language.requests().is_empty());
    tokio::time::advance(Duration::from_millis(1)).await;

    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "keep listening");
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn newer_same_segment_hypothesis_replaces_text_without_moving_deadline() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.engine_final(6, "old").await;
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(300)).await;
    harness.engine_final(6, "replacement").await;
    tokio::time::advance(Duration::from_millis(300)).await;

    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "replacement");
    assert_eq!(harness.language.requests()[0].transcript(), "replacement");
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn pending_replacement_segment_defers_finalization_then_joins_the_turn() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.engine_final(7, "old segment").await;
    harness.speech_ended(0).await;
    assert_voice_activity(events.recv().await, VoiceActivity::SpeechEnded { at_ms: 0 });
    assert_speech_end_timing(events.recv().await);
    tokio::time::advance(Duration::from_millis(300)).await;
    harness.partial(8, " new").await;
    assert_partial(events.recv().await, 8, " new");
    tokio::time::advance(Duration::from_millis(300)).await;
    tokio::task::yield_now().await;
    assert!(harness.language.requests().is_empty());

    harness.engine_final(8, " new segment").await;
    harness.speech_ended(600).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "old segment new segment");
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn multi_segment_utterance_finalizes_as_one_turn() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.engine_final(1, "first half").await;
    harness.engine_final(2, " second half").await;
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;

    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "first half second half");
    assert_eq!(harness.language.requests().len(), 1);
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn late_final_segment_after_silence_joins_the_same_turn() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.engine_final(1, "early").await;
    harness.speech_ended(0).await;
    assert_voice_activity(events.recv().await, VoiceActivity::SpeechEnded { at_ms: 0 });
    assert_speech_end_timing(events.recv().await);
    tokio::time::advance(Duration::from_millis(300)).await;
    harness.partial(2, " la").await;
    assert_partial(events.recv().await, 2, " la");
    tokio::time::advance(Duration::from_millis(300)).await;
    tokio::task::yield_now().await;
    assert!(harness.language.requests().is_empty());

    harness.engine_final(2, " late").await;
    tokio::time::advance(Duration::from_millis(600)).await;

    let observed = drain_until_turn_terminal(&mut events).await;
    assert_final_and_completed(&observed, TurnId::new(1), "early late");
    assert_eq!(harness.language.requests().len(), 1);
    harness.shutdown(&mut events).await;
}

#[tokio::test]
async fn rejected_policy_never_starts_the_voice_factory() {
    let harness = VoiceSessionHarness::new();
    let invalid_policy = VoiceSessionPolicy::new(
        SESSION_ID,
        PrivacyMode::LocalOnly,
        200,
        600,
        [component(
            ComponentKind::SpeechRecognition,
            "local-recognition",
        )],
    )
    .unwrap();

    let error = harness.runtime.start(invalid_policy).await.unwrap_err();

    assert_eq!(
        error.stage(),
        conversation_protocol::RuntimeStage::PrivacyPolicy
    );
    assert_eq!(harness.factory.start_count(), 0);
    assert!(!harness.factory.input_started.load(Ordering::Acquire));
}

#[tokio::test]
async fn session_started_waits_until_capture_start_completes() {
    let input = Arc::new(DelayedVoiceInput::new());
    let factory = Arc::new(DelayedVoiceIoFactory {
        input: input.clone(),
    });
    let runtime = VoiceSessionRuntime::new(
        conversation_context(),
        VoiceSessionAdapters::new(
            factory,
            Arc::new(MockGenerationLanguageModel::new(Vec::<String>::new())),
            Arc::new(MockStreamingSpeechSynthesizer::new([])),
        ),
    );
    let mut events = runtime.start(policy()).await.unwrap();
    timeout(Duration::from_secs(1), input.wait_until_starting())
        .await
        .expect("voice input start was not attempted");

    assert!(timeout(Duration::from_millis(20), events.recv())
        .await
        .is_err());

    input.release();
    assert_session_started(
        timeout(Duration::from_secs(1), events.recv())
            .await
            .expect("session start acknowledgement was not published"),
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_during_capture_start_cancels_start_and_completes() {
    let input = Arc::new(DelayedVoiceInput::new());
    let factory = Arc::new(DelayedVoiceIoFactory {
        input: input.clone(),
    });
    let runtime = VoiceSessionRuntime::new(
        conversation_context(),
        VoiceSessionAdapters::new(
            factory,
            Arc::new(MockGenerationLanguageModel::new(Vec::<String>::new())),
            Arc::new(MockStreamingSpeechSynthesizer::new([])),
        ),
    );
    let mut events = runtime.start(policy()).await.unwrap();
    timeout(Duration::from_secs(1), input.wait_until_starting())
        .await
        .expect("voice input start was not attempted");

    timeout(Duration::from_secs(1), runtime.shutdown())
        .await
        .expect("shutdown blocked behind capture-start acknowledgement")
        .unwrap();
    assert_eq!(
        timeout(Duration::from_secs(1), events.recv())
            .await
            .expect("shutdown did not publish a terminal event"),
        Some(VoiceSessionEvent::SessionEnded {
            session_id: SESSION_ID,
        })
    );
    assert_eq!(
        timeout(Duration::from_secs(1), events.recv())
            .await
            .expect("shutdown stream did not reach EOF"),
        None
    );

    let replacement_id = SessionId::new(2);
    let mut replacement = runtime.start(policy_for(replacement_id)).await.unwrap();
    input.release();
    assert!(matches!(
        timeout(Duration::from_secs(1), replacement.recv())
            .await
            .expect("replacement session did not start"),
        Some(VoiceSessionEvent::SessionStarted { session_id, .. })
            if session_id == replacement_id
    ));
    runtime.shutdown().await.unwrap();
    assert_eq!(
        timeout(Duration::from_secs(1), replacement.recv())
            .await
            .expect("replacement session did not terminate"),
        Some(VoiceSessionEvent::SessionEnded {
            session_id: replacement_id,
        })
    );
    assert_eq!(
        timeout(Duration::from_secs(1), replacement.recv())
            .await
            .expect("replacement stream did not reach EOF"),
        None
    );
}

#[tokio::test]
async fn pause_and_resume_publish_only_after_adapter_acknowledgement() {
    let harness = VoiceSessionHarness::new();
    let capture = harness.factory.capture();
    capture.gate_pause.store(true, Ordering::Release);
    capture.gate_resume.store(true, Ordering::Release);
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    let runtime = harness.runtime.clone();
    let pause = tokio::spawn(async move { runtime.pause_capture().await });
    capture.wait_for_pause_calls(1).await;
    assert!(timeout(Duration::from_millis(20), events.recv())
        .await
        .is_err());
    capture.pause_release.notify_one();
    pause.await.unwrap().unwrap();
    assert_eq!(
        events.recv().await,
        Some(VoiceSessionEvent::CapturePaused {
            session_id: SESSION_ID,
        })
    );

    let runtime = harness.runtime.clone();
    let resume = tokio::spawn(async move { runtime.resume_capture().await });
    capture.wait_for_resume_calls(1).await;
    assert!(timeout(Duration::from_millis(20), events.recv())
        .await
        .is_err());
    capture.resume_release.notify_one();
    resume.await.unwrap().unwrap();
    assert_eq!(
        events.recv().await,
        Some(VoiceSessionEvent::CaptureResumed {
            session_id: SESSION_ID,
        })
    );

    harness.shutdown(&mut events).await;
}

#[tokio::test]
async fn repeated_capture_controls_are_rejected_without_state_change() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.runtime.pause_capture().await.unwrap();
    assert!(harness.runtime.pause_capture().await.is_err());
    assert_eq!(
        events.recv().await,
        Some(VoiceSessionEvent::CapturePaused {
            session_id: SESSION_ID,
        })
    );
    assert!(timeout(Duration::from_millis(20), events.recv())
        .await
        .is_err());

    harness.runtime.resume_capture().await.unwrap();
    assert!(harness.runtime.resume_capture().await.is_err());
    assert_eq!(
        events.recv().await,
        Some(VoiceSessionEvent::CaptureResumed {
            session_id: SESSION_ID,
        })
    );
    harness.shutdown(&mut events).await;
}

#[tokio::test]
async fn shutdown_from_paused_state_completes_once() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);
    harness.runtime.pause_capture().await.unwrap();
    assert!(matches!(
        events.recv().await,
        Some(VoiceSessionEvent::CapturePaused { .. })
    ));

    harness.shutdown(&mut events).await;
}

#[tokio::test]
async fn dropping_the_session_cancels_a_pending_capture_control() {
    let harness = VoiceSessionHarness::new();
    let capture = harness.factory.capture();
    capture.gate_pause.store(true, Ordering::Release);
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    let runtime = harness.runtime.clone();
    let pause = tokio::spawn(async move { runtime.pause_capture().await });
    capture.wait_for_pause_calls(1).await;
    drop(events);

    assert!(timeout(Duration::from_secs(1), pause)
        .await
        .expect("pause command did not finish")
        .unwrap()
        .is_err());
    timeout(
        Duration::from_secs(1),
        harness.factory.wait_for_completion(),
    )
    .await
    .expect("voice I/O completion did not finish");
}

#[tokio::test(start_paused = true)]
async fn pause_during_an_active_turn_does_not_interrupt_the_turn() {
    let harness = VoiceSessionHarness::with_playback();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);
    harness.engine_final(1, "hello").await;
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    harness.wait_for_frame_count(1).await;

    harness.runtime.pause_capture().await.unwrap();
    let mut saw_paused = false;
    while !saw_paused {
        saw_paused = matches!(
            timeout(Duration::from_secs(1), events.recv())
                .await
                .unwrap(),
            Some(VoiceSessionEvent::CapturePaused { .. })
        );
    }
    harness.release_playback_acceptance();
    assert!(drain_until_turn_terminal(&mut events)
        .await
        .iter()
        .any(|event| matches!(
            event,
            VoiceSessionEvent::Turn {
                event: RuntimeEvent::TurnCompleted { .. },
                ..
            }
        )));
    harness.shutdown(&mut events).await;
}

#[tokio::test]
async fn capture_resumes_after_a_typed_turn_uses_the_shared_context() {
    let context = conversation_context();
    let harness = VoiceSessionHarness::with_context_for_turn(
        context.clone(),
        Arc::new(MockGenerationLanguageModel::new(Vec::<String>::new())),
        TurnId::new(2),
    );
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);
    harness.runtime.pause_capture().await.unwrap();
    assert!(matches!(
        events.recv().await,
        Some(VoiceSessionEvent::CapturePaused { .. })
    ));

    let typed = TextTurnRuntime::new(
        context,
        Arc::new(MockGenerationLanguageModel::new(["typed answer"])),
    )
    .start_turn("typed while paused")
    .await
    .unwrap();
    assert_eq!(typed.identity().turn_id(), TurnId::new(1));
    drain_text_turn(typed.into_events()).await;

    harness.runtime.resume_capture().await.unwrap();
    assert!(matches!(
        events.recv().await,
        Some(VoiceSessionEvent::CaptureResumed { .. })
    ));
    harness.shutdown(&mut events).await;
}

#[tokio::test]
async fn shutdown_cancels_an_in_flight_pause() {
    let harness = VoiceSessionHarness::new();
    let capture = harness.factory.capture();
    capture.gate_pause.store(true, Ordering::Release);
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    let runtime = harness.runtime.clone();
    let pause = tokio::spawn(async move { runtime.pause_capture().await });
    capture.wait_for_pause_calls(1).await;
    let runtime = harness.runtime.clone();
    let shutdown = tokio::spawn(async move { runtime.shutdown().await });

    assert!(timeout(Duration::from_secs(1), pause)
        .await
        .expect("pause did not cancel")
        .unwrap()
        .is_err());
    timeout(Duration::from_secs(1), shutdown)
        .await
        .expect("shutdown did not complete")
        .unwrap()
        .unwrap();
    assert!(matches!(
        events.recv().await,
        Some(VoiceSessionEvent::SessionEnded { .. })
    ));
}

struct RemoteMemoryProvider;

impl MemoryContextProvider for RemoteMemoryProvider {
    fn execution_location(&self) -> ExecutionLocation {
        ExecutionLocation::Remote
    }

    fn retrieve(
        &self,
        _turn_id: TurnId,
        _query: String,
        _subject: conversation_protocol::PersonId,
        _cancellation: CancellationToken,
    ) -> MemoryProviderFuture<'_> {
        unreachable!()
    }
}

#[test]
fn remote_memory_is_rejected_before_a_voice_session_can_start() {
    let harness = VoiceSessionHarness::new();
    let error = conversation_context()
        .with_memory_provider(Arc::new(RemoteMemoryProvider), ExecutionLocation::Local)
        .err()
        .expect("remote memory should be rejected");

    assert_eq!(error.stage(), RuntimeStage::Memory);
    assert_eq!(harness.factory.start_count(), 0);
}

struct FixedMemoryClock(UnixTimestampMillis);

impl MemoryClock for FixedMemoryClock {
    fn now(&self) -> MemoryStoreResult<UnixTimestampMillis> {
        Ok(self.0)
    }
}

#[tokio::test(start_paused = true)]
async fn configured_local_memory_reaches_the_voice_language_request() {
    let harness = VoiceSessionHarness::with_memory();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness.engine_final(1, "local project").await;
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;

    let observed = drain_until_turn_terminal(&mut events).await;
    assert!(observed.iter().any(|event| matches!(
        event,
        VoiceSessionEvent::Turn {
            event: RuntimeEvent::MemoryRetrieved { trace },
            ..
        } if trace.selected_items() == 1
    )));
    assert_eq!(harness.language.requests().len(), 1);
    assert_eq!(
        harness.language.requests()[0].input().memory_items()[0].content(),
        "Local project context"
    );
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn unique_partial_coalescing_remains_bounded_under_stalled_delivery() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    for segment_id in 1..=96 {
        harness
            .partial(segment_id, &format!("unique-{segment_id}"))
            .await;
    }

    for _ in 0..60 {
        assert!(matches!(
            events.recv().await,
            Some(VoiceSessionEvent::TranscriptPartial { .. })
        ));
    }
    tokio::select! {
        event = events.recv() => panic!("partial pending state exceeded its bound: {event:?}"),
        _ = tokio::time::sleep(Duration::from_millis(1)) => {}
    }

    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn stalled_consumer_backpressures_sustained_multi_turn_reliable_events() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    for segment_id in 1..=3 {
        harness.speech_started((segment_id - 1) * 600).await;
        harness
            .partial(segment_id, &format!("partial-{segment_id}"))
            .await;
        harness
            .engine_final(segment_id, &format!("final-{segment_id}"))
            .await;
        harness.speech_ended((segment_id - 1) * 600).await;
        tokio::time::advance(Duration::from_millis(600)).await;
        harness.wait_for_request_count(segment_id as usize).await;
    }

    for segment_id in 100..196 {
        harness
            .input
            .send(Ok(VoiceInputEvent::Recognition(
                conversation_model_adapters::RecognitionEvent::Hypothesis(
                    conversation_model_adapters::RecognitionHypothesis::partial(
                        segment_id,
                        format!("unique-{segment_id}"),
                    ),
                ),
            )))
            .await
            .unwrap();
        tokio::task::yield_now().await;
    }

    let mut saw_backpressure = false;
    for segment_id in 1_000..2_000 {
        let input = if segment_id % 2 == 0 {
            Err(AdapterError::new("voice sidecar recognition failed")
                .with_stage(RuntimeStage::SpeechRecognizer))
        } else {
            Ok(VoiceInputEvent::Recognition(
                conversation_model_adapters::RecognitionEvent::Hypothesis(
                    conversation_model_adapters::RecognitionHypothesis::partial(
                        segment_id,
                        format!("saturated-{segment_id}"),
                    ),
                ),
            ))
        };
        match harness.input.try_send(input) {
            Ok(()) => tokio::task::yield_now().await,
            Err(mpsc::error::TrySendError::Full(_)) => {
                saw_backpressure = true;
                break;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                panic!("voice input closed before saturation")
            }
        }
    }

    assert!(
        saw_backpressure,
        "stalled event delivery did not backpressure reliable producers"
    );
    drop(events);
    timeout(
        Duration::from_secs(1),
        harness.factory.wait_for_completion(),
    )
    .await
    .expect("saturated session did not clean up");
}

#[tokio::test]
async fn input_side_acceptance_is_rejected_without_publication() {
    let harness = VoiceSessionHarness::new();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    harness
        .send(VoiceInputEvent::Playback(PlaybackReceipt::new(
            GenerationId::new(1),
            PlaybackState::Accepted,
        )))
        .await;
    let observed = drain_until_session_terminal(&mut events).await;

    assert!(!observed.iter().any(|event| matches!(
        event,
        VoiceSessionEvent::Playback {
            state: PlaybackState::Accepted,
            ..
        }
    )));
    assert!(observed.iter().any(|event| matches!(
        event,
        VoiceSessionEvent::SessionFailed {
            error,
            recovery: RecoveryDisposition::NewSession,
            ..
        } if error.stage() == RuntimeStage::VoiceSidecar
    )));
}

#[tokio::test(start_paused = true)]
async fn matching_playback_lifecycle_is_reliable_under_saturated_output() {
    let harness = VoiceSessionHarness::with_playback();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);

    for segment_id in 1..=96 {
        harness
            .partial(segment_id, &format!("saturated-{segment_id}"))
            .await;
    }
    harness.engine_final(100, "final question").await;
    harness.speech_ended(0).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    harness.wait_for_request_count(1).await;
    harness.wait_for_frame_count(1).await;
    for _ in 0..96 {
        harness
            .send(VoiceInputEvent::Playback(PlaybackReceipt::new(
                GenerationId::new(1),
                PlaybackState::Rendered,
            )))
            .await;
    }
    harness.release_playback_acceptance();

    let observed = drain_until_turn_terminal(&mut events).await;
    let accepted = observed
        .iter()
        .position(|event| {
            matches!(
                event,
                VoiceSessionEvent::Playback {
                    generation_id,
                    state: PlaybackState::Accepted,
                    ..
                } if *generation_id == GenerationId::new(1)
            )
        })
        .expect("matching runtime acceptance was not delivered");
    let rendered = observed
        .iter()
        .position(|event| {
            matches!(
                event,
                VoiceSessionEvent::Playback {
                    generation_id,
                    state: PlaybackState::Rendered,
                    ..
                } if *generation_id == GenerationId::new(1)
            )
        })
        .expect("matching rendered acknowledgement was not delivered");
    let completed = observed
        .iter()
        .position(|event| {
            matches!(
                event,
                VoiceSessionEvent::Turn {
                    generation_id,
                    event: RuntimeEvent::TurnCompleted { .. },
                    ..
                } if *generation_id == GenerationId::new(1)
            )
        })
        .expect("matching turn completion was not delivered");

    assert!(accepted < rendered);
    assert!(rendered < completed);
    assert_eq!(
        observed
            .iter()
            .filter(|event| matches!(
                event,
                VoiceSessionEvent::Playback {
                    generation_id,
                    state: PlaybackState::Accepted | PlaybackState::Rendered,
                    ..
                } if *generation_id == GenerationId::new(1)
            ))
            .count(),
        2
    );
    harness.shutdown(&mut events).await;
}

#[tokio::test(start_paused = true)]
async fn flushed_receipt_for_the_accepted_generation_is_published_and_keeps_the_session_alive() {
    let directory = tempfile::tempdir().unwrap();
    let key_env = "RUNTIME_FLUSHED_PLAYBACK_VOICE_TEST_KEY";
    std::env::set_var(
        key_env,
        "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
    );
    let settings = RecordingSettings::new(directory.path(), key_env).unwrap();
    let recorder = Arc::new(tokio::sync::Mutex::new(
        SessionRecorder::start_timed(&settings, SESSION_ID).unwrap(),
    ));
    let generation_id = GenerationId::new(1);
    let harness = VoiceSessionHarness::with_gated_playback(2, Some(recorder));
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);
    harness.hold_first_frame().await;
    harness.release_playback_acceptance();
    let mut observed =
        recv_until_playback(&mut events, generation_id, PlaybackState::Accepted).await;
    harness.wait_for_frame_count(2).await;

    // The transport reports that it flushed the accepted generation, then finishes capture.
    harness
        .send(VoiceInputEvent::Playback(PlaybackReceipt::new(
            generation_id,
            PlaybackState::Flushed,
        )))
        .await;
    observed.extend(recv_until_playback(&mut events, generation_id, PlaybackState::Flushed).await);
    for metadata in capture_timing_metadata() {
        harness.send(metadata).await;
    }
    let (finish, completion) =
        CaptureFinish::new(CaptureFinishBoundary::new(SESSION_ID, 1, false, 0, 0, 1).unwrap());
    harness.send(VoiceInputEvent::CaptureFinish(finish)).await;
    timeout(Duration::from_secs(1), completion)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    // A rendered receipt after the flush is stale: the flushed generation never renders.
    harness
        .send(VoiceInputEvent::Playback(PlaybackReceipt::new(
            generation_id,
            PlaybackState::Rendered,
        )))
        .await;
    harness.release_playback_acceptance();
    observed.extend(drain_until_turn_terminal(&mut events).await);

    assert_eq!(
        count_playback(&observed, generation_id, PlaybackState::Flushed),
        1
    );
    assert_eq!(
        count_playback(&observed, generation_id, PlaybackState::Rendered),
        0
    );
    assert!(observed.iter().any(|event| matches!(
        event,
        VoiceSessionEvent::Turn {
            event: RuntimeEvent::TurnCompleted { .. },
            ..
        }
    )));
    assert!(!observed
        .iter()
        .any(|event| matches!(event, VoiceSessionEvent::SessionFailed { .. })));
    harness.shutdown(&mut events).await;
    std::env::remove_var(key_env);
}

#[tokio::test(start_paused = true)]
async fn flushed_receipt_for_another_generation_is_discarded_without_touching_the_lifecycle() {
    let generation_id = GenerationId::new(1);
    let harness = VoiceSessionHarness::with_gated_playback(2, None);
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);
    harness.hold_first_frame().await;
    harness.release_playback_acceptance();
    let mut observed =
        recv_until_playback(&mut events, generation_id, PlaybackState::Accepted).await;
    harness.wait_for_frame_count(2).await;

    // An unknown generation is discarded like a stale rendered receipt; the accepted
    // generation still renders afterwards, proving its lifecycle was untouched.
    harness
        .send(VoiceInputEvent::Playback(PlaybackReceipt::new(
            GenerationId::new(7),
            PlaybackState::Flushed,
        )))
        .await;
    harness
        .send(VoiceInputEvent::Playback(PlaybackReceipt::new(
            generation_id,
            PlaybackState::Rendered,
        )))
        .await;
    observed.extend(recv_until_playback(&mut events, generation_id, PlaybackState::Rendered).await);
    harness.release_playback_acceptance();
    observed.extend(drain_until_turn_terminal(&mut events).await);

    // With no lifecycle left, a late flush for the finished generation is stale as well.
    harness
        .send(VoiceInputEvent::Playback(PlaybackReceipt::new(
            generation_id,
            PlaybackState::Flushed,
        )))
        .await;
    harness.runtime.shutdown().await.unwrap();
    observed.extend(drain_until_session_terminal(&mut events).await);

    assert!(!observed.iter().any(|event| matches!(
        event,
        VoiceSessionEvent::Playback {
            state: PlaybackState::Flushed,
            ..
        }
    )));
    assert_eq!(
        count_playback(&observed, generation_id, PlaybackState::Rendered),
        1
    );
    assert!(!observed
        .iter()
        .any(|event| matches!(event, VoiceSessionEvent::SessionFailed { .. })));
    assert_eq!(
        observed.last(),
        Some(&VoiceSessionEvent::SessionEnded {
            session_id: SESSION_ID
        })
    );
}

/// A flush that arrives while the loop still awaits acceptance is published at once and ends
/// the lifecycle: the transport already discarded the written frames, so the runtime never
/// confirms acceptance for that generation and a retained rendered receipt is dropped rather
/// than reported. Holding the flush until acceptance would lose it whenever the failed enqueue
/// ends the turn first.
#[tokio::test(start_paused = true)]
async fn flushed_receipt_before_acceptance_is_published_and_ends_the_lifecycle() {
    let generation_id = GenerationId::new(1);
    let harness = VoiceSessionHarness::with_playback();
    let mut events = harness.start().await;
    assert_session_started(events.recv().await);
    harness.hold_first_frame().await;

    harness
        .send(VoiceInputEvent::Playback(PlaybackReceipt::new(
            generation_id,
            PlaybackState::Rendered,
        )))
        .await;
    harness
        .send(VoiceInputEvent::Playback(PlaybackReceipt::new(
            generation_id,
            PlaybackState::Flushed,
        )))
        .await;
    let mut observed =
        recv_until_playback(&mut events, generation_id, PlaybackState::Flushed).await;
    harness.release_playback_acceptance();
    observed.extend(drain_until_turn_terminal(&mut events).await);

    assert_eq!(
        count_playback(&observed, generation_id, PlaybackState::Flushed),
        1
    );
    assert_eq!(
        count_playback(&observed, generation_id, PlaybackState::Accepted),
        0
    );
    assert_eq!(
        count_playback(&observed, generation_id, PlaybackState::Rendered),
        0
    );
    assert!(observed.iter().any(|event| matches!(
        event,
        VoiceSessionEvent::Turn {
            event: RuntimeEvent::TurnCompleted { .. },
            ..
        }
    )));
    assert!(!observed
        .iter()
        .any(|event| matches!(event, VoiceSessionEvent::SessionFailed { .. })));
    harness.shutdown(&mut events).await;
}

enum LanguageOutcome {
    Text(&'static str),
    Failure(&'static str),
    /// Never answers, so the turn stays responding until it is interrupted.
    Hang,
}

struct PerTurnSpeech;

impl StreamingSpeechSynthesizer for PerTurnSpeech {
    fn stream(
        &self,
        request: StreamingSpeechRequest,
        _cancellation: CancellationToken,
    ) -> mpsc::Receiver<Result<AudioFrame, AdapterError>> {
        let frame = AudioFrame::new(
            request.turn_id(),
            request.generation_id(),
            request.utterance_id(),
            0,
            PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap(),
            vec![0; 960],
        )
        .unwrap();
        let (sender, receiver) = mpsc::channel(1);
        sender
            .try_send(Ok(frame))
            .expect("per-turn speech result receiver remains open");
        receiver
    }
}

struct MultiTurnLanguage {
    outcomes: Mutex<VecDeque<LanguageOutcome>>,
    requests: Mutex<Vec<GenerationLanguageRequest>>,
}

impl MultiTurnLanguage {
    fn new(outcomes: impl IntoIterator<Item = LanguageOutcome>) -> Self {
        Self {
            outcomes: Mutex::new(outcomes.into_iter().collect()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<GenerationLanguageRequest> {
        self.requests
            .lock()
            .expect("multi-turn language requests lock poisoned")
            .clone()
    }
}

impl GenerationLanguageModel for MultiTurnLanguage {
    fn stream(
        &self,
        request: GenerationLanguageRequest,
        cancellation: CancellationToken,
    ) -> mpsc::Receiver<Result<GenerationTextDelta, AdapterError>> {
        self.requests
            .lock()
            .expect("multi-turn language requests lock poisoned")
            .push(request.clone());
        let outcome = self
            .outcomes
            .lock()
            .expect("multi-turn language outcomes lock poisoned")
            .pop_front()
            .expect("multi-turn language outcome missing");
        let (sender, receiver) = mpsc::channel(1);
        let result = match outcome {
            LanguageOutcome::Hang => {
                // Holds the stream open until the turn is cancelled, as a real model would.
                tokio::spawn(async move {
                    cancellation.cancelled().await;
                    drop(sender);
                });
                return receiver;
            }
            LanguageOutcome::Text(text) => Ok(GenerationTextDelta::new(
                request.turn_id(),
                request.generation_id(),
                text,
            )),
            LanguageOutcome::Failure(message) => Err(AdapterError::new(message)),
        };
        sender
            .try_send(result)
            .expect("multi-turn language result receiver remains open");
        receiver
    }
}

struct VoiceSessionHarness {
    runtime: VoiceSessionRuntime,
    factory: Arc<TestVoiceIoFactory>,
    input: mpsc::Sender<Result<VoiceInputEvent, AdapterError>>,
    language: Arc<MockGenerationLanguageModel>,
    playback_gate: Option<Arc<GatedAcceptOutput>>,
    _memory_directory: Option<TempDir>,
}

impl VoiceSessionHarness {
    fn new() -> Self {
        Self::with_output(Arc::new(MockContinuousAudioOutput::new()))
    }

    fn with_output(output: Arc<MockContinuousAudioOutput>) -> Self {
        let (input, input_receiver) = mpsc::channel(32);
        let factory = Arc::new(TestVoiceIoFactory::new(input_receiver, output));
        let language = Arc::new(MockGenerationLanguageModel::new(["Fixture response."]));
        let speech = Arc::new(PerTurnSpeech);
        let runtime = VoiceSessionRuntime::new(
            conversation_context(),
            VoiceSessionAdapters::new(factory.clone(), language.clone(), speech),
        );
        Self {
            runtime,
            factory,
            input,
            language,
            playback_gate: None,
            _memory_directory: None,
        }
    }

    fn with_context(
        context: ConversationContext,
        language: Arc<MockGenerationLanguageModel>,
    ) -> Self {
        Self::with_context_for_turn(context, language, TurnId::new(2))
    }

    fn with_context_for_turn(
        context: ConversationContext,
        language: Arc<MockGenerationLanguageModel>,
        turn_id: TurnId,
    ) -> Self {
        let (input, input_receiver) = mpsc::channel(32);
        let output = Arc::new(MockContinuousAudioOutput::new());
        let factory = Arc::new(TestVoiceIoFactory::new(input_receiver, output));
        let frame = AudioFrame::new(
            turn_id,
            GenerationId::new(turn_id.get()),
            UtteranceId::new(1),
            0,
            PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap(),
            vec![0; 960],
        )
        .unwrap();
        let speech = Arc::new(MockStreamingSpeechSynthesizer::new([frame]));
        let runtime = VoiceSessionRuntime::new(
            context,
            VoiceSessionAdapters::new(factory.clone(), language.clone(), speech),
        );
        Self {
            runtime,
            factory,
            input,
            language,
            playback_gate: None,
            _memory_directory: None,
        }
    }

    fn with_memory() -> Self {
        let memory_directory = tempfile::tempdir().unwrap();
        let store =
            SqliteMemoryStore::initialize(memory_directory.path().join("memory.sqlite3")).unwrap();
        let created_at = UnixTimestampMillis::new(1_000).unwrap();
        store
            .create(
                MemoryDraft::new(
                    MemoryKind::Semantic,
                    "Local project context",
                    MemoryProvenance::new(
                        MemoryProvenanceKind::UserProvided,
                        "settings",
                        created_at,
                        "local-user",
                        None,
                    )
                    .unwrap(),
                    MemoryConfidence::new(900).unwrap(),
                    created_at,
                    MemoryRetention::UntilDeleted,
                )
                .unwrap(),
            )
            .unwrap();
        let provider = Arc::new(SqliteMemoryContextProvider::new(
            store,
            Arc::new(FixedMemoryClock(UnixTimestampMillis::new(2_000).unwrap())),
        ));
        let (input, input_receiver) = mpsc::channel(32);
        let output = Arc::new(MockContinuousAudioOutput::new());
        let factory = Arc::new(TestVoiceIoFactory::new(input_receiver, output));
        let language = Arc::new(MockGenerationLanguageModel::new(Vec::<String>::new()));
        let speech = Arc::new(MockStreamingSpeechSynthesizer::new([]));
        let context = conversation_context()
            .with_memory_provider(provider, ExecutionLocation::Local)
            .unwrap();
        let adapters = VoiceSessionAdapters::new(factory.clone(), language.clone(), speech);
        Self {
            runtime: VoiceSessionRuntime::new(context, adapters),
            factory,
            input,
            language,
            playback_gate: None,
            _memory_directory: Some(memory_directory),
        }
    }

    fn with_playback() -> Self {
        Self::with_gated_playback(1, None)
    }

    /// Every synthesized frame waits on the playback gate, so releasing one frame while a
    /// later frame is still held keeps the turn responding after acceptance.
    fn with_gated_playback(
        frame_count: u64,
        recorder: Option<Arc<tokio::sync::Mutex<SessionRecorder>>>,
    ) -> Self {
        let turn_id = TurnId::new(1);
        let generation_id = GenerationId::new(1);
        let format = PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap();
        let frames = (0..frame_count).map(|sequence| {
            AudioFrame::new(
                turn_id,
                generation_id,
                UtteranceId::new(1),
                sequence,
                format,
                vec![0; 960],
            )
            .unwrap()
        });
        let (input, input_receiver) = mpsc::channel(32);
        let playback_gate = Arc::new(GatedAcceptOutput::new());
        let factory = Arc::new(TestVoiceIoFactory::new(
            input_receiver,
            playback_gate.clone(),
        ));
        let language = Arc::new(MockGenerationLanguageModel::new(["Fixture response."]));
        let speech = Arc::new(MockStreamingSpeechSynthesizer::new(frames));
        let mut adapters = VoiceSessionAdapters::new(factory.clone(), language.clone(), speech);
        if let Some(recorder) = recorder {
            adapters = adapters.with_recorder(recorder);
        }
        let runtime = VoiceSessionRuntime::new(conversation_context(), adapters);
        Self {
            runtime,
            factory,
            input,
            language,
            playback_gate: Some(playback_gate),
            _memory_directory: None,
        }
    }

    async fn start(&self) -> VoiceSessionEventStream {
        let events = self.runtime.start(policy()).await.unwrap();
        timeout(Duration::from_secs(1), self.factory.wait_for_input_start())
            .await
            .expect("voice input did not start");
        events
    }

    async fn partial(&self, segment_id: u64, text: &str) {
        self.send(VoiceInputEvent::Recognition(
            conversation_model_adapters::RecognitionEvent::Hypothesis(
                conversation_model_adapters::RecognitionHypothesis::partial(segment_id, text),
            ),
        ))
        .await;
    }

    async fn engine_final(&self, segment_id: u64, text: &str) {
        self.send(VoiceInputEvent::Recognition(
            conversation_model_adapters::RecognitionEvent::Hypothesis(
                conversation_model_adapters::RecognitionHypothesis::engine_final(segment_id, text),
            ),
        ))
        .await;
    }

    async fn speech_started(&self, at_ms: u64) {
        self.send(VoiceInputEvent::Activity(VoiceActivity::SpeechStarted {
            at_ms,
        }))
        .await;
    }

    async fn speech_ended(&self, at_ms: u64) {
        self.send(VoiceInputEvent::Activity(VoiceActivity::SpeechEnded {
            at_ms,
        }))
        .await;
    }

    async fn discontinuity(&self, at_ms: u64) {
        self.send(VoiceInputEvent::Capture(CaptureEvent::Discontinuity {
            at_ms,
        }))
        .await;
    }

    async fn send(&self, event: VoiceInputEvent) {
        self.input.send(Ok(event)).await.unwrap();
        tokio::task::yield_now().await;
    }

    async fn wait_for_request_count(&self, expected: usize) {
        for _ in 0..128 {
            if self.language.requests().len() >= expected {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("language request {expected} did not start");
    }

    async fn wait_for_frame_count(&self, expected: usize) {
        let playback_gate = self
            .playback_gate
            .as_ref()
            .expect("playback harness has a gated output");
        for _ in 0..128 {
            if playback_gate.frames().len() >= expected {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("audio frame {expected} was not enqueued");
    }

    fn release_playback_acceptance(&self) {
        self.playback_gate
            .as_ref()
            .expect("playback harness has a gated output")
            .release();
    }

    /// Finalizes one utterance and waits until its first synthesized frame is held at the
    /// playback gate, so the loop awaits acceptance for generation 1.
    async fn hold_first_frame(&self) {
        self.engine_final(1, "final question").await;
        self.speech_ended(0).await;
        tokio::time::advance(Duration::from_millis(600)).await;
        self.wait_for_request_count(1).await;
        self.wait_for_frame_count(1).await;
    }

    async fn shutdown(&self, events: &mut VoiceSessionEventStream) {
        self.runtime.shutdown().await.unwrap();
        let terminal = timeout(Duration::from_secs(1), async {
            while let Some(event) = events.recv().await {
                if event.is_session_terminal() {
                    return event;
                }
            }
            panic!("voice session ended without a terminal event");
        })
        .await
        .expect("voice session did not shut down");
        assert_eq!(
            terminal,
            VoiceSessionEvent::SessionEnded {
                session_id: SESSION_ID
            }
        );
        assert!(self.factory.completion_finished.load(Ordering::Acquire));
    }
}

struct TestVoiceIoFactory {
    input: Arc<TestVoiceInput>,
    output: Arc<dyn ContinuousAudioOutput>,
    capture: Arc<TestVoiceCaptureControl>,
    start_count: AtomicUsize,
    input_started: Arc<AtomicBool>,
    completion_finished: Arc<AtomicBool>,
}

struct DelayedVoiceIoFactory {
    input: Arc<DelayedVoiceInput>,
}

impl VoiceIoFactory for DelayedVoiceIoFactory {
    fn start<'a>(
        &'a self,
        _session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, VoiceIoSession> {
        Box::pin(async move {
            Ok(VoiceIoSession {
                input: self.input.clone(),
                capture: Arc::new(MockVoiceCaptureControl::new()),
                output: Arc::new(MockContinuousAudioOutput::new()),
                completion: tokio::spawn(async move {
                    cancellation.cancelled().await;
                    Ok(())
                }),
            })
        })
    }
}

struct DelayedVoiceInput {
    starting: AtomicBool,
    starting_notify: Notify,
    release: Notify,
    sender: Mutex<Option<mpsc::Sender<Result<VoiceInputEvent, AdapterError>>>>,
}

impl DelayedVoiceInput {
    fn new() -> Self {
        Self {
            starting: AtomicBool::new(false),
            starting_notify: Notify::new(),
            release: Notify::new(),
            sender: Mutex::new(None),
        }
    }

    async fn wait_until_starting(&self) {
        while !self.starting.load(Ordering::Acquire) {
            self.starting_notify.notified().await;
        }
    }

    fn release(&self) {
        self.release.notify_one();
    }
}

impl VoiceInput for DelayedVoiceInput {
    fn start<'a>(
        &'a self,
        _session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>> {
        Box::pin(async move {
            self.starting.store(true, Ordering::Release);
            self.starting_notify.notify_waiters();
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    return Err(AdapterError::new("voice input cancelled"));
                }
                _ = self.release.notified() => {}
            }
            let (sender, receiver) = mpsc::channel(1);
            *self
                .sender
                .lock()
                .expect("delayed input sender lock poisoned") = Some(sender);
            Ok(receiver)
        })
    }
}

impl TestVoiceIoFactory {
    fn new(
        input: mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>,
        output: Arc<dyn ContinuousAudioOutput>,
    ) -> Self {
        let input_started = Arc::new(AtomicBool::new(false));
        Self {
            input: Arc::new(TestVoiceInput {
                receiver: Mutex::new(Some(input)),
                started: Arc::clone(&input_started),
                started_notify: Notify::new(),
            }),
            output,
            capture: Arc::new(TestVoiceCaptureControl::new()),
            start_count: AtomicUsize::new(0),
            input_started,
            completion_finished: Arc::new(AtomicBool::new(false)),
        }
    }

    fn start_count(&self) -> usize {
        self.start_count.load(Ordering::Acquire)
    }

    fn capture(&self) -> Arc<TestVoiceCaptureControl> {
        self.capture.clone()
    }

    async fn wait_for_input_start(&self) {
        while !self.input_started.load(Ordering::Acquire) {
            self.input.started_notify.notified().await;
        }
    }

    async fn wait_for_completion(&self) {
        while !self.completion_finished.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
    }
}

impl VoiceIoFactory for TestVoiceIoFactory {
    fn start<'a>(
        &'a self,
        _session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, VoiceIoSession> {
        Box::pin(async move {
            self.start_count.fetch_add(1, Ordering::AcqRel);
            let completion_finished = Arc::clone(&self.completion_finished);
            Ok(VoiceIoSession {
                input: self.input.clone(),
                capture: self.capture.clone(),
                output: self.output.clone(),
                completion: tokio::spawn(async move {
                    cancellation.cancelled().await;
                    completion_finished.store(true, Ordering::Release);
                    Ok(())
                }),
            })
        })
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum TestCaptureState {
    Active,
    Paused,
}

struct TestVoiceCaptureControl {
    state: Mutex<TestCaptureState>,
    pause_calls: AtomicUsize,
    resume_calls: AtomicUsize,
    pause_started: Notify,
    resume_started: Notify,
    pause_release: Notify,
    resume_release: Notify,
    gate_pause: AtomicBool,
    gate_resume: AtomicBool,
}

impl TestVoiceCaptureControl {
    fn new() -> Self {
        Self {
            state: Mutex::new(TestCaptureState::Active),
            pause_calls: AtomicUsize::new(0),
            resume_calls: AtomicUsize::new(0),
            pause_started: Notify::new(),
            resume_started: Notify::new(),
            pause_release: Notify::new(),
            resume_release: Notify::new(),
            gate_pause: AtomicBool::new(false),
            gate_resume: AtomicBool::new(false),
        }
    }

    async fn wait_for_pause_calls(&self, expected: usize) {
        while self.pause_calls.load(Ordering::Acquire) < expected {
            self.pause_started.notified().await;
        }
    }

    async fn wait_for_resume_calls(&self, expected: usize) {
        while self.resume_calls.load(Ordering::Acquire) < expected {
            self.resume_started.notified().await;
        }
    }
}

impl VoiceCaptureControl for TestVoiceCaptureControl {
    fn pause<'a>(
        &'a self,
        _session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, ()> {
        Box::pin(async move {
            self.pause_calls.fetch_add(1, Ordering::AcqRel);
            self.pause_started.notify_waiters();
            if self.gate_pause.load(Ordering::Acquire) {
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => {
                        return Err(AdapterError::new("capture pause cancelled"));
                    }
                    _ = self.pause_release.notified() => {}
                }
            }
            let mut state = self.state.lock().expect("capture state lock poisoned");
            if *state != TestCaptureState::Active {
                return Err(AdapterError::new("capture is not active"));
            }
            *state = TestCaptureState::Paused;
            Ok(())
        })
    }

    fn resume<'a>(
        &'a self,
        _session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, ()> {
        Box::pin(async move {
            self.resume_calls.fetch_add(1, Ordering::AcqRel);
            self.resume_started.notify_waiters();
            if self.gate_resume.load(Ordering::Acquire) {
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => {
                        return Err(AdapterError::new("capture resume cancelled"));
                    }
                    _ = self.resume_release.notified() => {}
                }
            }
            let mut state = self.state.lock().expect("capture state lock poisoned");
            if *state != TestCaptureState::Paused {
                return Err(AdapterError::new("capture is not paused"));
            }
            *state = TestCaptureState::Active;
            Ok(())
        })
    }
}

struct GatedAcceptOutput {
    frames: Mutex<Vec<AudioFrame>>,
    release: Notify,
}

impl GatedAcceptOutput {
    fn new() -> Self {
        Self {
            frames: Mutex::new(Vec::new()),
            release: Notify::new(),
        }
    }

    fn frames(&self) -> Vec<AudioFrame> {
        self.frames.lock().expect("frame lock poisoned").clone()
    }

    fn release(&self) {
        self.release.notify_one();
    }
}

impl ContinuousAudioOutput for GatedAcceptOutput {
    fn enqueue<'a>(
        &'a self,
        frame: AudioFrame,
        cancellation: CancellationToken,
    ) -> AdapterFuture<'a, PlaybackReceipt> {
        Box::pin(async move {
            let generation_id = frame.generation_id();
            self.frames.lock().expect("frame lock poisoned").push(frame);
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    Err(AdapterError::new("media enqueue cancelled"))
                }
                _ = self.release.notified() => {
                    Ok(PlaybackReceipt::new(generation_id, PlaybackState::Accepted))
                }
            }
        })
    }

    fn flush<'a>(
        &'a self,
        _session_id: SessionId,
        generation_id: GenerationId,
    ) -> AdapterFuture<'a, PlaybackReceipt> {
        Box::pin(async move { Ok(PlaybackReceipt::new(generation_id, PlaybackState::Flushed)) })
    }
}

struct TestVoiceInput {
    receiver: Mutex<Option<mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>>>,
    started: Arc<AtomicBool>,
    started_notify: Notify,
}

impl VoiceInput for TestVoiceInput {
    fn start<'a>(
        &'a self,
        _session_id: SessionId,
        _cancellation: CancellationToken,
    ) -> AdapterFuture<'a, mpsc::Receiver<Result<VoiceInputEvent, AdapterError>>> {
        Box::pin(async move {
            self.started.store(true, Ordering::Release);
            self.started_notify.notify_waiters();
            self.receiver
                .lock()
                .expect("voice input receiver lock poisoned")
                .take()
                .ok_or_else(|| AdapterError::new("voice input already started"))
        })
    }
}

fn policy() -> VoiceSessionPolicy {
    policy_for(SESSION_ID)
}

fn policy_for(session_id: SessionId) -> VoiceSessionPolicy {
    VoiceSessionPolicy::new(
        session_id,
        PrivacyMode::LocalOnly,
        200,
        600,
        [
            component(ComponentKind::SpeechRecognition, "local-recognition"),
            component(ComponentKind::LanguageModel, "local-language"),
            component(ComponentKind::SpeechSynthesis, "local-speech"),
            component(ComponentKind::AudioIo, "local-audio"),
        ],
    )
    .unwrap()
}

fn conversation_context() -> ConversationContext {
    ConversationContext::new(ConversationQualityController::new(
        PersonaProfile::default(),
        ResponseControls::default(),
        conversation_protocol::ConversationMode::DirectAnswer,
    ))
}

fn component(kind: ComponentKind, provider: &str) -> ComponentDescriptor {
    ComponentDescriptor::new(kind, provider, ExecutionLocation::Local)
}

fn assert_session_started(event: Option<VoiceSessionEvent>) {
    assert!(matches!(
        event,
        Some(VoiceSessionEvent::SessionStarted {
            session_id: SESSION_ID,
            ..
        })
    ));
}

fn assert_partial(event: Option<VoiceSessionEvent>, segment_id: u64, expected: &str) {
    assert_eq!(
        event,
        Some(VoiceSessionEvent::TranscriptPartial {
            session_id: SESSION_ID,
            segment_id,
            text: expected.to_owned(),
        })
    );
}

fn assert_voice_activity(event: Option<VoiceSessionEvent>, expected: VoiceActivity) {
    assert_eq!(
        event,
        Some(VoiceSessionEvent::VoiceActivity {
            session_id: SESSION_ID,
            activity: expected,
        })
    );
}

fn assert_speech_end_timing(event: Option<VoiceSessionEvent>) {
    assert!(matches!(
        event,
        Some(VoiceSessionEvent::Timing {
            session_id: SESSION_ID,
            milestone: VoiceTimingMilestone::SpeechEnd,
            ..
        })
    ));
}

fn assert_final_and_completed(observed: &[VoiceSessionEvent], turn_id: TurnId, text: &str) {
    assert_eq!(
        observed
            .iter()
            .filter(|event| matches!(event, VoiceSessionEvent::TranscriptFinal { .. }))
            .count(),
        1
    );
    assert!(observed.iter().any(|event| matches!(
        event,
        VoiceSessionEvent::TranscriptFinal {
            session_id: SESSION_ID,
            turn_id: Some(observed_turn_id),
            text: observed_text,
            ..
        } if *observed_turn_id == turn_id && observed_text == text
    )));
    assert!(observed.contains(&VoiceSessionEvent::Turn {
        session_id: SESSION_ID,
        generation_id: GenerationId::new(turn_id.get()),
        event: RuntimeEvent::TurnStarted { turn_id },
    }));
    assert_eq!(
        observed
            .iter()
            .filter(|event| matches!(
                event,
                VoiceSessionEvent::Turn {
                    event: RuntimeEvent::TurnCompleted {
                        turn_id: completed,
                    },
                    ..
                } if *completed == turn_id
            ))
            .count(),
        1
    );
    assert!(!observed.iter().any(|event| matches!(
        event,
        VoiceSessionEvent::SessionFailed {
            recovery: RecoveryDisposition::NewSession,
            ..
        }
    )));
}

async fn drain_until_turn_terminal(events: &mut VoiceSessionEventStream) -> Vec<VoiceSessionEvent> {
    timeout(Duration::from_secs(1), async {
        let mut observed = Vec::new();
        while let Some(event) = events.recv().await {
            let is_terminal = matches!(
                event,
                VoiceSessionEvent::Turn {
                    event: RuntimeEvent::TurnCompleted { .. }
                        | RuntimeEvent::TurnCancelled { .. }
                        | RuntimeEvent::TurnFailed { .. },
                    ..
                }
            );
            observed.push(event);
            if is_terminal {
                return observed;
            }
        }
        panic!("voice session ended before the turn terminal");
    })
    .await
    .expect("turn terminal timed out")
}

/// Collects events until the named playback event arrives, failing if the session ends first.
async fn recv_until_playback(
    events: &mut VoiceSessionEventStream,
    generation_id: GenerationId,
    state: PlaybackState,
) -> Vec<VoiceSessionEvent> {
    timeout(Duration::from_secs(1), async {
        let mut observed = Vec::new();
        while let Some(event) = events.recv().await {
            let terminal = event.is_session_terminal();
            let matched = matches!(
                event,
                VoiceSessionEvent::Playback {
                    generation_id: observed_generation,
                    state: observed_state,
                    ..
                } if observed_generation == generation_id && observed_state == state
            );
            observed.push(event);
            if matched {
                return observed;
            }
            assert!(
                !terminal,
                "session terminated before playback {state:?}: {observed:?}"
            );
        }
        panic!("voice session ended before playback {state:?}");
    })
    .await
    .expect("playback event timed out")
}

fn count_playback(
    observed: &[VoiceSessionEvent],
    generation_id: GenerationId,
    state: PlaybackState,
) -> usize {
    observed
        .iter()
        .filter(|event| {
            matches!(
                event,
                VoiceSessionEvent::Playback {
                    generation_id: observed_generation,
                    state: observed_state,
                    ..
                } if *observed_generation == generation_id && *observed_state == state
            )
        })
        .count()
}

fn capture_timing_metadata() -> [VoiceInputEvent; 2] {
    [
        VoiceInputEvent::CaptureMetadata(CaptureMetadata::Epoch(CaptureEpoch {
            bridge_session_id: "bridge-independent".into(),
            clock_domain_id: "source-process".into(),
            capture_epoch: 1,
        })),
        VoiceInputEvent::CaptureMetadata(CaptureMetadata::ClockPair(CaptureClockPair {
            clock_domain_id: "source-process".into(),
            wall_epoch: 1,
            sequence: 1,
            host_before_ns: 1_000_000_000,
            local_unix_ns: 2_000_000_000,
            host_after_ns: 1_000_000_000,
            wall_resolution_ns: 1,
            external_utc_accuracy_ns: None,
        })),
    ]
}

async fn drain_text_turn(events: TextTurnEventStream) -> Vec<RuntimeEvent> {
    let mut events = events;
    let mut observed = Vec::new();
    while let Some(event) = events.recv().await {
        observed.push(event);
    }
    assert!(observed
        .iter()
        .any(|event| matches!(event, RuntimeEvent::TurnCompleted { .. })));
    observed
}

async fn drain_until_session_terminal(
    events: &mut VoiceSessionEventStream,
) -> Vec<VoiceSessionEvent> {
    timeout(Duration::from_secs(1), async {
        let mut observed = Vec::new();
        while let Some(event) = events.recv().await {
            let terminal = event.is_session_terminal();
            observed.push(event);
            if terminal {
                return observed;
            }
        }
        panic!("voice session ended before the session terminal");
    })
    .await
    .expect("session terminal timed out")
}

fn identity_runtime(
    fixture: &support::speaker_fakes::StageFixture,
    language: Arc<dyn GenerationLanguageModel>,
) -> (
    VoiceSessionRuntime,
    Arc<TestVoiceIoFactory>,
    mpsc::Sender<Result<VoiceInputEvent, AdapterError>>,
) {
    let (input, input_receiver) = mpsc::channel(32);
    let output = Arc::new(MockContinuousAudioOutput::new());
    let factory = Arc::new(TestVoiceIoFactory::new(input_receiver, output));
    let stage = Arc::new(fixture.stage(Duration::from_secs(2)));
    let runtime = VoiceSessionRuntime::new(
        conversation_context(),
        VoiceSessionAdapters::new(factory.clone(), language, Arc::new(PerTurnSpeech))
            .with_speaker_identity(stage),
    );
    (runtime, factory, input)
}

async fn say(
    input: &mpsc::Sender<Result<VoiceInputEvent, AdapterError>>,
    segment_id: u64,
    text: &str,
    at_ms: u64,
) {
    input
        .send(Ok(VoiceInputEvent::Activity(
            VoiceActivity::SpeechStarted { at_ms },
        )))
        .await
        .unwrap();
    input
        .send(Ok(VoiceInputEvent::Recognition(
            conversation_model_adapters::RecognitionEvent::Hypothesis(
                conversation_model_adapters::RecognitionHypothesis::engine_final(segment_id, text),
            ),
        )))
        .await
        .unwrap();
    input
        .send(Ok(VoiceInputEvent::Activity(VoiceActivity::SpeechEnded {
            at_ms,
        })))
        .await
        .unwrap();
}

async fn next_matching(
    events: &mut VoiceSessionEventStream,
    predicate: impl Fn(&VoiceSessionEvent) -> bool,
) -> VoiceSessionEvent {
    timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("voice session ended early");
            if predicate(&event) {
                return event;
            }
        }
    })
    .await
    .expect("expected voice event never arrived")
}

fn refinements(
    fixture: &support::speaker_fakes::StageFixture,
    person: conversation_protocol::PersonId,
) -> usize {
    use conversation_memory::{PeopleStore, SignatureModel, SignatureRole};
    fixture
        .store
        .signatures(&fixture.key, &SignatureModel::new("ecapa", "1").unwrap())
        .unwrap()
        .iter()
        .filter(|signature| {
            signature.person() == person && signature.role() == SignatureRole::Refinement
        })
        .count()
}

#[tokio::test]
async fn voice_turns_publish_who_spoke() {
    let fixture = support::speaker_fakes::StageFixture::new();
    let chris = fixture.person("Chris", &support::speaker_fakes::CHRIS);
    let language = Arc::new(MultiTurnLanguage::new([LanguageOutcome::Text("hi")]));
    let (runtime, factory, input) = identity_runtime(&fixture, language);
    let mut events = runtime.start(policy()).await.unwrap();
    timeout(Duration::from_secs(1), factory.wait_for_input_start())
        .await
        .unwrap();
    fixture.audio.speak(1, 1.0, 2_000);

    say(&input, 1, "hello", 0).await;
    let identified = next_matching(&mut events, |event| {
        matches!(event, VoiceSessionEvent::SpeakerIdentified { .. })
            || matches!(
                event,
                VoiceSessionEvent::Turn {
                    event: RuntimeEvent::SpeakerIdentified { .. },
                    ..
                }
            )
    })
    .await;

    assert!(matches!(
        identified,
        VoiceSessionEvent::SpeakerIdentified { person, confirmed: true, .. } if person == Some(chris)
    ));
    next_matching(
        &mut events,
        |event| matches!(event, VoiceSessionEvent::Turn { event, .. } if event.is_terminal()),
    )
    .await;
    assert_eq!(refinements(&fixture, chris), 1);
}

#[tokio::test]
async fn a_turn_that_barged_in_is_marked_for_the_engine() {
    let fixture = support::speaker_fakes::StageFixture::new();
    let chris = fixture.person("Chris", &support::speaker_fakes::CHRIS);
    let language = Arc::new(MultiTurnLanguage::new([
        LanguageOutcome::Hang,
        LanguageOutcome::Text("sure"),
    ]));
    let (runtime, factory, input) = identity_runtime(&fixture, language);
    let mut events = runtime.start(policy()).await.unwrap();
    timeout(Duration::from_secs(1), factory.wait_for_input_start())
        .await
        .unwrap();
    fixture.audio.speak(1, 1.0, 2_000);
    fixture.audio.speak(2, 1.0, 2_000);

    say(&input, 1, "tell me a story", 0).await;
    let started = next_matching(&mut events, |event| {
        matches!(
            event,
            VoiceSessionEvent::Turn {
                event: RuntimeEvent::TranscriptFinal { .. },
                ..
            }
        )
    })
    .await;
    let VoiceSessionEvent::Turn {
        generation_id,
        event: RuntimeEvent::TranscriptFinal { turn_id, .. },
        ..
    } = started
    else {
        unreachable!()
    };
    next_matching(&mut events, |event| {
        matches!(event, VoiceSessionEvent::SpeakerIdentified { .. })
    })
    .await;
    runtime.barge_in(turn_id, generation_id).await.unwrap();
    next_matching(&mut events, |event| {
        matches!(
            event,
            VoiceSessionEvent::Turn {
                event: RuntimeEvent::TurnCancelled { .. },
                ..
            }
        )
    })
    .await;

    say(&input, 2, "wait, stop", 2_000).await;
    next_matching(&mut events, |event| {
        matches!(
            event,
            VoiceSessionEvent::Turn {
                event: RuntimeEvent::TurnCompleted { .. },
                ..
            }
        )
    })
    .await;

    // The first turn refined Chris's voice; the barge-in turn did not.
    assert_eq!(refinements(&fixture, chris), 1);
}

#[tokio::test]
async fn sessions_without_identity_are_unchanged() {
    let fixture = support::speaker_fakes::StageFixture::new();
    let (input, input_receiver) = mpsc::channel(32);
    let output = Arc::new(MockContinuousAudioOutput::new());
    let factory = Arc::new(TestVoiceIoFactory::new(input_receiver, output));
    let runtime = VoiceSessionRuntime::new(
        conversation_context(),
        VoiceSessionAdapters::new(
            factory.clone(),
            Arc::new(MultiTurnLanguage::new([LanguageOutcome::Text("hi")])),
            Arc::new(PerTurnSpeech),
        ),
    );
    let mut events = runtime.start(policy()).await.unwrap();
    timeout(Duration::from_secs(1), factory.wait_for_input_start())
        .await
        .unwrap();
    fixture.audio.speak(1, 1.0, 2_000);

    say(&input, 1, "hello", 0).await;
    let mut observed = Vec::new();
    timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.unwrap();
            let terminal =
                matches!(&event, VoiceSessionEvent::Turn { event, .. } if event.is_terminal());
            observed.push(event);
            if terminal {
                break;
            }
        }
    })
    .await
    .unwrap();

    assert!(!observed.iter().any(|event| matches!(
        event,
        VoiceSessionEvent::SpeakerIdentified { .. } | VoiceSessionEvent::IdentityLate { .. }
    )));
}

#[tokio::test]
async fn an_identity_store_failure_refuses_the_session() {
    let fixture = support::speaker_fakes::StageFixture::new();
    let stage = Arc::new(conversation_runtime::SpeakerIdentityStage::new(
        fixture.store.clone(),
        Arc::new(conversation_memory::SignatureKey::from_hex(&"22".repeat(32)).unwrap()),
        support::speaker_fakes::policy(),
        Duration::from_secs(1),
        fixture.audio.clone(),
        fixture.embedder.clone(),
        fixture.claims.clone(),
    ));
    // The store's voice signatures were stored with another key, so starting the engine
    // fails.
    fixture.person("Chris", &support::speaker_fakes::CHRIS);
    let (_input, input_receiver) = mpsc::channel(32);
    let output = Arc::new(MockContinuousAudioOutput::new());
    let factory = Arc::new(TestVoiceIoFactory::new(input_receiver, output));
    let runtime = VoiceSessionRuntime::new(
        conversation_context(),
        VoiceSessionAdapters::new(
            factory,
            Arc::new(MultiTurnLanguage::new([])),
            Arc::new(PerTurnSpeech),
        )
        .with_speaker_identity(stage),
    );

    let mut events = runtime.start(policy()).await.unwrap();
    let first = timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap();

    assert!(matches!(
        first,
        Some(VoiceSessionEvent::SessionFailed { .. })
    ));
}
