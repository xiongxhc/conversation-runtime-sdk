use std::fs;
use std::path::{Path, PathBuf};

use super::codec::{
    decode_audio_payload, decode_frame, decode_frame_at_eof, encode_frame, SidecarCodecError,
    SidecarControl, SidecarFailureCode, SidecarFrame, SidecarFrameKind, SidecarTurnAudioFrame,
    AUDIO_METADATA_BYTES, HEADER_BYTES, MAX_AUDIO_PAYLOAD_BYTES, MAX_CONTROL_PAYLOAD_BYTES,
    MAX_TURN_AUDIO_PAYLOAD_BYTES, MAX_TURN_AUDIO_SAMPLES, PROTOCOL_VERSION,
    TURN_AUDIO_METADATA_BYTES, TURN_AUDIO_PROTOCOL_VERSION,
};
use crate::{AudioFrame, PcmFormat, PcmSampleFormat, RecognitionHypothesis};
use conversation_protocol::{
    GenerationId, RuntimeStage, SessionId, TurnId, UtteranceId, VoiceActivity,
};

const FIXTURE_ROOT: &str = "../../tests/fixtures/voice-sidecar-v1";
const FIXTURE_ROOT_V2: &str = "../../tests/fixtures/voice-sidecar-v2";

#[test]
fn version_one_capture_kind_codes_are_pinned() {
    assert_eq!(PROTOCOL_VERSION, 1);
    let expected = [
        (SidecarFrameKind::StartSession, 0x0001),
        (SidecarFrameKind::StartCapture, 0x0002),
        (SidecarFrameKind::FlushGeneration, 0x0003),
        (SidecarFrameKind::Shutdown, 0x0004),
        (SidecarFrameKind::PauseCapture, 0x0005),
        (SidecarFrameKind::ResumeCapture, 0x0006),
        (SidecarFrameKind::AudioFrame, 0x0100),
        (SidecarFrameKind::Ready, 0x8001),
        (SidecarFrameKind::VoiceActivity, 0x8002),
        (SidecarFrameKind::TranscriptHypothesis, 0x8003),
        (SidecarFrameKind::PlaybackAccepted, 0x8004),
        (SidecarFrameKind::PlaybackRendered, 0x8005),
        (SidecarFrameKind::PlaybackFlushed, 0x8006),
        (SidecarFrameKind::CaptureStarted, 0x8007),
        (SidecarFrameKind::CapturePaused, 0x8008),
        (SidecarFrameKind::CaptureResumed, 0x8009),
        (SidecarFrameKind::AudioDeviceStatus, 0x800a),
        (SidecarFrameKind::Failure, 0x80fe),
        (SidecarFrameKind::ShutdownComplete, 0x80ff),
    ];

    for (kind, code) in expected {
        assert_eq!(kind.code(), code);
    }
}

#[test]
fn audio_device_status_round_trips_unicode_labels() {
    let frame = SidecarFrame::control(SidecarControl::AudioDeviceStatus {
        session_id: SessionId::new(7),
        input_label: "MacBook Pro Microphone".to_owned(),
        output_label: "Chris 的 AirPods".to_owned(),
    });

    assert_eq!(decode_frame(&encode_frame(&frame).unwrap()).unwrap(), frame);
}

#[test]
fn audio_device_status_rejects_unknown_private_fields() {
    let bytes = raw_frame(
        PROTOCOL_VERSION,
        SidecarFrameKind::AudioDeviceStatus.code(),
        br#"{"session_id":7,"input_label":"Built-in","output_label":"Speakers","device_uid":"private-id"}"#,
    );

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::InvalidControlJson)
    );
}

#[test]
fn capture_controls_round_trip_exact_session_and_operation_identity() {
    let controls = [
        SidecarControl::StartCapture {
            session_id: SessionId::new(7),
            operation_id: 1,
        },
        SidecarControl::PauseCapture {
            session_id: SessionId::new(7),
            operation_id: 2,
        },
        SidecarControl::ResumeCapture {
            session_id: SessionId::new(7),
            operation_id: 3,
        },
        SidecarControl::CaptureStarted {
            session_id: SessionId::new(7),
            operation_id: 1,
        },
        SidecarControl::CapturePaused {
            session_id: SessionId::new(7),
            operation_id: 2,
        },
        SidecarControl::CaptureResumed {
            session_id: SessionId::new(7),
            operation_id: 3,
        },
    ];

    for control in controls {
        let frame = SidecarFrame::control(control);
        assert_eq!(decode_frame(&encode_frame(&frame).unwrap()).unwrap(), frame);
    }
}

#[test]
fn unknown_sidecar_protocol_version_is_rejected_explicitly() {
    let bytes = raw_frame(99, 0x0002, br#"{"session_id":7,"operation_id":1}"#);

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::UnknownVersion(99))
    );
}

