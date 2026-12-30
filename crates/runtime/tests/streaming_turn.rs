use std::sync::{Arc, Mutex};
use std::time::Duration;

use conversation_model_adapters::{
    AdapterError, AdapterFuture, AudioFrame, ContinuousAudioOutput, MockContinuousAudioOutput,
    MockGenerationLanguageModel, MockStreamingSpeechSynthesizer, PcmFormat, PcmSampleFormat,
    PlaybackReceipt, StreamingSpeechRequest, StreamingSpeechSynthesizer,
};
use conversation_protocol::{
    ConversationContextExchange, ConversationMode, GenerationId, PersonaProfile, PlaybackState,
    ResponseControls, RuntimeEvent, RuntimeStage, RuntimeTimingMilestone, SessionId, TurnId,
    UtteranceId, MAX_CONVERSATION_MESSAGE_BYTES,
};
use conversation_runtime::{
    ConversationContext, ConversationQualityController, ConversationTurnSource,
    StreamingTurnEventStream, StreamingTurnRuntime, UtteranceAssembler,
};
use tokio::sync::{mpsc, watch, Notify};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

fn context() -> ConversationContext {
    ConversationContext::new(ConversationQualityController::new(
        PersonaProfile::default(),
        ResponseControls::default(),
        ConversationMode::DirectAnswer,
    ))
}

fn context_for(turn_id: TurnId) -> ConversationContext {
    context().with_test_sequence_for_test(turn_id.get().saturating_sub(1))
}

#[test]
fn short_answer_is_one_utterance() {
    let mut assembler = UtteranceAssembler::default();

    assert!(assembler.push_delta("第一句。第二句。").is_empty());
    assert_eq!(assembler.finish().as_deref(), Some("第一句。第二句。"));
}

#[test]
fn long_answer_prefers_paragraph_boundaries_before_hard_limit() {
    let mut assembler = UtteranceAssembler::new(24, 48).unwrap();
    let emitted = assembler.push_delta("第一段足够长。\n\n第二段也足够长。\n\n第三段");

    assert_eq!(emitted, vec!["第一段足够长。\n\n"]);
    assert!(emitted[0].len() <= 48);
}

#[test]
fn hard_limit_splits_only_at_utf8_boundaries() {
    let mut assembler = UtteranceAssembler::new(6, 9).unwrap();

    assert_eq!(assembler.push_delta("你好世界"), vec!["你好世"]);
    assert_eq!(assembler.finish().as_deref(), Some("界"));
}

#[test]
fn safe_phrase_boundary_is_preferred_to_a_hard_split() {
    let mut assembler = UtteranceAssembler::new(8, 16).unwrap();

    assert_eq!(
        assembler.push_delta("alpha, beta gamma"),
        vec!["alpha, beta "]
    );
    assert_eq!(assembler.finish().as_deref(), Some("gamma"));
}

#[test]
fn by_sentence_each_sentence_is_ready_as_soon_as_it_ends() {
    let mut assembler = UtteranceAssembler::by_sentence();

    assert!(assembler
        .push_delta("You can apply in the HR portal.")
        .is_empty());
    assert_eq!(
        assembler.push_delta(" Approval takes three to five days. It"),
        vec![
            "You can apply in the HR portal. ",
            "Approval takes three to five days. "
        ]
    );
    assert_eq!(assembler.finish().as_deref(), Some("It"));

    let mut assembler = UtteranceAssembler::by_sentence();
    assert_eq!(
        assembler.push_delta("您可以在系统里提交申请。一般三天内会有结果？好"),
        vec!["您可以在系统里提交申请。", "一般三天内会有结果？"]
    );

    let mut assembler = UtteranceAssembler::by_sentence();
    assert_eq!(
        assembler.push_delta("هل قدمت الطلب عبر البوابة؟ نعم"),
        vec!["هل قدمت الطلب عبر البوابة؟ "]
    );
}

#[test]
fn by_sentence_a_very_short_sentence_joins_the_next() {
    let mut assembler = UtteranceAssembler::by_sentence();

    assert!(assembler.push_delta("Sure. ").is_empty());
    assert_eq!(
        assembler.push_delta("You can apply in the portal. "),
        vec!["Sure. You can apply in the portal. "]
    );
}

