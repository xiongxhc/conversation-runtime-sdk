use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde_json::json;

// The adapters crate's own generator, compiled in here rather than linked: the fake sidecar
// needs this one function and links no workspace crate, which keeps it small and quick to
// start.
#[path = "../../../../crates/model-adapters/src/synthetic_voice.rs"]
mod synthetic_voice;
use synthetic_voice::synthetic_voice;

const PROTOCOL_VERSION: u16 = 1;
const TURN_AUDIO_PROTOCOL_VERSION: u16 = 2;
const HEADER_BYTES: usize = 8;
const AUDIO_METADATA_BYTES: usize = 48;
const MAX_CONTROL_PAYLOAD_BYTES: usize = 65_536;

const START_SESSION: u16 = 0x0001;
const START_CAPTURE: u16 = 0x0002;
const FLUSH_GENERATION: u16 = 0x0003;
const SHUTDOWN: u16 = 0x0004;
const PAUSE_CAPTURE: u16 = 0x0005;
const RESUME_CAPTURE: u16 = 0x0006;
const AUDIO_FRAME: u16 = 0x0100;
const READY: u16 = 0x8001;
const VOICE_ACTIVITY: u16 = 0x8002;
const TRANSCRIPT_HYPOTHESIS: u16 = 0x8003;
const PLAYBACK_ACCEPTED: u16 = 0x8004;
const PLAYBACK_RENDERED: u16 = 0x8005;
const PLAYBACK_FLUSHED: u16 = 0x8006;
const CAPTURE_STARTED: u16 = 0x8007;
const CAPTURE_PAUSED: u16 = 0x8008;
const CAPTURE_RESUMED: u16 = 0x8009;
const TURN_AUDIO: u16 = 0x800b;
const FAILURE: u16 = 0x80fe;
const SHUTDOWN_COMPLETE: u16 = 0x80ff;

const SCENARIO_ENV: &str = "CONVERSATION_FAKE_VOICE_SIDECAR_SCENARIO";
const SPAWN_MARKER_ENV: &str = "CONVERSATION_FAKE_VOICE_SIDECAR_SPAWN_MARKER";
const PID_MARKER_ENV: &str = "CONVERSATION_FAKE_VOICE_SIDECAR_PID_MARKER";
const FLUSH_MARKER_ENV: &str = "CONVERSATION_FAKE_VOICE_SIDECAR_FLUSH_MARKER";
const SHUTDOWN_MARKER_ENV: &str = "CONVERSATION_FAKE_VOICE_SIDECAR_SHUTDOWN_MARKER";
const MEDIA_BLOCKED_MARKER_ENV: &str = "CONVERSATION_FAKE_VOICE_SIDECAR_MEDIA_BLOCKED_MARKER";
const DESCENDANT_PID_MARKER_ENV: &str = "CONVERSATION_FAKE_VOICE_SIDECAR_DESCENDANT_PID_MARKER";
const HELD_MARKER_ENV: &str = "CONVERSATION_FAKE_VOICE_SIDECAR_HELD_MARKER";
const INPUT_FLOOD_MARKER_ENV: &str = "CONVERSATION_FAKE_VOICE_SIDECAR_INPUT_FLOOD_MARKER";
const ORDER_MARKER_ENV: &str = "CONVERSATION_FAKE_VOICE_SIDECAR_ORDER_MARKER";
const PLAYBACK_MARKER_ENV: &str = "CONVERSATION_FAKE_VOICE_SIDECAR_PLAYBACK_MARKER";

/// The version stamped on `StartSession`; zero until it arrives. Every later
/// frame, read or written, carries it.
static SESSION_VERSION: AtomicU16 = AtomicU16::new(0);