#[test]
fn capture_controls_reject_zero_operation_identity() {
    let frame = SidecarFrame::control(SidecarControl::PauseCapture {
        session_id: SessionId::new(7),
        operation_id: 0,
    });
    assert_eq!(
        encode_frame(&frame),
        Err(SidecarCodecError::InvalidControlJson)
    );

    let bytes = raw_frame(
        PROTOCOL_VERSION,
        SidecarFrameKind::CapturePaused.code(),
        br#"{"session_id":7,"operation_id":0}"#,
    );
    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::InvalidControlJson)
    );
}

#[test]
fn capture_controls_reject_zero_session_identity() {
    let controls = [
        SidecarControl::StartCapture {
            session_id: SessionId::new(0),
            operation_id: 1,
        },
        SidecarControl::PauseCapture {
            session_id: SessionId::new(0),
            operation_id: 1,
        },
        SidecarControl::ResumeCapture {
            session_id: SessionId::new(0),
            operation_id: 1,
        },
        SidecarControl::CaptureStarted {
            session_id: SessionId::new(0),
            operation_id: 1,
        },
        SidecarControl::CapturePaused {
            session_id: SessionId::new(0),
            operation_id: 1,
        },
        SidecarControl::CaptureResumed {
            session_id: SessionId::new(0),
            operation_id: 1,
        },
    ];
    for control in controls {
        assert_eq!(
            encode_frame(&SidecarFrame::control(control)),
            Err(SidecarCodecError::InvalidControlJson)
        );
    }

    let kinds = [
        SidecarFrameKind::StartCapture,
        SidecarFrameKind::PauseCapture,
        SidecarFrameKind::ResumeCapture,
        SidecarFrameKind::CaptureStarted,
        SidecarFrameKind::CapturePaused,
        SidecarFrameKind::CaptureResumed,
    ];
    for kind in kinds {
        let bytes = raw_frame(
            PROTOCOL_VERSION,
            kind.code(),
            br#"{"session_id":0,"operation_id":1}"#,
        );
        assert_eq!(
            decode_frame(&bytes),
            Err(SidecarCodecError::InvalidControlJson)
        );
    }
}

#[test]
fn start_session_fixture_round_trips_exactly() {
    let bytes =
        include_bytes!("../../../../tests/fixtures/voice-sidecar-v1/control/start-session.bin");
    let frame = decode_frame(bytes).unwrap();

    assert_eq!(frame.version(), 1);
    assert_eq!(frame.kind(), SidecarFrameKind::StartSession);
    assert_eq!(encode_frame(&frame).unwrap(), bytes);
    assert_eq!(
        &bytes[HEADER_BYTES..],
        br#"{"session_id":7,"speech_start_ms":200,"final_silence_ms":600}"#
    );
}

#[test]
fn transcript_partial_fixture_round_trips_exactly() {
    let bytes = include_bytes!(
        "../../../../tests/fixtures/voice-sidecar-v1/control/transcript-partial.bin"
    );
    let frame = decode_frame(bytes).unwrap();

    assert_eq!(frame.kind(), SidecarFrameKind::TranscriptHypothesis);
    assert_eq!(encode_frame(&frame).unwrap(), bytes);
    assert_eq!(
        frame.as_control(),
        Some(&SidecarControl::TranscriptHypothesis {
            session_id: SessionId::new(7),
            hypothesis: RecognitionHypothesis::partial(3, "hel"),
        })
    );
    assert_eq!(
        &bytes[HEADER_BYTES..],
        br#"{"session_id":7,"segment_id":3,"text":"hel","engine_final":false}"#
    );
}

#[test]
fn signed_sixteen_audio_fixture_pins_metadata_and_pcm_bytes() {
    let frame = SidecarFrame::audio(
        SessionId::new(1),
        AudioFrame::new(
            TurnId::new(2),
            GenerationId::new(3),
            UtteranceId::new(4),
            5,
            PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap(),
            vec![0x00, 0x80, 0xff, 0x7f],
        )
        .unwrap(),
    );
    let bytes = encode_frame(&frame).unwrap();
    let frame = decode_frame(&bytes).unwrap();
    let (session_id, audio) = frame.as_audio().unwrap();

    assert_eq!(frame.kind(), SidecarFrameKind::AudioFrame);
    assert_eq!(session_id, SessionId::new(1));
    assert_eq!(audio.turn_id(), TurnId::new(2));
    assert_eq!(audio.generation_id(), GenerationId::new(3));
    assert_eq!(audio.utterance_id(), UtteranceId::new(4));
    assert_eq!(audio.sequence(), 5);
    assert_eq!(audio.format().sample_rate_hz(), 24_000);
    assert_eq!(audio.format().channels(), 1);
    assert_eq!(
        audio.format().sample_format(),
        PcmSampleFormat::Signed16LittleEndian
    );
    assert_eq!(audio.bytes(), &[0x00, 0x80, 0xff, 0x7f]);
    assert_eq!(encode_frame(&frame).unwrap(), bytes);

    let expected = [
        0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x34, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x05, 0x00, 0x00, 0x5d, 0xc0, 0x00, 0x01, 0x00, 0x01, 0x00, 0x80, 0xff, 0x7f,
    ];
    assert_eq!(bytes.as_slice(), expected);
}