#[test]
fn by_sentence_a_point_inside_a_number_or_address_does_not_end_it() {
    let mut assembler = UtteranceAssembler::by_sentence();

    assert!(assembler
        .push_delta("The office at portal.example gives 2.5 days")
        .is_empty());
    assert!(assembler.push_delta(" for each month worked").is_empty());
}

#[test]
fn by_sentence_text_without_an_end_keeps_the_usual_limits() {
    let mut assembler = UtteranceAssembler::by_sentence();

    let emitted = assembler.push_delta(&"word ".repeat(100));
    assert_eq!(emitted.len(), 1);
    assert!(emitted[0].len() >= 384 && emitted[0].len() <= 1_024);
}

#[test]
fn default_assembler_uses_r3_limits() {
    let assembler = UtteranceAssembler::default();

    assert_eq!(assembler.soft_limit_bytes(), 384);
    assert_eq!(assembler.hard_limit_bytes(), 1_024);
}

#[tokio::test]
async fn streaming_turn_publishes_original_text_and_enqueues_ordered_frames() {
    let turn_id = TurnId::new(7);
    let generation_id = GenerationId::new(7);
    let utterance_id = UtteranceId::new(1);
    let format = PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap();
    let expected_frames = vec![
        frame(turn_id, generation_id, utterance_id, 0, format),
        frame(turn_id, generation_id, utterance_id, 1, format),
    ];
    let language = Arc::new(MockGenerationLanguageModel::new(["hello", " world"]));
    let speech = Arc::new(MockStreamingSpeechSynthesizer::new(expected_frames.clone()));
    let output = Arc::new(MockContinuousAudioOutput::new());
    let runtime = StreamingTurnRuntime::new(
        context_for(turn_id),
        language.clone(),
        speech.clone(),
        output.clone(),
    );

    let mut stream = runtime
        .start_turn(ConversationTurnSource::Text, "question")
        .await
        .unwrap();
    let observed = drain(&mut stream).await;

    assert_eq!(
        observed
            .iter()
            .filter_map(|event| match event {
                RuntimeEvent::TextDelta { delta, .. } => Some(delta.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        vec!["hello", " world"]
    );
    assert_eq!(
        observed
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    RuntimeEvent::Timing {
                        milestone: RuntimeTimingMilestone::FirstPlayableAudio,
                        ..
                    }
                )
            })
            .count(),
        1
    );
    assert_eq!(
        observed
            .iter()
            .filter(|event| event.is_terminal())
            .collect::<Vec<_>>(),
        vec![&RuntimeEvent::TurnCompleted { turn_id }]
    );
    assert!(
        observed
            .iter()
            .position(|event| matches!(event, RuntimeEvent::TextCompleted { .. }))
            < observed.iter().position(RuntimeEvent::is_terminal)
    );
    assert_eq!(output.frames(), expected_frames);
    assert_eq!(language.requests().len(), 1);
    let quality_index = observed
        .iter()
        .position(|event| matches!(event, RuntimeEvent::QualityResolved { .. }))
        .expect("quality decision was not published");
    let transcript_index = observed
        .iter()
        .position(|event| matches!(event, RuntimeEvent::TranscriptFinal { .. }))
        .unwrap();
    let first_text_index = observed
        .iter()
        .position(|event| matches!(event, RuntimeEvent::TextDelta { .. }))
        .unwrap();
    assert!(transcript_index < quality_index);
    assert!(quality_index < first_text_index);
    let first_request = &language.requests()[0];
    assert!(first_request.input().quality_decision().is_some());
    assert!(first_request.input().runtime_guidance().is_some());
    assert!(first_request.input().recent_messages().is_empty());
    assert_eq!(speech.requests().len(), 1);
    assert_eq!(speech.requests()[0].utterance_id(), utterance_id);
    assert_eq!(speech.requests()[0].text(), "hello world");

    let mut second = runtime
        .start_turn(ConversationTurnSource::Text, "next question")
        .await
        .unwrap();
    let _ = drain(&mut second).await;
    let requests = language.requests();
    assert_eq!(requests[1].input().recent_messages().len(), 2);
    assert_eq!(requests[1].input().recent_messages()[0].text(), "question");
    assert_eq!(
        requests[1].input().recent_messages()[1].text(),
        "hello world"
    );
}