fn main() {
    let result = run();
    if let Err(error) = result {
        eprintln!("fake-sidecar-error={error}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), String> {
    validate_arguments()?;
    let scenario =
        std::env::var(SCENARIO_ENV).map_err(|_| "missing deterministic scenario".to_owned())?;
    write_marker_from_env(SPAWN_MARKER_ENV, &format!("{}\n", std::process::id()), true)?;
    write_marker_from_env(PID_MARKER_ENV, &std::process::id().to_string(), false)?;

    spawn_stderr_descendant()?;
    if scenario == "crash" {
        eprintln!("fake-sidecar=crash");
        std::process::exit(17);
    }

    let media = File::open("/dev/fd/3").map_err(|error| {
        let descriptors = std::fs::read_dir("/dev/fd")
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .collect::<Vec<_>>();
        format!("failed to open inherited media descriptor: {error}; visible={descriptors:?}")
    })?;

    let (event_sender, event_receiver) = mpsc::channel();
    spawn_control_reader(
        event_sender.clone(),
        scenario == "slow-stdin",
        scenario == "version-one-only",
    );

    if scenario == "barge-in" {
        write_marker_from_env(MEDIA_BLOCKED_MARKER_ENV, "blocked", false)?;
        thread::spawn(move || {
            let _media = media;
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        });
    } else {
        spawn_media_reader(media, event_sender);
    }

    let mut stdout = io::stdout().lock();
    let mut session_id = None;
    let mut ready = false;
    let mut held_media = None;
    let mut held_media_released_on_capture = false;
    let mut late_old_ack_released = false;
    let mut reversed_media = Vec::new();
    let mut last_media = None;
    let mut held_flush = false;
    let mut late_flush = None;
    let mut media_count = 0_u64;
    let mut second_turn_sent = false;

    while let Ok(event) = event_receiver.recv() {
        match event {
            FakeEvent::Control(ControlFrame::StartSession { session }) => {
                session_id = Some(session);
                if scenario == "malformed-frame-before-ready" {
                    write_malformed_frame(&mut stdout)?;
                    return Ok(());
                }
                if scenario == "recognition-failure-before-ready" {
                    write_failure_frame(
                        &mut stdout,
                        session,
                        "speech_recognizer",
                        "recognition_failed",
                    )?;
                    write_json_frame(
                        &mut stdout,
                        VOICE_ACTIVITY,
                        json!({
                            "session_id": session,
                            "activity": "speech_started",
                            "at_ms": 10
                        }),
                    )?;
                    return Ok(());
                }
                if scenario == "permission-denied" {
                    write_failure_frame(
                        &mut stdout,
                        session,
                        "audio_capture",
                        "permission_denied",
                    )?;
                    return Ok(());
                }
                if scenario == "audio-output-failure-before-ready" {
                    write_failure_frame(&mut stdout, session, "audio_output", "permission_denied")?;
                    return Ok(());
                }
                write_json_frame(&mut stdout, READY, json!({ "session_id": session }))?;
                ready = true;
                if scenario == "blocked-stdout" {
                    write_header(&mut stdout, VOICE_ACTIVITY, MAX_CONTROL_PAYLOAD_BYTES)?;
                    stdout
                        .flush()
                        .map_err(|_| "failed to flush blocked stdout header".to_owned())?;
                    loop {
                        thread::sleep(Duration::from_secs(60));
                    }
                }
            }
            FakeEvent::Control(ControlFrame::StartCapture { session, operation }) if ready => {
                if scenario == "hold-start-capture-ack" {
                    write_marker_from_env(HELD_MARKER_ENV, "capture-start-held", false)?;
                    continue;
                }
                if scenario == "audio-capture-failure-before-capture-ack" {
                    write_failure_frame(
                        &mut stdout,
                        session,
                        "audio_capture",
                        "permission_denied",
                    )?;
                    return Ok(());
                }
                if scenario == "audio-output-failure-before-capture-ack" {
                    write_failure_frame(&mut stdout, session, "audio_output", "permission_denied")?;
                    return Ok(());
                }
                if scenario == "recognition-failure-before-capture-ack" {
                    write_failure_frame(
                        &mut stdout,
                        session,
                        "speech_recognizer",
                        "recognition_failed",
                    )?;
                    return Ok(());
                }
                if scenario == "malformed-frame" {
                    write_malformed_frame(&mut stdout)?;
                    return Ok(());
                }
                if scenario == "crash-before-capture-ack" {
                    eprintln!("fake-sidecar=crash-before-capture-ack");
                    std::process::exit(17);
                }
                if scenario == "delay-capture-acks" {
                    wait_for_marker_from_env(ORDER_MARKER_ENV, "release-start\n")?;
                }
                write_json_frame(
                    &mut stdout,
                    CAPTURE_STARTED,
                    json!({
                        "session_id": session,
                        "operation_id": operation
                    }),
                )?;
                if scenario == "release-held-media-on-capture" {
                    acknowledge_media(
                        &mut stdout,
                        held_media
                            .take()
                            .ok_or_else(|| "missing held media".to_owned())?,
                    )?;
                    held_media_released_on_capture = true;
                } else if scenario == "recognition-failure-nonfatal" {
                    write_json_frame(
                        &mut stdout,
                        FAILURE,
                        json!({
                            "session_id": session,
                            "stage": "speech_recognizer",
                            "code": "recognition_failed"
                        }),
                    )?;
                    write_json_frame(
                        &mut stdout,
                        VOICE_ACTIVITY,
                        json!({
                            "session_id": session,
                            "activity": "speech_started",
                            "at_ms": 10
                        }),
                    )?;
                } else if scenario == "recognition-failure-wrong-stage" {
                    write_json_frame(
                        &mut stdout,
                        FAILURE,
                        json!({
                            "session_id": session,
                            "stage": "voice_sidecar",
                            "code": "recognition_failed"
                        }),
                    )?;
                    write_json_frame(
                        &mut stdout,
                        VOICE_ACTIVITY,
                        json!({
                            "session_id": session + 1,
                            "activity": "speech_started",
                            "at_ms": 10
                        }),
                    )?;
                } else if scenario == "recognition-failure-wrong-session" {
                    write_json_frame(
                        &mut stdout,
                        FAILURE,
                        json!({
                            "session_id": session + 1,
                            "stage": "speech_recognizer",
                            "code": "recognition_failed"
                        }),
                    )?;
                } else if scenario == "partial-final"
                    || scenario.starts_with("partial-final-hold-")
                    || scenario == "partial-final-render-under-partial-pressure"
                    || turn_audio_samples(&scenario).is_some()
                {
                    write_json_frame(
                        &mut stdout,
                        VOICE_ACTIVITY,
                        json!({
                            "session_id": session,
                            "activity": "speech_started",
                            "at_ms": 10
                        }),
                    )?;
                    write_json_frame(
                        &mut stdout,
                        TRANSCRIPT_HYPOTHESIS,
                        json!({
                            "session_id": session,
                            "segment_id": 4,
                            "text": "hel",
                            "engine_final": false
                        }),
                    )?;
                    write_json_frame(
                        &mut stdout,
                        TRANSCRIPT_HYPOTHESIS,
                        json!({
                            "session_id": session,
                            "segment_id": 4,
                            "text": "hello",
                            "engine_final": true
                        }),
                    )?;
                    write_json_frame(
                        &mut stdout,
                        VOICE_ACTIVITY,
                        json!({
                            "session_id": session,
                            "activity": "speech_ended",
                            "at_ms": 20
                        }),
                    )?;
                    let samples = turn_audio_samples(&scenario)
                        .filter(|_| session_version() == TURN_AUDIO_PROTOCOL_VERSION);
                    if let Some(samples) = samples {
                        write_turn_audio_frame(
                            &mut stdout,
                            session_version(),
                            TurnAudio {
                                session,
                                segment: 4,
                                final_segments: 1,
                                playback_overlap: false,
                                samples: &samples,
                            },
                        )?;
                    }
                } else if scenario == "two-turns-one-audio" {
                    write_two_turns_one_audio(&mut stdout, session)?;
                } else if scenario == "two-turns-two-audio" {
                    // Two sidecar turns, each with its own one-segment audio, close enough
                    // together for the runtime to join them into one turn.
                    write_turn(&mut stdout, session, 0, "first", true)?;
                    write_turn(&mut stdout, session, 1, "second", true)?;
                } else if scenario == "one-sidecar-turn-two-runtime-turns" {
                    // The sidecar turn's first final; its second waits for the first
                    // answer's playback, so the runtime has already ended a turn on it.
                    write_speech(&mut stdout, session, 0, 1, "first")?;
                } else if scenario == "two-turns-one-audio-after-playback" {
                    // The second turn waits for the first answer's first playback frame, so
                    // the runtime sees two turns rather than one joined inside the
                    // final-silence window.
                    write_turn(&mut stdout, session, 0, "first", true)?;
                } else if scenario == "turn-audio-at-version-one" {
                    write_turn_audio_frame(
                        &mut stdout,
                        TURN_AUDIO_PROTOCOL_VERSION,
                        TurnAudio {
                            session,
                            segment: 4,
                            final_segments: 1,
                            playback_overlap: false,
                            samples: &[1000; 16_000],
                        },
                    )?;
                } else if scenario == "oversized-turn-audio" {
                    write_header(&mut stdout, TURN_AUDIO, 320_025)?;
                    stdout
                        .flush()
                        .map_err(|_| "failed to flush oversized turn audio header".to_owned())?;
                    loop {
                        thread::sleep(Duration::from_secs(60));
                    }
                } else if scenario == "barge-in" {
                    write_json_frame(
                        &mut stdout,
                        VOICE_ACTIVITY,
                        json!({
                            "session_id": session,
                            "activity": "speech_started",
                            "at_ms": 200
                        }),
                    )?;
                } else if scenario == "input-flood" {
                    write_json_frame(
                        &mut stdout,
                        VOICE_ACTIVITY,
                        json!({
                            "session_id": session,
                            "activity": "speech_started",
                            "at_ms": 300
                        }),
                    )?;
                    for index in 0..256 {
                        write_json_frame(
                            &mut stdout,
                            TRANSCRIPT_HYPOTHESIS,
                            json!({
                                "session_id": session,
                                "segment_id": 8,
                                "text": format!("partial-{index}"),
                                "engine_final": false
                            }),
                        )?;
                    }
                    write_json_frame(
                        &mut stdout,
                        TRANSCRIPT_HYPOTHESIS,
                        json!({
                            "session_id": session,
                            "segment_id": 8,
                            "text": "final",
                            "engine_final": true
                        }),
                    )?;
                    write_json_frame(
                        &mut stdout,
                        VOICE_ACTIVITY,
                        json!({
                            "session_id": session,
                            "activity": "speech_ended",
                            "at_ms": 400
                        }),
                    )?;
                    write_marker_from_env(INPUT_FLOOD_MARKER_ENV, "flooded", false)?;
                }
            }
            FakeEvent::Control(ControlFrame::PauseCapture { session, operation }) if ready => {
                if scenario == "hold-pause-ack" {
                    write_marker_from_env(HELD_MARKER_ENV, "pause-held", false)?;
                    continue;
                }
                if scenario == "delay-capture-acks" {
                    wait_for_marker_from_env(ORDER_MARKER_ENV, "release-pause\n")?;
                }
                let acknowledged_operation = if scenario == "wrong-pause-operation" {
                    operation.saturating_add(1)
                } else {
                    operation
                };
                write_json_frame(
                    &mut stdout,
                    CAPTURE_PAUSED,
                    json!({
                        "session_id": if scenario == "wrong-pause-session" {
                            session.saturating_add(1)
                        } else {
                            session
                        },
                        "operation_id": acknowledged_operation
                    }),
                )?;
            }
            FakeEvent::Control(ControlFrame::ResumeCapture { session, operation }) if ready => {
                write_json_frame(
                    &mut stdout,
                    CAPTURE_RESUMED,
                    json!({
                        "session_id": session,
                        "operation_id": operation
                    }),
                )?;
            }
            FakeEvent::Control(ControlFrame::FlushGeneration {
                session,
                generation,
                operation,
            }) if ready => {
                if matches!(
                    scenario.as_str(),
                    "hold-first-flush-ack" | "late-first-flush-ack"
                ) && !held_flush
                {
                    held_flush = true;
                    late_flush = Some((generation, operation));
                    write_marker_from_env(HELD_MARKER_ENV, "flush-held", false)?;
                    continue;
                }
                match scenario.as_str() {
                    "accepted-before-flush-ack" => {
                        write_media_event(
                            &mut stdout,
                            PLAYBACK_ACCEPTED,
                            last_media.ok_or_else(|| "missing raced media".to_owned())?,
                        )?;
                    }
                    "rendered-before-flush-ack" => {
                        write_media_event(
                            &mut stdout,
                            PLAYBACK_RENDERED,
                            last_media.ok_or_else(|| "missing raced media".to_owned())?,
                        )?;
                    }
                    _ => {}
                }
                if scenario == "shutdown-order" {
                    wait_for_marker_from_env(ORDER_MARKER_ENV, "media-closed\n")?;
                }
                write_marker_from_env(
                    FLUSH_MARKER_ENV,
                    &format!("{session}:{generation}\n"),
                    true,
                )?;
                write_marker_from_env(ORDER_MARKER_ENV, "flush\n", true)?;
                write_json_frame(
                    &mut stdout,
                    PLAYBACK_FLUSHED,
                    json!({
                        "session_id": session,
                        "generation_id": generation,
                        "operation_id": operation
                    }),
                )?;
                match scenario.as_str() {
                    "late-first-flush-ack" => {
                        if let Some((generation, operation)) = late_flush.take() {
                            write_json_frame(
                                &mut stdout,
                                PLAYBACK_FLUSHED,
                                json!({
                                    "session_id": session,
                                    "generation_id": generation,
                                    "operation_id": operation
                                }),
                            )?;
                        }
                    }
                    "stale-accepted-after-flush" => {
                        write_media_event(
                            &mut stdout,
                            PLAYBACK_ACCEPTED,
                            last_media.ok_or_else(|| "missing stale media".to_owned())?,
                        )?;
                    }
                    "stale-rendered-after-flush" => {
                        write_media_event(
                            &mut stdout,
                            PLAYBACK_RENDERED,
                            last_media.ok_or_else(|| "missing stale media".to_owned())?,
                        )?;
                    }
                    "stale-flushed-after-flush" => {
                        write_json_frame(
                            &mut stdout,
                            PLAYBACK_FLUSHED,
                            json!({
                                "session_id": session,
                                "generation_id": generation,
                                "operation_id": operation
                            }),
                        )?;
                    }
                    _ => {}
                }
            }
            FakeEvent::Control(ControlFrame::Shutdown { session }) if ready => {
                write_marker_from_env(ORDER_MARKER_ENV, "shutdown\n", true)?;
                write_marker_from_env(SHUTDOWN_MARKER_ENV, &session.to_string(), false)?;
                write_json_frame(
                    &mut stdout,
                    SHUTDOWN_COMPLETE,
                    json!({ "session_id": session }),
                )?;
                return Ok(());
            }
            FakeEvent::Audio(identity) if ready => {
                last_media = Some(identity);
                media_count = media_count.saturating_add(1);
                match scenario.as_str() {
                    "reverse-acknowledgements" => {
                        reversed_media.push(identity);
                        if reversed_media.len() == 2 {
                            acknowledge_media(&mut stdout, reversed_media[1])?;
                            thread::sleep(Duration::from_millis(100));
                            acknowledge_media(&mut stdout, reversed_media[0])?;
                        }
                    }
                    "hold-first-media-ack" | "partial-final-hold-first-media-ack"
                        if held_media.is_none() =>
                    {
                        held_media = Some(identity);
                        write_marker_from_env(HELD_MARKER_ENV, "media-held", false)?;
                    }
                    "partial-final-hold-second-media-ack" if media_count == 1 => {
                        acknowledge_media(&mut stdout, identity)?;
                        write_marker_from_env(PLAYBACK_MARKER_ENV, "rendered", false)?;
                    }
                    "partial-final-hold-second-media-ack" if media_count == 2 => {
                        held_media = Some(identity);
                        write_marker_from_env(HELD_MARKER_ENV, "media-held", false)?;
                    }
                    "release-held-media-on-capture" if !held_media_released_on_capture => {
                        held_media = Some(identity);
                        write_marker_from_env(HELD_MARKER_ENV, "media-held\n", true)?;
                    }
                    "late-old-ack-on-next-media" if !late_old_ack_released => {
                        if held_media.is_some() {
                            acknowledge_media(
                                &mut stdout,
                                held_media
                                    .take()
                                    .ok_or_else(|| "missing held media".to_owned())?,
                            )?;
                            acknowledge_media(&mut stdout, identity)?;
                            late_old_ack_released = true;
                            continue;
                        }
                        held_media = Some(identity);
                        write_marker_from_env(HELD_MARKER_ENV, "media-held\n", true)?;
                    }
                    "late-old-ack-on-next-media" => {
                        acknowledge_media(&mut stdout, identity)?;
                    }
                    "withhold-media-acks" => {
                        write_marker_from_env(
                            HELD_MARKER_ENV,
                            &format!("{}\n", identity.sequence),
                            true,
                        )?;
                    }
                    "accepted-before-flush-ack" if media_count == 1 => {
                        write_marker_from_env(HELD_MARKER_ENV, "media-held", false)?;
                    }
                    "rendered-before-flush-ack"
                    | "stale-accepted-after-flush"
                    | "stale-rendered-after-flush"
                    | "stale-flushed-after-flush" => {
                        write_media_event(&mut stdout, PLAYBACK_ACCEPTED, identity)?;
                    }
                    "stale-generation" => {
                        let stale = MediaFrame {
                            generation: identity.generation.saturating_sub(1),
                            ..identity
                        };
                        write_media_event(&mut stdout, PLAYBACK_ACCEPTED, stale)?;
                    }
                    "partial-final-render-under-partial-pressure" => {
                        write_media_event(&mut stdout, PLAYBACK_ACCEPTED, identity)?;
                        let mut burst = Vec::new();
                        write_json_frame(
                            &mut burst,
                            TRANSCRIPT_HYPOTHESIS,
                            json!({
                                "session_id": identity.session,
                                "segment_id": 9,
                                "text": "pressure-0",
                                "engine_final": false
                            }),
                        )?;
                        write_media_event(&mut burst, PLAYBACK_RENDERED, identity)?;
                        for index in 1..32 {
                            write_json_frame(
                                &mut burst,
                                TRANSCRIPT_HYPOTHESIS,
                                json!({
                                    "session_id": identity.session,
                                    "segment_id": 9,
                                    "text": format!("pressure-{index}"),
                                    "engine_final": false
                                }),
                            )?;
                        }
                        stdout
                            .write_all(&burst)
                            .map_err(|_| "failed to write partial pressure burst".to_owned())?;
                        stdout
                            .flush()
                            .map_err(|_| "failed to flush partial pressure burst".to_owned())?;
                    }
                    // The second turn starts while the first answer's audio is still
                    // unacknowledged, so the first answer is always interrupted by it.
                    "two-turns-one-audio-after-playback" if !second_turn_sent => {
                        write_turn(&mut stdout, identity.session, 1, "second", false)?;
                        acknowledge_media(&mut stdout, identity)?;
                        second_turn_sent = true;
                    }
                    // Once the first answer has played, the same sidecar turn goes on: a
                    // second final, then audio covering both segments.
                    "one-sidecar-turn-two-runtime-turns" if !second_turn_sent => {
                        acknowledge_media(&mut stdout, identity)?;
                        write_speech(&mut stdout, identity.session, 1, 2, "second")?;
                        write_audio_for(&mut stdout, identity.session, 2, 2)?;
                        second_turn_sent = true;
                    }
                    _ => acknowledge_media(&mut stdout, identity)?,
                }
            }
            FakeEvent::Control(ControlFrame::Unexpected)
            | FakeEvent::Control(_)
            | FakeEvent::Audio(_) => return Err("unexpected fake-sidecar input".to_owned()),
            FakeEvent::Eof => return Ok(()),
            FakeEvent::ReadFailed => return Err("failed to read parent frame".to_owned()),
        }
    }

    if session_id.is_some() {
        Ok(())
    } else {
        Err("control channel closed before session start".to_owned())
    }
}

fn validate_arguments() -> Result<(), String> {
    let mut arguments = std::env::args_os().skip(1);
    let mut model_path = None;
    let mut device = None;
    let mut download = None;

    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--model-path") => model_path = arguments.next().map(PathBuf::from),
            Some("--device") => device = arguments.next(),
            Some("--download") => download = arguments.next(),
            _ => return Err("unsupported fake-sidecar argument".to_owned()),
        }
    }

    let model_path = model_path.ok_or_else(|| "missing model path".to_owned())?;
    if !model_path.is_absolute() {
        return Err("model path was not absolute".to_owned());
    }
    if device.as_deref() != Some(std::ffi::OsStr::new("system-default")) {
        return Err("device was not system-default".to_owned());
    }
    if download.as_deref() != Some(std::ffi::OsStr::new("false")) {
        return Err("download was not disabled".to_owned());
    }
    Ok(())
}