#[test]
fn float_thirty_two_audio_uses_sample_format_code_two() {
    let frame = SidecarFrame::audio(
        SessionId::new(1),
        AudioFrame::new(
            TurnId::new(2),
            GenerationId::new(3),
            UtteranceId::new(4),
            5,
            PcmFormat::new(48_000, 2, PcmSampleFormat::Float32LittleEndian).unwrap(),
            vec![0; 8],
        )
        .unwrap(),
    );
    let encoded = encode_frame(&frame).unwrap();

    assert_eq!(&encoded[HEADER_BYTES + 46..HEADER_BYTES + 48], &[0, 2]);
    assert_eq!(decode_frame(&encoded).unwrap(), frame);
}

#[test]
fn every_partial_header_returns_need_more_data() {
    let complete = header(SidecarFrameKind::Ready, 0);

    for available in 0..HEADER_BYTES {
        assert_eq!(
            decode_frame(&complete[..available]),
            Err(SidecarCodecError::NeedMoreData {
                required: HEADER_BYTES,
                available,
            })
        );
    }
}

#[test]
fn partial_payload_returns_need_more_data_until_exact_length() {
    let complete = raw_frame(
        PROTOCOL_VERSION,
        SidecarFrameKind::StartCapture.code(),
        br#"{"session_id":7}"#,
    );

    for available in HEADER_BYTES..complete.len() {
        assert_eq!(
            decode_frame(&complete[..available]),
            Err(SidecarCodecError::NeedMoreData {
                required: complete.len(),
                available,
            })
        );
    }
}

#[test]
fn eof_converts_partial_data_to_typed_truncation() {
    let complete = encode_frame(&SidecarFrame::control(SidecarControl::StartSession {
        session_id: SessionId::new(7),
        speech_start_ms: 200,
        final_silence_ms: 600,
    }))
    .unwrap();
    let bytes = &complete[..complete.len() - 3];
    let error = decode_frame_at_eof(bytes).unwrap_err();

    assert!(matches!(
        error,
        SidecarCodecError::TruncatedFrame {
            required: 69,
            available
        } if available == bytes.len()
    ));
}

#[test]
fn unknown_version_fails_before_payload_decode() {
    let bytes = raw_frame(99, SidecarFrameKind::StartCapture.code(), &[0xff]);

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::UnknownVersion(99))
    );
}

#[test]
fn unknown_kind_fails_before_payload_decode() {
    let bytes = raw_frame(PROTOCOL_VERSION, 0x7777, &[0xff]);

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::UnknownKind(0x7777))
    );
}

#[test]
fn invalid_control_utf8_is_typed() {
    let bytes = raw_frame(
        PROTOCOL_VERSION,
        SidecarFrameKind::StartCapture.code(),
        &[0xff],
    );

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::InvalidControlUtf8)
    );
}

#[test]
fn invalid_control_json_is_typed() {
    let bytes = raw_frame(
        PROTOCOL_VERSION,
        SidecarFrameKind::StartCapture.code(),
        br#"{"session_id":"wrong"}"#,
    );

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::InvalidControlJson)
    );
}

#[test]
fn control_json_denies_unknown_fields() {
    let bytes = raw_frame(
        PROTOCOL_VERSION,
        SidecarFrameKind::StartCapture.code(),
        br#"{"session_id":7,"unexpected":true}"#,
    );

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::InvalidControlJson)
    );
}

#[test]
fn declared_control_length_is_rejected_before_payload_read() {
    let bytes = header(
        SidecarFrameKind::StartSession,
        u32::try_from(MAX_CONTROL_PAYLOAD_BYTES + 1).unwrap(),
    );

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::PayloadTooLarge {
            kind: SidecarFrameKind::StartSession,
            declared: MAX_CONTROL_PAYLOAD_BYTES + 1,
            maximum: MAX_CONTROL_PAYLOAD_BYTES,
        })
    );
}

#[test]
fn maximum_control_payload_round_trips_and_one_more_byte_fails() {
    let exact = SidecarFrame::control(SidecarControl::TranscriptHypothesis {
        session_id: SessionId::new(1),
        hypothesis: RecognitionHypothesis::partial(1, "x".repeat(MAX_CONTROL_PAYLOAD_BYTES - 62)),
    });
    let encoded = encode_frame(&exact).unwrap();

    assert_eq!(encoded.len(), HEADER_BYTES + MAX_CONTROL_PAYLOAD_BYTES);
    assert_eq!(decode_frame(&encoded).unwrap(), exact);

    let oversized = SidecarFrame::control(SidecarControl::TranscriptHypothesis {
        session_id: SessionId::new(1),
        hypothesis: RecognitionHypothesis::partial(1, "x".repeat(MAX_CONTROL_PAYLOAD_BYTES - 61)),
    });
    assert_eq!(
        encode_frame(&oversized),
        Err(SidecarCodecError::PayloadTooLarge {
            kind: SidecarFrameKind::TranscriptHypothesis,
            declared: MAX_CONTROL_PAYLOAD_BYTES + 1,
            maximum: MAX_CONTROL_PAYLOAD_BYTES,
        })
    );
}