#[tokio::test]
async fn first_spoken_turn_after_seed_receives_all_thirty_two_messages_in_order() {
    let language = Arc::new(MockGenerationLanguageModel::new(["spoken answer"]));
    let speech = Arc::new(MockStreamingSpeechSynthesizer::new([]));
    let output = Arc::new(MockContinuousAudioOutput::new());
    let context = context();
    let seed = (0..16)
        .map(|index| {
            ConversationContextExchange::new(
                format!("seed user {index}"),
                format!("seed assistant {index}"),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    context
        .seed_completed_history("continue-voice", &seed)
        .await
        .unwrap();
    let runtime = StreamingTurnRuntime::new(context, language.clone(), speech.clone(), output);

    assert!(language.requests().is_empty());
    assert!(speech.requests().is_empty());
    let mut stream = runtime
        .start_turn(
            ConversationTurnSource::Voice {
                session_id: SessionId::new(1),
            },
            "live spoken question",
        )
        .await
        .unwrap();
    let observed = drain(&mut stream).await;

    assert_eq!(
        observed.iter().filter(|event| event.is_terminal()).count(),
        1
    );
    let requests = language.requests();
    let history = requests[0].input().recent_messages();
    assert_eq!(history.len(), 32);
    for index in 0..16 {
        assert_eq!(history[index * 2].text(), format!("seed user {index}"));
        assert_eq!(
            history[index * 2 + 1].text(),
            format!("seed assistant {index}")
        );
    }
}

#[tokio::test]
async fn interrupted_turn_constrains_the_next_generation_envelope_once() {
    let language = Arc::new(MockGenerationLanguageModel::new(["#"]));
    let speech = Arc::new(MockStreamingSpeechSynthesizer::new([]));
    let output = Arc::new(MockContinuousAudioOutput::new());
    let runtime = StreamingTurnRuntime::new(context(), language.clone(), speech, output);

    let mut interrupted = runtime
        .start_turn(ConversationTurnSource::Text, "explain this in detail")
        .await
        .unwrap();
    runtime
        .interrupt(TurnId::new(1), GenerationId::new(1))
        .await
        .unwrap();
    let interrupted_events = drain(&mut interrupted).await;
    assert!(interrupted_events
        .iter()
        .any(|event| matches!(event, RuntimeEvent::TurnCancelled { .. })));

    let mut constrained = runtime
        .start_turn(ConversationTurnSource::Text, "continue with enough detail")
        .await
        .unwrap();
    let _ = drain(&mut constrained).await;
    let requests = language.requests();
    let decision = requests.last().unwrap().input().quality_decision().unwrap();
    assert!(decision
        .signals()
        .contains(&conversation_protocol::ConversationSignal::Interrupted));
    assert_eq!(decision.controls().maximum_spoken_seconds(), 8);

    let mut following = runtime
        .start_turn(
            ConversationTurnSource::Text,
            "continue normally with enough detail",
        )
        .await
        .unwrap();
    let _ = drain(&mut following).await;
    let requests = language.requests();
    assert!(!requests
        .last()
        .unwrap()
        .input()
        .quality_decision()
        .unwrap()
        .signals()
        .contains(&conversation_protocol::ConversationSignal::Interrupted));
}

/// Speaks every utterance as one minute of audio and never finishes, so a reply is always
/// still being spoken when it is interrupted.
struct EndlessSpeech;

impl StreamingSpeechSynthesizer for EndlessSpeech {
    fn stream(
        &self,
        request: StreamingSpeechRequest,
        cancellation: CancellationToken,
    ) -> mpsc::Receiver<Result<AudioFrame, AdapterError>> {
        let (sender, receiver) = mpsc::channel(1);
        tokio::spawn(async move {
            let format = PcmFormat::new(8_000, 1, PcmSampleFormat::Signed16LittleEndian)
                .expect("speech format is valid");
            for sequence in 0..60 {
                let second = AudioFrame::new(
                    request.turn_id(),
                    request.generation_id(),
                    request.utterance_id(),
                    sequence,
                    format,
                    vec![0; 16_000],
                );
                if sender.send(second).await.is_err() {
                    return;
                }
            }
            cancellation.cancelled().await;
        });
        receiver
    }
}

#[tokio::test]
async fn a_question_about_an_interrupted_reply_reaches_the_model_with_that_reply() {
    let language = Arc::new(MockGenerationLanguageModel::new([
        "Are you in a bad mood today? ",
        "You said stop three times. I am here if you want to talk.",
    ]));
    let output = Arc::new(MockContinuousAudioOutput::new());
    let runtime = StreamingTurnRuntime::new(
        context(),
        language.clone(),
        Arc::new(EndlessSpeech),
        output.clone(),
    );

    let mut first = runtime
        .start_turn(ConversationTurnSource::Text, "anything else?")
        .await
        .unwrap();
    while output.frames().len() < 60 {
        let _ = timeout(Duration::from_millis(10), first.recv()).await;
    }
    runtime
        .interrupt(first.identity().turn_id(), first.identity().generation_id())
        .await
        .unwrap();
    let _ = drain(&mut first).await;

    let second = runtime
        .start_turn(ConversationTurnSource::Text, "how did you know?")
        .await
        .unwrap();
    while language.requests().len() < 2 {
        tokio::task::yield_now().await;
    }
    drop(second);
    let requests = language.requests();
    let history = requests[1].input().recent_messages();
    assert_eq!(history[0].text(), "anything else?");
    assert_eq!(history[1].text(), "Are you in a bad mood today?…");
}

#[tokio::test]
async fn only_a_spoken_turn_is_told_that_its_reply_is_spoken() {
    let language = Arc::new(MockGenerationLanguageModel::new(["Hello.", "Hello."]));
    let runtime = StreamingTurnRuntime::new(
        context(),
        language.clone(),
        Arc::new(MockStreamingSpeechSynthesizer::new([])),
        Arc::new(MockContinuousAudioOutput::new()),
    );

    for source in [
        ConversationTurnSource::Text,
        ConversationTurnSource::Voice {
            session_id: SessionId::new(1),
        },
    ] {
        let mut turn = runtime.start_turn(source, "hello").await.unwrap();
        let _ = drain(&mut turn).await;
    }

    let told: Vec<_> = language
        .requests()
        .iter()
        .map(|request| {
            let guidance = request.input().turn_guidance().unwrap();
            guidance.contains("It is spoken aloud, so use no lists")
        })
        .collect();
    assert_eq!(told, [false, true]);
}

#[tokio::test]
async fn words_spoken_before_the_reply_started_are_not_forgotten() {
    let language = Arc::new(MockGenerationLanguageModel::new(["#"]));
    let runtime = StreamingTurnRuntime::new(
        context(),
        language.clone(),
        Arc::new(MockStreamingSpeechSynthesizer::new([])),
        Arc::new(MockContinuousAudioOutput::new()),
    );
    let mut first = runtime
        .start_turn(ConversationTurnSource::Text, "I am in a bad mood")
        .await
        .unwrap();
    runtime
        .interrupt(first.identity().turn_id(), first.identity().generation_id())
        .await
        .unwrap();
    let _ = drain(&mut first).await;

    let mut second = runtime
        .start_turn(ConversationTurnSource::Text, "because of work")
        .await
        .unwrap();
    let _ = drain(&mut second).await;
    let requests = language.requests();
    let history = requests.last().unwrap().input().recent_messages();
    assert_eq!(history[0].text(), "I am in a bad mood");
    assert_eq!(history[1].text(), "…");
}

#[tokio::test]
async fn speech_normalization_runs_after_utterance_boundary_selection() {
    let turn_id = TurnId::new(2);
    let generation_id = GenerationId::new(2);
    let language = Arc::new(MockGenerationLanguageModel::new([
        "# Heading\n\n",
        "This is **important**.",
    ]));
    let speech = Arc::new(MockStreamingSpeechSynthesizer::new([frame(
        turn_id,
        generation_id,
        UtteranceId::new(1),
        0,
        PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap(),
    )]));
    let output = Arc::new(MockContinuousAudioOutput::new());
    let runtime = StreamingTurnRuntime::new(context_for(turn_id), language, speech.clone(), output);

    let mut stream = runtime
        .start_turn(ConversationTurnSource::Text, "question")
        .await
        .unwrap();
    let observed = drain(&mut stream).await;

    assert!(observed.contains(&RuntimeEvent::TextDelta {
        turn_id,
        delta: "# Heading\n\n".into(),
    }));
    assert!(observed.contains(&RuntimeEvent::TextDelta {
        turn_id,
        delta: "This is **important**.".into(),
    }));
    assert_eq!(speech.requests().len(), 1);
    assert_eq!(speech.requests()[0].text(), "Heading. This is important.");
}

#[tokio::test]
async fn a_trailing_emoji_does_not_fail_a_reply_that_was_spoken() {
    let format = PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap();
    let turn_id = TurnId::new(1);
    let speech = Arc::new(MockStreamingSpeechSynthesizer::new([frame(
        turn_id,
        GenerationId::new(1),
        UtteranceId::new(1),
        0,
        format,
    )]));
    let runtime = StreamingTurnRuntime::new(
        context(),
        Arc::new(MockGenerationLanguageModel::new([
            format!("{}! ", "a".repeat(384)),
            "😊".to_owned(),
        ])),
        speech.clone(),
        Arc::new(MockContinuousAudioOutput::new()),
    );

    let mut stream = runtime
        .start_turn(ConversationTurnSource::Text, "question")
        .await
        .unwrap();
    let observed = drain(&mut stream).await;

    assert_eq!(
        observed.last(),
        Some(&RuntimeEvent::TurnCompleted { turn_id })
    );
    assert_eq!(speech.requests().len(), 1);
}

#[tokio::test]
async fn a_reply_longer_than_history_can_hold_stops_at_that_limit() {
    let format = PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap();
    let speech = Arc::new(ReconstructingSpeech::new(format));
    let sentence = format!("{}. ", "a".repeat(510));
    let runtime = StreamingTurnRuntime::new(
        context(),
        Arc::new(MockGenerationLanguageModel::new(vec![sentence; 40])),
        speech.clone(),
        Arc::new(MockContinuousAudioOutput::new()),
    );

    let mut stream = runtime
        .start_turn(ConversationTurnSource::Text, "question")
        .await
        .unwrap();
    let observed = drain(&mut stream).await;

    assert!(matches!(
        observed.last(),
        Some(RuntimeEvent::TurnFailed { error, .. })
            if error.stage() == RuntimeStage::LanguageModel
    ));
    let spoken: usize = speech
        .requests()
        .iter()
        .map(|request| request.text().len())
        .sum();
    assert!(
        spoken <= MAX_CONVERSATION_MESSAGE_BYTES,
        "{spoken} bytes were spoken"
    );
}

#[tokio::test]
async fn long_response_reconstructs_ordered_multi_utterance_playback() {
    let turn_id = TurnId::new(12);
    let format = PcmFormat::new(24_000, 2, PcmSampleFormat::Float32LittleEndian).unwrap();
    let response = format!(
        "{}\n\n{}\n\n{}",
        "a".repeat(400),
        "b".repeat(400),
        "c".repeat(50)
    );
    let language = Arc::new(MockGenerationLanguageModel::new([response]));
    let speech = Arc::new(ReconstructingSpeech::new(format));
    let output = Arc::new(MockContinuousAudioOutput::new());
    let runtime = StreamingTurnRuntime::new(
        context_for(turn_id),
        language,
        speech.clone(),
        output.clone(),
    );

    let mut stream = runtime
        .start_turn(ConversationTurnSource::Text, "question")
        .await
        .unwrap();
    let observed = drain(&mut stream).await;

    assert_eq!(
        observed
            .iter()
            .filter(|event| event.is_terminal())
            .collect::<Vec<_>>(),
        vec![&RuntimeEvent::TurnCompleted { turn_id }]
    );
    let requests = speech.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests
            .iter()
            .map(StreamingSpeechRequest::utterance_id)
            .collect::<Vec<_>>(),
        [UtteranceId::new(1), UtteranceId::new(2)]
    );
    assert_eq!(requests[0].text(), "a".repeat(400));
    assert_eq!(
        requests[1].text(),
        format!("{} {}", "b".repeat(400), "c".repeat(50))
    );
    let frames = output.frames();
    assert_eq!(
        frames
            .iter()
            .map(|frame| (frame.utterance_id(), frame.sequence()))
            .collect::<Vec<_>>(),
        [
            (UtteranceId::new(1), 0),
            (UtteranceId::new(1), 1),
            (UtteranceId::new(2), 0),
            (UtteranceId::new(2), 1),
        ]
    );
    assert!(frames.iter().all(|frame| frame.format() == format));
}

#[tokio::test(flavor = "current_thread")]
async fn first_playable_publication_precedes_frame_enqueue_under_backpressure() {
    let turn_id = TurnId::new(9);
    let generation_id = GenerationId::new(9);
    let format = PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap();
    let expected_frames = vec![
        frame(turn_id, generation_id, UtteranceId::new(1), 0, format),
        frame(turn_id, generation_id, UtteranceId::new(1), 1, format),
    ];
    let language = Arc::new(MockGenerationLanguageModel::new(std::iter::repeat_n(
        "x", 26,
    )));
    let first_frame_validated = Arc::new(Notify::new());
    let speech = Arc::new(FirstPlayableProbeSpeech {
        frames: expected_frames.clone(),
        first_frame_validated: Arc::clone(&first_frame_validated),
    });
    let (enqueue_started_sender, mut enqueue_started_receiver) = mpsc::unbounded_channel();
    let (release_sender, release_receiver) = watch::channel(false);
    let output = Arc::new(GatedOrderingOutput {
        enqueue_started: enqueue_started_sender,
        first_enqueue_release: release_receiver,
        accepted_sequences: Mutex::new(Vec::new()),
    });
    let runtime = StreamingTurnRuntime::new(context_for(turn_id), language, speech, output.clone());
    let mut stream = runtime
        .start_turn(ConversationTurnSource::Text, "question")
        .await
        .unwrap();

    timeout(Duration::from_secs(1), first_frame_validated.notified())
        .await
        .expect("worker never validated the first frame");
    assert!(
        enqueue_started_receiver.try_recv().is_err(),
        "frame enqueue ran while FirstPlayableAudio publication was blocked"
    );

    let mut observed = vec![stream.recv().await.expect("lifecycle stream closed early")];
    let first_enqueued_sequence = timeout(Duration::from_secs(1), enqueue_started_receiver.recv())
        .await
        .expect("enqueue did not start after lifecycle capacity was released")
        .expect("enqueue probe closed");
    assert_eq!(first_enqueued_sequence, 0);

    while !observed.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::Timing {
                milestone: RuntimeTimingMilestone::FirstPlayableAudio,
                ..
            }
        )
    }) {
        observed.push(
            stream
                .recv()
                .await
                .expect("stream closed before FirstPlayableAudio was observed"),
        );
    }
    assert!(
        output
            .accepted_sequences
            .lock()
            .expect("accepted sequence lock poisoned")
            .is_empty(),
        "first enqueue completed before the retained release"
    );
    assert!(
        !observed.iter().any(|event| matches!(
            event,
            RuntimeEvent::Playback {
                generation_id: observed_generation,
                state: PlaybackState::Accepted,
                ..
            } if *observed_generation == generation_id
        )),
        "acceptance was published before the enqueue receipt"
    );

    release_sender
        .send(true)
        .expect("first enqueue release receiver dropped");
    observed.extend(drain(&mut stream).await);

    assert_eq!(
        output
            .accepted_sequences
            .lock()
            .expect("accepted sequence lock poisoned")
            .as_slice(),
        &[0, 1]
    );
    let accepted = observed
        .iter()
        .position(|event| {
            matches!(
                event,
                RuntimeEvent::Playback {
                    turn_id: observed_turn,
                    generation_id: observed_generation,
                    state: PlaybackState::Accepted,
                } if *observed_turn == turn_id && *observed_generation == generation_id
            )
        })
        .expect("real enqueue acceptance was not published");
    assert_eq!(
        observed
            .iter()
            .filter(|event| matches!(
                event,
                RuntimeEvent::Playback {
                    generation_id: observed_generation,
                    state: PlaybackState::Accepted,
                    ..
                } if *observed_generation == generation_id
            ))
            .count(),
        1
    );
    let speech_completed = observed
        .iter()
        .position(|event| matches!(event, RuntimeEvent::SpeechCompleted { .. }))
        .expect("speech completion was not published");
    assert!(accepted < speech_completed);
    assert_eq!(
        observed
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    RuntimeEvent::Timing {
                        milestone: RuntimeTimingMilestone::FirstPlayableAudio,
                        ..
                    }
                )
            })
            .count(),
        1
    );
}