fn spawn_control_reader(
    sender: mpsc::Sender<FakeEvent>,
    stop_after_start: bool,
    version_one_only: bool,
) {
    thread::spawn(move || {
        let mut stdin = BufReader::new(io::stdin());
        loop {
            match read_frame(&mut stdin, version_one_only) {
                Ok(Some((kind, payload))) => {
                    let control =
                        decode_control(kind, &payload).unwrap_or(ControlFrame::Unexpected);
                    let stop =
                        stop_after_start && matches!(control, ControlFrame::StartSession { .. });
                    if sender.send(FakeEvent::Control(control)).is_err() {
                        return;
                    }
                    if stop {
                        let _ =
                            write_marker_from_env(HELD_MARKER_ENV, "control-reader-held", false);
                        loop {
                            thread::sleep(Duration::from_secs(60));
                        }
                    }
                }
                Ok(None) => {
                    let _ = sender.send(FakeEvent::Eof);
                    return;
                }
                Err(_) => {
                    let _ = sender.send(FakeEvent::ReadFailed);
                    return;
                }
            }
        }
    });
}

fn spawn_media_reader(media: File, sender: mpsc::Sender<FakeEvent>) {
    thread::spawn(move || {
        let mut media = BufReader::new(media);
        loop {
            match read_frame(&mut media, false) {
                Ok(Some((AUDIO_FRAME, payload))) if payload.len() >= AUDIO_METADATA_BYTES => {
                    let identity = MediaFrame {
                        session: read_u64(&payload, 0),
                        turn: read_u64(&payload, 8),
                        generation: read_u64(&payload, 16),
                        utterance: read_u64(&payload, 24),
                        sequence: read_u64(&payload, 32),
                    };
                    if sender.send(FakeEvent::Audio(identity)).is_err() {
                        return;
                    }
                }
                Ok(None) => {
                    let _ = write_marker_from_env(ORDER_MARKER_ENV, "media-closed\n", true);
                    return;
                }
                Ok(Some(_)) | Err(_) => {
                    let _ = sender.send(FakeEvent::ReadFailed);
                    return;
                }
            }
        }
    });
}