#[test]
fn maximum_complete_audio_payload_round_trips() {
    let pcm = vec![0; 65_536];
    let frame = SidecarFrame::audio(
        SessionId::new(1),
        AudioFrame::new(
            TurnId::new(2),
            GenerationId::new(3),
            UtteranceId::new(4),
            5,
            PcmFormat::new(24_000, 1, PcmSampleFormat::Signed16LittleEndian).unwrap(),
            pcm,
        )
        .unwrap(),
    );
    let encoded = encode_frame(&frame).unwrap();

    assert_eq!(AUDIO_METADATA_BYTES, 48);
    assert_eq!(encoded.len(), HEADER_BYTES + MAX_AUDIO_PAYLOAD_BYTES);
    assert_eq!(decode_frame(&encoded).unwrap(), frame);
}

#[test]
fn complete_audio_payload_above_maximum_fails_from_header_only() {
    let mut bytes = header(
        SidecarFrameKind::AudioFrame,
        u32::try_from(MAX_AUDIO_PAYLOAD_BYTES + 1).unwrap(),
    );
    bytes.extend_from_slice(&[0; 4]);

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::PayloadTooLarge {
            kind: SidecarFrameKind::AudioFrame,
            declared: MAX_AUDIO_PAYLOAD_BYTES + 1,
            maximum: MAX_AUDIO_PAYLOAD_BYTES,
        })
    );
}

#[test]
fn pcm_body_has_an_independent_maximum() {
    let payload = vec![0; AUDIO_METADATA_BYTES + 65_537];

    assert_eq!(
        decode_audio_payload(&payload),
        Err(SidecarCodecError::PcmPayloadTooLarge {
            declared: 65_537,
            maximum: 65_536,
        })
    );
}

#[test]
fn declared_u32_maximum_fails_without_allocating_payload() {
    let bytes = header(SidecarFrameKind::StartSession, u32::MAX);

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::PayloadTooLarge {
            kind: SidecarFrameKind::StartSession,
            declared: usize::try_from(u32::MAX).unwrap(),
            maximum: MAX_CONTROL_PAYLOAD_BYTES,
        })
    );
}

#[test]
fn audio_metadata_rejects_unknown_sample_format() {
    let mut payload = valid_audio_payload();
    payload[46..48].copy_from_slice(&3_u16.to_be_bytes());
    let bytes = raw_frame(
        PROTOCOL_VERSION,
        SidecarFrameKind::AudioFrame.code(),
        &payload,
    );

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::UnknownSampleFormat(3))
    );
}

#[test]
fn audio_metadata_rejects_zero_rate_and_channel_values() {
    let mut zero_rate = valid_audio_payload();
    zero_rate[40..44].copy_from_slice(&0_u32.to_be_bytes());
    let mut zero_channels = valid_audio_payload();
    zero_channels[44..46].copy_from_slice(&0_u16.to_be_bytes());

    assert_eq!(
        decode_audio_payload(&zero_rate),
        Err(SidecarCodecError::InvalidAudioMetadata(
            "PCM sample rate must be greater than zero"
        ))
    );
    assert_eq!(
        decode_audio_payload(&zero_channels),
        Err(SidecarCodecError::InvalidAudioMetadata(
            "PCM channels must be greater than zero"
        ))
    );
}

#[test]
fn audio_metadata_rejects_unaligned_pcm() {
    let mut payload = valid_audio_payload();
    payload.push(0);

    assert_eq!(
        decode_audio_payload(&payload),
        Err(SidecarCodecError::InvalidAudioMetadata(
            "PCM frame bytes were not sample aligned"
        ))
    );
}

#[test]
fn failure_payload_is_exactly_typed_and_content_free() {
    let frame = SidecarFrame::control(SidecarControl::Failure {
        session_id: SessionId::new(9),
        stage: RuntimeStage::SpeechRecognizer,
        code: SidecarFailureCode::PermissionDenied,
    });
    let encoded = encode_frame(&frame).unwrap();

    assert_eq!(
        &encoded[HEADER_BYTES..],
        br#"{"session_id":9,"stage":"speech_recognizer","code":"permission_denied"}"#
    );
    assert_eq!(decode_frame(&encoded).unwrap(), frame);
}