struct ReconstructingSpeech {
    format: PcmFormat,
    requests: Mutex<Vec<StreamingSpeechRequest>>,
}

impl ReconstructingSpeech {
    fn new(format: PcmFormat) -> Self {
        Self {
            format,
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<StreamingSpeechRequest> {
        self.requests
            .lock()
            .expect("reconstructing speech request lock poisoned")
            .clone()
    }
}

impl StreamingSpeechSynthesizer for ReconstructingSpeech {
    fn stream(
        &self,
        request: StreamingSpeechRequest,
        cancellation: CancellationToken,
    ) -> mpsc::Receiver<Result<AudioFrame, AdapterError>> {
        self.requests
            .lock()
            .expect("reconstructing speech request lock poisoned")
            .push(request.clone());
        let (sender, receiver) = mpsc::channel(2);
        if !cancellation.is_cancelled() {
            for sequence in 0..=1 {
                sender
                    .try_send(Ok(frame(
                        request.turn_id(),
                        request.generation_id(),
                        request.utterance_id(),
                        sequence,
                        self.format,
                    )))
                    .expect("reconstructed frame fits bounded stream");
            }
        }
        receiver
    }
}

struct FirstPlayableProbeSpeech {
    frames: Vec<AudioFrame>,
    first_frame_validated: Arc<Notify>,
}

impl StreamingSpeechSynthesizer for FirstPlayableProbeSpeech {
    fn stream(
        &self,
        _request: StreamingSpeechRequest,
        _cancellation: CancellationToken,
    ) -> mpsc::Receiver<Result<AudioFrame, AdapterError>> {
        let (sender, receiver) = mpsc::channel(1);
        sender
            .try_send(Ok(self.frames[0].clone()))
            .expect("first frame fits the empty probe channel");
        let second_frame = self.frames[1].clone();
        let first_frame_validated = Arc::clone(&self.first_frame_validated);
        tokio::spawn(async move {
            if sender.send(Ok(second_frame)).await.is_ok() {
                first_frame_validated.notify_one();
            }
        });
        receiver
    }
}

struct GatedOrderingOutput {
    enqueue_started: mpsc::UnboundedSender<u64>,
    first_enqueue_release: watch::Receiver<bool>,
    accepted_sequences: Mutex<Vec<u64>>,
}

impl ContinuousAudioOutput for GatedOrderingOutput {
    fn enqueue<'a>(
        &'a self,
        frame: AudioFrame,
        _cancellation: CancellationToken,
    ) -> AdapterFuture<'a, PlaybackReceipt> {
        Box::pin(async move {
            self.enqueue_started
                .send(frame.sequence())
                .map_err(|_| AdapterError::new("enqueue probe closed"))?;
            if frame.sequence() == 0 {
                let mut release = self.first_enqueue_release.clone();
                while !*release.borrow() {
                    release
                        .changed()
                        .await
                        .map_err(|_| AdapterError::new("enqueue release dropped"))?;
                }
            }
            self.accepted_sequences
                .lock()
                .expect("accepted sequence lock poisoned")
                .push(frame.sequence());
            Ok(PlaybackReceipt::new(
                frame.generation_id(),
                PlaybackState::Accepted,
            ))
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

fn frame(
    turn_id: TurnId,
    generation_id: GenerationId,
    utterance_id: UtteranceId,
    sequence: u64,
    format: PcmFormat,
) -> AudioFrame {
    AudioFrame::new(
        turn_id,
        generation_id,
        utterance_id,
        sequence,
        format,
        vec![0; 960],
    )
    .unwrap()
}

async fn drain(stream: &mut StreamingTurnEventStream) -> Vec<RuntimeEvent> {
    let mut observed = Vec::new();
    while let Some(event) = stream.recv().await {
        observed.push(event);
    }
    observed
}