/// Reads one frame. The first frame of the session (`StartSession`) may be at
/// version 1 or 2, or only 1 for a sidecar built before version 2; it fixes the
/// session's version, and every later frame must carry it.
fn read_frame(
    reader: &mut impl Read,
    version_one_only: bool,
) -> io::Result<Option<(u16, Vec<u8>)>> {
    let mut header = [0_u8; HEADER_BYTES];
    let first = reader.read(&mut header[..1])?;
    if first == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut header[1..])?;
    let version = u16::from_be_bytes([header[0], header[1]]);
    let accepted = match SESSION_VERSION.load(Ordering::SeqCst) {
        0 if version_one_only => version == PROTOCOL_VERSION,
        0 => {
            let supported = version == PROTOCOL_VERSION || version == TURN_AUDIO_PROTOCOL_VERSION;
            if supported {
                SESSION_VERSION.store(version, Ordering::SeqCst);
            }
            supported
        }
        session => version == session,
    };
    if !accepted {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected protocol version",
        ));
    }
    let kind = u16::from_be_bytes([header[2], header[3]]);
    let length = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
    let length = usize::try_from(length)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid payload length"))?;
    if length > MAX_CONTROL_PAYLOAD_BYTES + AUDIO_METADATA_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "payload exceeded fake limit",
        ));
    }
    let mut payload = vec![0_u8; length];
    reader.read_exact(&mut payload)?;
    Ok(Some((kind, payload)))
}