#[test]
fn failure_json_rejects_every_arbitrary_content_field() {
    let payloads = [
        br#"{"session_id":9,"stage":"speech_recognizer","code":"permission_denied","message":"private transcript"}"#.as_slice(),
        br#"{"session_id":9,"stage":"speech_recognizer","code":"permission_denied","text":"private transcript"}"#.as_slice(),
        br#"{"session_id":9,"stage":"speech_recognizer","code":"permission_denied","transcript":"private transcript"}"#.as_slice(),
        br#"{"session_id":9,"stage":"speech_recognizer","code":"permission_denied","content":"private transcript"}"#.as_slice(),
    ];

    for payload in payloads {
        let bytes = raw_frame(PROTOCOL_VERSION, SidecarFrameKind::Failure.code(), payload);
        assert_eq!(
            decode_frame(&bytes),
            Err(SidecarCodecError::InvalidControlJson)
        );
    }
}

#[test]
fn failure_json_rejects_unknown_string_code() {
    let bytes = raw_frame(
        PROTOCOL_VERSION,
        SidecarFrameKind::Failure.code(),
        br#"{"session_id":9,"stage":"speech_recognizer","code":"private transcript"}"#,
    );

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::InvalidControlJson)
    );
}

#[test]
fn control_events_round_trip_existing_voice_types() {
    let frames = [
        SidecarFrame::control(SidecarControl::VoiceActivity {
            session_id: SessionId::new(1),
            activity: VoiceActivity::SpeechStarted { at_ms: 10 },
        }),
        SidecarFrame::control(SidecarControl::VoiceActivity {
            session_id: SessionId::new(1),
            activity: VoiceActivity::SpeechContinued { at_ms: 20 },
        }),
        SidecarFrame::control(SidecarControl::VoiceActivity {
            session_id: SessionId::new(1),
            activity: VoiceActivity::SpeechEnded { at_ms: 30 },
        }),
        SidecarFrame::control(SidecarControl::TranscriptHypothesis {
            session_id: SessionId::new(1),
            hypothesis: RecognitionHypothesis::engine_final(2, "hello"),
        }),
    ];

    for frame in frames {
        let encoded = encode_frame(&frame).unwrap();
        assert_eq!(decode_frame(&encoded).unwrap(), frame);
    }
}

#[test]
fn a_hypothesis_whose_json_text_is_escaped_round_trips() {
    for text in [r#"say "hi" \ now"#, "first line\nsecond line"] {
        let frame = SidecarFrame::control(SidecarControl::TranscriptHypothesis {
            session_id: SessionId::new(1),
            hypothesis: RecognitionHypothesis::engine_final(2, text),
        });
        let encoded = encode_frame(&frame).unwrap();
        assert_eq!(decode_frame(&encoded), Ok(frame));
    }
}

#[test]
fn every_control_kind_round_trips_with_exact_identity_fields() {
    let controls = [
        SidecarControl::StartSession {
            session_id: SessionId::new(1),
            speech_start_ms: 200,
            final_silence_ms: 600,
        },
        SidecarControl::StartCapture {
            session_id: SessionId::new(1),
            operation_id: 1,
        },
        SidecarControl::FlushGeneration {
            session_id: SessionId::new(1),
            generation_id: GenerationId::new(2),
            operation_id: 3,
        },
        SidecarControl::Shutdown {
            session_id: SessionId::new(1),
        },
        SidecarControl::Ready {
            session_id: SessionId::new(1),
        },
        SidecarControl::PlaybackAccepted {
            session_id: SessionId::new(1),
            turn_id: TurnId::new(2),
            generation_id: GenerationId::new(2),
            utterance_id: UtteranceId::new(4),
            sequence: 5,
        },
        SidecarControl::PlaybackRendered {
            session_id: SessionId::new(1),
            turn_id: TurnId::new(2),
            generation_id: GenerationId::new(2),
            utterance_id: UtteranceId::new(4),
            sequence: 5,
        },
        SidecarControl::PlaybackFlushed {
            session_id: SessionId::new(1),
            generation_id: GenerationId::new(2),
            operation_id: 3,
        },
        SidecarControl::AudioDeviceStatus {
            session_id: SessionId::new(1),
            input_label: "MacBook Pro Microphone".to_owned(),
            output_label: "Speakers".to_owned(),
        },
        SidecarControl::Failure {
            session_id: SessionId::new(1),
            stage: RuntimeStage::AudioOutput,
            code: SidecarFailureCode::PlaybackFailed,
        },
        SidecarControl::ShutdownComplete {
            session_id: SessionId::new(1),
        },
    ];

    for control in controls {
        let frame = SidecarFrame::control(control);
        let encoded = encode_frame(&frame).unwrap();
        assert_eq!(decode_frame(&encoded).unwrap(), frame);
    }
}

#[test]
fn trailing_bytes_are_not_silently_accepted() {
    let mut bytes = raw_frame(
        PROTOCOL_VERSION,
        SidecarFrameKind::StartCapture.code(),
        br#"{"session_id":7}"#,
    );
    bytes.push(0);

    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::TrailingBytes(1))
    );
}