fn decode_control(kind: u16, payload: &[u8]) -> Option<ControlFrame> {
    let value: serde_json::Value = serde_json::from_slice(payload).ok()?;
    let session = value.get("session_id")?.as_u64()?;
    match kind {
        START_SESSION => Some(ControlFrame::StartSession { session }),
        START_CAPTURE => Some(ControlFrame::StartCapture {
            session,
            operation: value.get("operation_id")?.as_u64()?,
        }),
        PAUSE_CAPTURE => Some(ControlFrame::PauseCapture {
            session,
            operation: value.get("operation_id")?.as_u64()?,
        }),
        RESUME_CAPTURE => Some(ControlFrame::ResumeCapture {
            session,
            operation: value.get("operation_id")?.as_u64()?,
        }),
        FLUSH_GENERATION => Some(ControlFrame::FlushGeneration {
            session,
            generation: value.get("generation_id")?.as_u64()?,
            operation: value.get("operation_id")?.as_u64()?,
        }),
        SHUTDOWN => Some(ControlFrame::Shutdown { session }),
        _ => Some(ControlFrame::Unexpected),
    }
}

fn write_json_frame(
    writer: &mut impl Write,
    kind: u16,
    value: serde_json::Value,
) -> Result<(), String> {
    let payload =
        serde_json::to_vec(&value).map_err(|_| "failed to encode fake frame".to_owned())?;
    write_header(writer, kind, payload.len())?;
    writer
        .write_all(&payload)
        .map_err(|_| "failed to write fake frame payload".to_owned())?;
    writer
        .flush()
        .map_err(|_| "failed to flush fake frame".to_owned())
}

fn write_failure_frame(
    writer: &mut impl Write,
    session_id: u64,
    stage: &str,
    code: &str,
) -> Result<(), String> {
    write_json_frame(
        writer,
        FAILURE,
        json!({
            "session_id": session_id,
            "stage": stage,
            "code": code
        }),
    )
}

fn write_malformed_frame(writer: &mut impl Write) -> Result<(), String> {
    writer
        .write_all(&[0, 2, 0, 1, 0, 0, 0, 0])
        .map_err(|_| "failed to write malformed frame".to_owned())?;
    writer
        .flush()
        .map_err(|_| "failed to flush malformed frame".to_owned())
}

fn acknowledge_media(writer: &mut impl Write, identity: MediaFrame) -> Result<(), String> {
    write_media_event(writer, PLAYBACK_ACCEPTED, identity)?;
    write_media_event(writer, PLAYBACK_RENDERED, identity)
}

fn write_media_event(
    writer: &mut impl Write,
    kind: u16,
    identity: MediaFrame,
) -> Result<(), String> {
    write_json_frame(
        writer,
        kind,
        json!({
            "session_id": identity.session,
            "turn_id": identity.turn,
            "generation_id": identity.generation,
            "utterance_id": identity.utterance,
            "sequence": identity.sequence
        }),
    )
}