#[test]
#[ignore = "writes the immutable version-one cross-language fixtures once"]
fn write_version_one_fixtures() {
    let start_session = SidecarFrame::control(SidecarControl::StartSession {
        session_id: SessionId::new(7),
        speech_start_ms: 200,
        final_silence_ms: 600,
    });
    let transcript_partial = SidecarFrame::control(SidecarControl::TranscriptHypothesis {
        session_id: SessionId::new(7),
        hypothesis: RecognitionHypothesis::partial(3, "hel"),
    });
    let capture_controls = [
        (
            "start-capture.bin",
            SidecarControl::StartCapture {
                session_id: SessionId::new(7),
                operation_id: 1,
            },
        ),
        (
            "pause-capture.bin",
            SidecarControl::PauseCapture {
                session_id: SessionId::new(7),
                operation_id: 2,
            },
        ),
        (
            "resume-capture.bin",
            SidecarControl::ResumeCapture {
                session_id: SessionId::new(7),
                operation_id: 3,
            },
        ),
        (
            "capture-started.bin",
            SidecarControl::CaptureStarted {
                session_id: SessionId::new(7),
                operation_id: 1,
            },
        ),
        (
            "capture-paused.bin",
            SidecarControl::CapturePaused {
                session_id: SessionId::new(7),
                operation_id: 2,
            },
        ),
        (
            "capture-resumed.bin",
            SidecarControl::CaptureResumed {
                session_id: SessionId::new(7),
                operation_id: 3,
            },
        ),
    ];

    write_fixture(
        "control/start-session.bin",
        &encode_frame(&start_session).unwrap(),
    );
    write_fixture(
        "control/transcript-partial.bin",
        &encode_frame(&transcript_partial).unwrap(),
    );
    for (name, control) in capture_controls {
        write_fixture(
            &format!("control/{name}"),
            &encode_frame(&SidecarFrame::control(control)).unwrap(),
        );
    }
}

fn turn_audio_sample_frame() -> SidecarFrame {
    SidecarFrame::turn_audio(SidecarTurnAudioFrame {
        session_id: SessionId::new(7),
        segment_id: 4,
        final_segments: 1,
        playback_overlap: true,
        samples: vec![0, 1, -1, 32767, -32768],
    })
}

fn turn_audio_payload(sample_count: u32, final_segments: u16, flags: u16, bytes: usize) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&7_u64.to_be_bytes());
    payload.extend_from_slice(&4_u64.to_be_bytes());
    payload.extend_from_slice(&sample_count.to_be_bytes());
    payload.extend_from_slice(&final_segments.to_be_bytes());
    payload.extend_from_slice(&flags.to_be_bytes());
    payload.resize(TURN_AUDIO_METADATA_BYTES + bytes, 0);
    payload
}

fn turn_audio_raw(payload: &[u8]) -> Vec<u8> {
    raw_frame(
        TURN_AUDIO_PROTOCOL_VERSION,
        SidecarFrameKind::TurnAudio.code(),
        payload,
    )
}

#[test]
fn version_two_kind_code_and_limits_are_pinned() {
    assert_eq!(TURN_AUDIO_PROTOCOL_VERSION, 2);
    assert_eq!(PROTOCOL_VERSION, 1);
    assert_eq!(SidecarFrameKind::TurnAudio.code(), 0x800b);
    assert_eq!(MAX_TURN_AUDIO_PAYLOAD_BYTES, 320_024);
}

#[test]
fn turn_audio_fixture_round_trips_exactly() {
    let bytes: &[u8] =
        include_bytes!("../../../../tests/fixtures/voice-sidecar-v2/turn-audio/turn-audio.bin");
    let frame = turn_audio_sample_frame();

    assert_eq!(encode_frame(&frame).unwrap(), bytes);
    let decoded = decode_frame(bytes).unwrap();
    assert_eq!(decoded, frame);
    assert_eq!(decoded.version(), 2);
    let audio = decoded.as_turn_audio().unwrap();
    assert_eq!(audio.samples, [0, 1, -1, 32767, -32768]);
    assert!(audio.playback_overlap);
}

#[test]
fn version_two_control_fixtures_round_trip_exactly() {
    let start_session: &[u8] =
        include_bytes!("../../../../tests/fixtures/voice-sidecar-v2/control/start-session.bin");
    let frame = decode_frame(start_session).unwrap();
    assert_eq!(frame.version(), TURN_AUDIO_PROTOCOL_VERSION);
    assert_eq!(
        frame.as_control(),
        Some(&SidecarControl::StartSession {
            session_id: SessionId::new(7),
            speech_start_ms: 200,
            final_silence_ms: 700,
        })
    );
    assert_eq!(encode_frame(&frame).unwrap(), start_session);

    let transcript_final: &[u8] =
        include_bytes!("../../../../tests/fixtures/voice-sidecar-v2/control/transcript-final.bin");
    let frame = decode_frame(transcript_final).unwrap();
    assert_eq!(frame.version(), TURN_AUDIO_PROTOCOL_VERSION);
    assert_eq!(
        frame.as_control(),
        Some(&SidecarControl::TranscriptHypothesis {
            session_id: SessionId::new(7),
            hypothesis: RecognitionHypothesis::engine_final(4, "hello"),
        })
    );
    assert_eq!(encode_frame(&frame).unwrap(), transcript_final);
}