fn session_version() -> u16 {
    match SESSION_VERSION.load(Ordering::SeqCst) {
        0 => PROTOCOL_VERSION,
        version => version,
    }
}

fn write_header(writer: &mut impl Write, kind: u16, length: usize) -> Result<(), String> {
    write_header_at(writer, session_version(), kind, length)
}

fn write_header_at(
    writer: &mut impl Write,
    version: u16,
    kind: u16,
    length: usize,
) -> Result<(), String> {
    let length = u32::try_from(length).map_err(|_| "fake payload length overflowed".to_owned())?;
    writer
        .write_all(&version.to_be_bytes())
        .and_then(|()| writer.write_all(&kind.to_be_bytes()))
        .and_then(|()| writer.write_all(&length.to_be_bytes()))
        .map_err(|_| "failed to write fake frame header".to_owned())
}

/// The turn audio a `turn-audio` scenario ends its one turn with: a constant level, or 2 s of
/// a generated voice.
fn turn_audio_samples(scenario: &str) -> Option<Vec<i16>> {
    let generated = |tone_hz| {
        synthetic_voice(tone_hz, 16_000, 32_000, 5)
            .iter()
            .map(|&sample| (sample * 32_767.0).round() as i16)
            .collect()
    };
    match scenario {
        "turn-audio" => Some(vec![1000; 16_000]),
        "turn-audio-generated" => Some(generated(300.0)),
        "turn-audio-generated-other" => Some(generated(3000.0)),
        _ => None,
    }
}

struct TurnAudio<'a> {
    session: u64,
    segment: u64,
    final_segments: u16,
    playback_overlap: bool,
    samples: &'a [i16],
}

fn write_turn_audio_frame(
    writer: &mut impl Write,
    version: u16,
    audio: TurnAudio<'_>,
) -> Result<(), String> {
    let sample_count = u32::try_from(audio.samples.len())
        .map_err(|_| "fake sample count overflowed".to_owned())?;
    let mut payload = Vec::with_capacity(24 + 2 * audio.samples.len());
    payload.extend_from_slice(&audio.session.to_be_bytes());
    payload.extend_from_slice(&audio.segment.to_be_bytes());
    payload.extend_from_slice(&sample_count.to_be_bytes());
    payload.extend_from_slice(&audio.final_segments.to_be_bytes());
    payload.extend_from_slice(&u16::from(audio.playback_overlap).to_be_bytes());
    for sample in audio.samples {
        payload.extend_from_slice(&sample.to_le_bytes());
    }
    write_header_at(writer, version, TURN_AUDIO, payload.len())?;
    writer
        .write_all(&payload)
        .map_err(|_| "failed to write fake turn audio".to_owned())?;
    writer
        .flush()
        .map_err(|_| "failed to flush fake turn audio".to_owned())
}