#[test]
fn turn_audio_is_not_a_version_one_frame() {
    let mut bytes = encode_frame(&turn_audio_sample_frame()).unwrap();
    bytes[0..2].copy_from_slice(&1_u16.to_be_bytes());
    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::UnknownKind(0x800b))
    );
    assert_eq!(
        encode_frame(&turn_audio_sample_frame().at_version(1)),
        Err(SidecarCodecError::UnknownKind(0x800b))
    );
}

#[test]
fn turn_audio_rejects_wrong_lengths_counts_and_flags() {
    let invalid = |bytes: Vec<u8>| {
        assert!(
            matches!(
                decode_frame(&turn_audio_raw(&bytes)),
                Err(SidecarCodecError::InvalidTurnAudio(_))
            ),
            "{bytes:?}"
        );
    };
    invalid(turn_audio_payload(0, 1, 0, 0));
    invalid(turn_audio_payload(2, 1, 0, 3));
    invalid(turn_audio_payload(2, 1, 0, 5));
    invalid(turn_audio_payload(2, 0, 0, 4));
    invalid(turn_audio_payload(2, 1, 0x0002, 4));
    invalid(turn_audio_payload(2, 1, 0x8001, 4));
    invalid(vec![0; TURN_AUDIO_METADATA_BYTES - 1]);

    let over = MAX_TURN_AUDIO_SAMPLES + 1;
    invalid(turn_audio_payload(
        u32::try_from(over).unwrap(),
        1,
        0,
        2 * MAX_TURN_AUDIO_SAMPLES,
    ));
    assert!(matches!(
        decode_frame(&turn_audio_raw(&turn_audio_payload(
            u32::try_from(over).unwrap(),
            1,
            0,
            2 * over,
        ))),
        Err(SidecarCodecError::PayloadTooLarge { .. })
    ));
    // A valid maximum-size frame still passes.
    let maximum = turn_audio_payload(
        u32::try_from(MAX_TURN_AUDIO_SAMPLES).unwrap(),
        1,
        0,
        2 * MAX_TURN_AUDIO_SAMPLES,
    );
    assert_eq!(maximum.len(), MAX_TURN_AUDIO_PAYLOAD_BYTES);
    assert!(decode_frame(&turn_audio_raw(&maximum)).is_ok());

    let encode_invalid = |frame: SidecarTurnAudioFrame| {
        assert!(matches!(
            encode_frame(&SidecarFrame::turn_audio(frame)),
            Err(SidecarCodecError::InvalidTurnAudio(_))
        ));
    };
    let base = SidecarTurnAudioFrame {
        session_id: SessionId::new(7),
        segment_id: 4,
        final_segments: 1,
        playback_overlap: false,
        samples: vec![1],
    };
    encode_invalid(SidecarTurnAudioFrame {
        samples: Vec::new(),
        ..base.clone()
    });
    encode_invalid(SidecarTurnAudioFrame {
        samples: vec![0; MAX_TURN_AUDIO_SAMPLES + 1],
        ..base.clone()
    });
    encode_invalid(SidecarTurnAudioFrame {
        final_segments: 0,
        ..base
    });
}

#[test]
fn every_version_one_control_round_trips_at_version_two() {
    let session_id = SessionId::new(1);
    let controls = [
        SidecarControl::StartSession {
            session_id,
            speech_start_ms: 200,
            final_silence_ms: 700,
        },
        SidecarControl::StartCapture {
            session_id,
            operation_id: 1,
        },
        SidecarControl::PauseCapture {
            session_id,
            operation_id: 2,
        },
        SidecarControl::ResumeCapture {
            session_id,
            operation_id: 3,
        },
        SidecarControl::FlushGeneration {
            session_id,
            generation_id: GenerationId::new(2),
            operation_id: 3,
        },
        SidecarControl::Shutdown { session_id },
        SidecarControl::Ready { session_id },
        SidecarControl::VoiceActivity {
            session_id,
            activity: VoiceActivity::SpeechStarted { at_ms: 1 },
        },
        SidecarControl::TranscriptHypothesis {
            session_id,
            hypothesis: RecognitionHypothesis::engine_final(4, "hello"),
        },
        SidecarControl::PlaybackAccepted {
            session_id,
            turn_id: TurnId::new(2),
            generation_id: GenerationId::new(2),
            utterance_id: UtteranceId::new(4),
            sequence: 5,
        },
        SidecarControl::PlaybackRendered {
            session_id,
            turn_id: TurnId::new(2),
            generation_id: GenerationId::new(2),
            utterance_id: UtteranceId::new(4),
            sequence: 5,
        },
        SidecarControl::PlaybackFlushed {
            session_id,
            generation_id: GenerationId::new(2),
            operation_id: 3,
        },
        SidecarControl::CaptureStarted {
            session_id,
            operation_id: 1,
        },
        SidecarControl::CapturePaused {
            session_id,
            operation_id: 2,
        },
        SidecarControl::CaptureResumed {
            session_id,
            operation_id: 3,
        },
        SidecarControl::AudioDeviceStatus {
            session_id,
            input_label: "Microphone".to_owned(),
            output_label: "Speakers".to_owned(),
        },
        SidecarControl::Failure {
            session_id,
            stage: RuntimeStage::AudioOutput,
            code: SidecarFailureCode::PlaybackFailed,
        },
        SidecarControl::ShutdownComplete { session_id },
    ];

    for control in controls {
        let v1 = SidecarFrame::control(control);
        let v2 = v1.clone().at_version(TURN_AUDIO_PROTOCOL_VERSION);
        let v1_bytes = encode_frame(&v1).unwrap();
        let v2_bytes = encode_frame(&v2).unwrap();
        assert_eq!(v2_bytes[0..2], 2_u16.to_be_bytes());
        assert_eq!(v2_bytes[2..], v1_bytes[2..]);
        let decoded = decode_frame(&v2_bytes).unwrap();
        assert_eq!(decoded, v2);
        assert_eq!(decoded.version(), 2);
    }
}

#[test]
fn version_three_is_rejected_explicitly() {
    let bytes = raw_frame(3, 0x0002, br#"{"session_id":7,"operation_id":1}"#);
    assert_eq!(
        decode_frame(&bytes),
        Err(SidecarCodecError::UnknownVersion(3))
    );
    assert_eq!(
        encode_frame(&turn_audio_sample_frame().at_version(3)),
        Err(SidecarCodecError::UnknownVersion(3))
    );
}

#[test]
#[ignore = "writes the immutable version-two cross-language fixtures once"]
fn write_version_two_fixtures() {
    let start_session = SidecarFrame::control(SidecarControl::StartSession {
        session_id: SessionId::new(7),
        speech_start_ms: 200,
        final_silence_ms: 700,
    })
    .at_version(TURN_AUDIO_PROTOCOL_VERSION);
    let transcript_final = SidecarFrame::control(SidecarControl::TranscriptHypothesis {
        session_id: SessionId::new(7),
        hypothesis: RecognitionHypothesis::engine_final(4, "hello"),
    })
    .at_version(TURN_AUDIO_PROTOCOL_VERSION);
    for (name, frame) in [
        ("control/start-session.bin", start_session),
        ("control/transcript-final.bin", transcript_final),
        ("turn-audio/turn-audio.bin", turn_audio_sample_frame()),
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(FIXTURE_ROOT_V2)
            .join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, encode_frame(&frame).unwrap()).unwrap();
    }
}

fn valid_audio_payload() -> Vec<u8> {
    let mut payload = Vec::with_capacity(AUDIO_METADATA_BYTES + 4);
    payload.extend_from_slice(&1_u64.to_be_bytes());
    payload.extend_from_slice(&2_u64.to_be_bytes());
    payload.extend_from_slice(&3_u64.to_be_bytes());
    payload.extend_from_slice(&4_u64.to_be_bytes());
    payload.extend_from_slice(&5_u64.to_be_bytes());
    payload.extend_from_slice(&24_000_u32.to_be_bytes());
    payload.extend_from_slice(&1_u16.to_be_bytes());
    payload.extend_from_slice(&1_u16.to_be_bytes());
    payload.extend_from_slice(&[0x00, 0x80, 0xff, 0x7f]);
    payload
}

fn raw_frame(version: u16, kind: u16, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER_BYTES + payload.len());
    bytes.extend_from_slice(&version.to_be_bytes());
    bytes.extend_from_slice(&kind.to_be_bytes());
    bytes.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

fn header(kind: SidecarFrameKind, payload_length: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER_BYTES);
    bytes.extend_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    bytes.extend_from_slice(&kind.code().to_be_bytes());
    bytes.extend_from_slice(&payload_length.to_be_bytes());
    bytes
}

fn write_fixture(relative: &str, bytes: &[u8]) {
    let path = fixture_path(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn fixture_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(FIXTURE_ROOT)
        .join(relative)
}

#[test]
fn formatting_turn_audio_never_prints_its_samples() {
    let frame = SidecarTurnAudioFrame {
        session_id: SessionId::new(7),
        segment_id: 4,
        final_segments: 1,
        playback_overlap: true,
        samples: vec![12_345, -23_456],
    };
    let rendered = format!(
        "{frame:?} {:?} {:#?}",
        SidecarFrame::turn_audio(frame.clone()),
        frame
    );
    assert!(!rendered.contains("12345"));
    assert!(!rendered.contains("23456"));
    assert!(rendered.contains("sample_count: 2"));
}