/// Two turns whose segment ids both restart at 1: only the first has audio,
/// and only in a version 2 session.
fn write_two_turns_one_audio(writer: &mut impl Write, session: u64) -> Result<(), String> {
    write_turn(writer, session, 0, "first", true)?;
    write_turn(writer, session, 1, "second", false)
}

/// One sidecar turn whose only final is segment 1, followed at version 2 by its audio when
/// `with_audio`.
fn write_turn(
    writer: &mut impl Write,
    session: u64,
    turn: u64,
    text: &str,
    with_audio: bool,
) -> Result<(), String> {
    write_speech(writer, session, turn, 1, text)?;
    if with_audio {
        write_audio_for(writer, session, 1, 1)?;
    }
    Ok(())
}

/// One stretch of speech, the `turn`-th of the session by its timing, whose final is sidecar
/// segment `segment`.
fn write_speech(
    writer: &mut impl Write,
    session: u64,
    turn: u64,
    segment: u64,
    text: &str,
) -> Result<(), String> {
    write_json_frame(
        writer,
        VOICE_ACTIVITY,
        json!({
            "session_id": session,
            "activity": "speech_started",
            "at_ms": 10 + turn * 100
        }),
    )?;
    write_json_frame(
        writer,
        TRANSCRIPT_HYPOTHESIS,
        json!({
            "session_id": session,
            "segment_id": segment,
            "text": text,
            "engine_final": true
        }),
    )?;
    write_json_frame(
        writer,
        VOICE_ACTIVITY,
        json!({
            "session_id": session,
            "activity": "speech_ended",
            "at_ms": 20 + turn * 100
        }),
    )
}

/// At version 2, the audio that ends a sidecar turn whose last final is `segment`.
fn write_audio_for(
    writer: &mut impl Write,
    session: u64,
    segment: u64,
    final_segments: u16,
) -> Result<(), String> {
    if session_version() != TURN_AUDIO_PROTOCOL_VERSION {
        return Ok(());
    }
    write_turn_audio_frame(
        writer,
        session_version(),
        TurnAudio {
            session,
            segment,
            final_segments,
            playback_overlap: false,
            samples: &[1000; 16_000],
        },
    )
}

fn read_u64(payload: &[u8], offset: usize) -> u64 {
    u64::from_be_bytes(payload[offset..offset + 8].try_into().expect("eight bytes"))
}

fn write_marker_from_env(name: &str, contents: &str, append: bool) -> Result<(), String> {
    let Some(value) = std::env::var_os(name) else {
        return Ok(());
    };
    let path = PathBuf::from(value);
    require_absolute(&path)?;
    let mut options = OpenOptions::new();
    options.create(true).write(true);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    let mut marker = options
        .open(path)
        .map_err(|_| "failed to open marker".to_owned())?;
    marker
        .write_all(contents.as_bytes())
        .map_err(|_| "failed to write marker".to_owned())
}

fn wait_for_marker_from_env(name: &str, expected: &str) -> Result<(), String> {
    let Some(value) = std::env::var_os(name) else {
        return Err("missing order marker".to_owned());
    };
    let path = PathBuf::from(value);
    require_absolute(&path)?;
    for _ in 0..3_000 {
        if std::fs::read_to_string(&path)
            .unwrap_or_default()
            .contains(expected)
        {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err("order marker did not record the expected event".to_owned())
}

fn spawn_stderr_descendant() -> Result<(), String> {
    let Some(value) = std::env::var_os(DESCENDANT_PID_MARKER_ENV) else {
        return Ok(());
    };
    let marker = PathBuf::from(value);
    require_absolute(&marker)?;
    let descendant = Command::new("/bin/sleep")
        .arg("120")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|_| "failed to spawn stderr descendant".to_owned())?;
    std::fs::write(marker, descendant.id().to_string())
        .map_err(|_| "failed to write descendant PID".to_owned())
}

fn require_absolute(path: &Path) -> Result<(), String> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err("marker path was not absolute".to_owned())
    }
}

enum FakeEvent {
    Control(ControlFrame),
    Audio(MediaFrame),
    Eof,
    ReadFailed,
}

enum ControlFrame {
    StartSession {
        session: u64,
    },
    StartCapture {
        session: u64,
        operation: u64,
    },
    PauseCapture {
        session: u64,
        operation: u64,
    },
    ResumeCapture {
        session: u64,
        operation: u64,
    },
    FlushGeneration {
        session: u64,
        generation: u64,
        operation: u64,
    },
    Shutdown {
        session: u64,
    },
    Unexpected,
}

#[derive(Clone, Copy)]
struct MediaFrame {
    session: u64,
    turn: u64,
    generation: u64,
    utterance: u64,
    sequence: u64,
}
