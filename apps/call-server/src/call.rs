//! One call, from a redeemed ticket to the last released resource.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use conversation_model_adapters::{
    AudioFrame, CaptureEvent, ClipSpeechRecognizer, OpenAiCompatibleStreamingSpeechSynthesizer,
    PcmFormat, PcmSampleFormat, PlaybackReceipt, CLIP_RECOGNITION_SAMPLE_RATE_HZ,
};
use conversation_protocol::{
    ComponentDescriptor, ComponentKind, ConversationMode, ExecutionLocation, GenerationId,
    PersonaProfile, PrivacyMode, RecoveryDisposition, ResponseControls, RuntimeError, RuntimeEvent,
    RuntimeStage, SessionId, TurnId, UtteranceId, VoiceActivity, VoiceSessionEvent,
    VoiceSessionPolicy,
};
use conversation_runtime::{
    ConversationContext, ConversationQualityController, VoiceSessionAdapters,
    VoiceSessionEventStream, VoiceSessionRuntime,
};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::agent::AgentModel;
use crate::config::CallServerConfig;
use crate::link::BrowserLink;
use crate::tickets::CallGrant;
use crate::voice_io::{BrowserMicrophone, BrowserVoiceIo};
use crate::wire::{
    AnswerOutcome, CallState, ClientMessage, EndReason, Outbound, ProblemCode, ServerMessage,
    MAX_AUDIO_MESSAGE_BYTES, MAX_TEXT_MESSAGE_BYTES,
};

const OUTBOUND_CAPACITY: usize = 256;
/// Two seconds of 20 ms messages.
const MICROPHONE_CAPACITY: usize = 100;
const RECEIPT_CAPACITY: usize = 256;
const PING_INTERVAL: Duration = Duration::from_secs(15);
const NETWORK_TIMEOUT: Duration = Duration::from_secs(35);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
/// A live microphone cannot be ahead of the clock. This much is allowed for uneven delivery.
const MAX_AUDIO_LEAD: Duration = Duration::from_secs(2);
const SESSION: SessionId = SessionId::new(1);

pub(crate) struct CallSummary {
    pub(crate) reason: EndReason,
    pub(crate) turns: u64,
}

pub(crate) async fn run_call(
    socket: WebSocket,
    grant: CallGrant,
    config: &CallServerConfig,
    client: reqwest::Client,
    stopping: CancellationToken,
) -> CallSummary {
    let (sink, stream) = socket.split();
    let (outbound, messages) = mpsc::channel(OUTBOUND_CAPACITY);
    let writer_gone = CancellationToken::new();
    let writer = tokio::spawn(write(sink, messages, writer_gone.clone().drop_guard()));

    let link = Arc::new(BrowserLink::new(outbound.clone()));
    let agent = Arc::new(AgentModel::new(
        client,
        config.agent.clone(),
        grant.agent,
        outbound.clone(),
    ));
    let (audio, microphone) = mpsc::channel(MICROPHONE_CAPACITY);
    let (receipts, receipts_receiver) = mpsc::channel(RECEIPT_CAPACITY);
    let runtime = VoiceSessionRuntime::new(
        ConversationContext::new(ConversationQualityController::new(
            PersonaProfile::default(),
            ResponseControls::default(),
            ConversationMode::DirectAnswer,
        )),
        VoiceSessionAdapters::new(
            Arc::new(BrowserVoiceIo::new(
                Arc::clone(&link),
                Arc::new(ClipSpeechRecognizer::new(
                    config.recognition.clone(),
                    Arc::new(BrowserMicrophone::new(microphone)),
                )),
                receipts_receiver,
            )),
            Arc::clone(&agent) as _,
            Arc::new(OpenAiCompatibleStreamingSpeechSynthesizer::new(
                config.speech.clone(),
            )),
        )
        .with_speech_by_sentence(),
    );

    let mut call = Call {
        outbound,
        link,
        audio,
        receipts,
        lost_audio: false,
        muted: false,
        audio_time: Duration::ZERO,
        started: Instant::now(),
        last_heard: Instant::now(),
        last_active: Instant::now(),
        hearing: false,
        answering: None,
        closed_turn: 0,
        turns: 0,
        shown: None,
    };
    let reason = match start(&runtime, config).await {
        Ok(mut events) => {
            let reason = call
                .converse(
                    grant.call_id,
                    stream,
                    &mut events,
                    config,
                    &writer_gone,
                    stopping,
                )
                .await;
            stop(&runtime, events).await;
            reason
        }
        Err(_) => EndReason::Failed,
    };
    drop(runtime);
    agent.close().await;

    call.send(ServerMessage::Ended { reason }).await;
    let turns = call.turns;
    // The writer ends when the last sender is gone.
    drop(call);
    drop(agent);
    let _ = writer.await;
    CallSummary { reason, turns }
}

async fn start(
    runtime: &VoiceSessionRuntime,
    config: &CallServerConfig,
) -> Result<VoiceSessionEventStream, RuntimeError> {
    let component =
        |kind, provider: &str| ComponentDescriptor::new(kind, provider, ExecutionLocation::Remote);
    let policy = VoiceSessionPolicy::new(
        SESSION,
        PrivacyMode::Cloud,
        config.speech_start_ms,
        config.final_silence_ms,
        [
            component(ComponentKind::SpeechRecognition, "configured-recognition"),
            component(ComponentKind::LanguageModel, "configured-agent"),
            component(ComponentKind::SpeechSynthesis, "configured-speech"),
            component(ComponentKind::AudioIo, "browser"),
        ],
    )?;
    runtime.start(policy).await
}

/// Ends the voice session. Its events must keep being read, or it could wait on a full channel.
async fn stop(runtime: &VoiceSessionRuntime, mut events: VoiceSessionEventStream) {
    let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, async {
        tokio::join!(runtime.shutdown(), async {
            while events.recv().await.is_some() {}
        })
    })
    .await;
}

struct Call {
    outbound: mpsc::Sender<Outbound>,
    link: Arc<BrowserLink>,
    audio: mpsc::Sender<Result<CaptureEvent, conversation_model_adapters::AdapterError>>,
    receipts: mpsc::Sender<PlaybackReceipt>,
    /// Audio was dropped because the recogniser was behind; it must be told before it hears more.
    lost_audio: bool,
    muted: bool,
    audio_time: Duration,
    started: Instant,
    last_heard: Instant,
    last_active: Instant,
    hearing: bool,
    answering: Option<TurnId>,
    /// Turns up to this one have ended for the browser; anything late about them is dropped.
    closed_turn: u64,
    turns: u64,
    shown: Option<CallState>,
}

impl Call {
    async fn converse(
        &mut self,
        call_id: String,
        mut stream: SplitStream<WebSocket>,
        events: &mut VoiceSessionEventStream,
        config: &CallServerConfig,
        writer_gone: &CancellationToken,
        stopping: CancellationToken,
    ) -> EndReason {
        self.send(ServerMessage::Ready {
            call_id,
            capture_rate: CLIP_RECOGNITION_SAMPLE_RATE_HZ,
        })
        .await;
        self.started = Instant::now();
        let mut ping = tokio::time::interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
        loop {
            self.show_state().await;
            let quiet = self.answering.is_none() && !self.hearing && !self.link.is_playing();
            let idle_at = if quiet {
                self.last_active + config.idle
            } else {
                self.last_active = Instant::now();
                self.last_active + config.idle
            };
            let ended = tokio::select! {
                biased;
                _ = stopping.cancelled() => Some(EndReason::ServerStopping),
                _ = writer_gone.cancelled() => Some(EndReason::Network),
                _ = tokio::time::sleep_until(self.started + config.max_call) => {
                    Some(EndReason::TimeLimit)
                }
                _ = tokio::time::sleep_until(self.last_heard + NETWORK_TIMEOUT) => {
                    Some(EndReason::Network)
                }
                event = events.recv() => match event {
                    Some(event) => self.runtime_event(event).await,
                    None => Some(EndReason::Failed),
                },
                message = stream.next() => match message {
                    Some(Ok(message)) => {
                        self.last_heard = Instant::now();
                        self.browser_message(message)
                    }
                    Some(Err(_)) | None => Some(EndReason::Network),
                },
                _ = until(self.link.stalls_at()) => {
                    self.link.forget_unplayed();
                    self.send(ServerMessage::Problem { code: ProblemCode::Playback }).await;
                    None
                }
                _ = tokio::time::sleep_until(idle_at), if quiet => Some(EndReason::Idle),
                _ = ping.tick() => {
                    let _ = self.outbound.try_send(Outbound::Ping);
                    None
                }
            };
            if let Some(reason) = ended {
                return reason;
            }
        }
    }

    fn browser_message(&mut self, message: Message) -> Option<EndReason> {
        let text = match message {
            Message::Binary(pcm) => return self.microphone(&pcm),
            Message::Text(text) => text,
            Message::Close(_) => return Some(EndReason::Hangup),
            Message::Ping(_) | Message::Pong(_) => return None,
        };
        if text.len() > MAX_TEXT_MESSAGE_BYTES {
            return Some(EndReason::Protocol);
        }
        match serde_json::from_str(&text) {
            Ok(ClientMessage::Played { sequence }) => match self.link.played(sequence) {
                Ok(receipt) => {
                    if let Some(receipt) = receipt {
                        // Only the first receipt of an answer is used, so a full queue loses
                        // nothing.
                        let _ = self.receipts.try_send(receipt);
                    }
                    None
                }
                Err(()) => Some(EndReason::Protocol),
            },
            Ok(ClientMessage::Flushed { generation }) => {
                self.link.flushed(generation);
                None
            }
            Ok(ClientMessage::Mute { muted }) => {
                if muted && !self.muted {
                    self.lost_audio = true;
                    self.report_lost_audio();
                }
                self.muted = muted;
                None
            }
            Ok(ClientMessage::End {}) => Some(EndReason::Hangup),
            Ok(ClientMessage::Start { .. }) | Err(_) => Some(EndReason::Protocol),
        }
    }

    fn microphone(&mut self, pcm: &[u8]) -> Option<EndReason> {
        if pcm.is_empty() || pcm.len() > MAX_AUDIO_MESSAGE_BYTES || !pcm.len().is_multiple_of(2) {
            return Some(EndReason::Protocol);
        }
        self.audio_time += Duration::from_secs_f64(
            (pcm.len() / 2) as f64 / f64::from(CLIP_RECOGNITION_SAMPLE_RATE_HZ),
        );
        if self.audio_time > self.started.elapsed() + MAX_AUDIO_LEAD {
            return Some(EndReason::Protocol);
        }
        self.report_lost_audio();
        if self.muted {
            return None;
        }
        if self.lost_audio {
            return None;
        }
        // The identifiers belong to playback; capture carries none.
        let frame = PcmFormat::new(
            CLIP_RECOGNITION_SAMPLE_RATE_HZ,
            1,
            PcmSampleFormat::Signed16LittleEndian,
        )
        .and_then(|format| {
            AudioFrame::new(
                TurnId::new(1),
                GenerationId::new(1),
                UtteranceId::new(1),
                1,
                format,
                pcm.to_vec(),
            )
        });
        match frame {
            Ok(frame) => {
                if self.audio.try_send(Ok(CaptureEvent::Frame(frame))).is_err() {
                    self.lost_audio = true;
                }
                None
            }
            Err(_) => Some(EndReason::Protocol),
        }
    }

    fn report_lost_audio(&mut self) {
        if self.lost_audio {
            let at_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            self.lost_audio = self
                .audio
                .try_send(Ok(CaptureEvent::Discontinuity { at_ms }))
                .is_err();
        }
    }

    async fn runtime_event(&mut self, event: VoiceSessionEvent) -> Option<EndReason> {
        match event {
            VoiceSessionEvent::VoiceActivity { activity, .. } => match activity {
                VoiceActivity::SpeechStarted { .. } => self.hearing = true,
                VoiceActivity::SpeechEnded { .. } => self.hearing = false,
                _ => {}
            },
            VoiceSessionEvent::TranscriptPartial { text, .. } => {
                self.send(ServerMessage::Transcript {
                    text,
                    is_final: false,
                })
                .await;
            }
            VoiceSessionEvent::TranscriptFinal { text, .. } => {
                self.send(ServerMessage::Transcript {
                    text,
                    is_final: true,
                })
                .await;
            }
            VoiceSessionEvent::BargeIn { turn_id, .. } => {
                self.end_answer(turn_id, AnswerOutcome::Interrupted).await;
            }
            VoiceSessionEvent::Turn { event, .. } => self.turn_event(event).await,
            VoiceSessionEvent::SessionFailed {
                error, recovery, ..
            } => {
                self.send(ServerMessage::Problem {
                    code: problem(error.stage()),
                })
                .await;
                if recovery != RecoveryDisposition::ContinueSession {
                    return Some(EndReason::Failed);
                }
            }
            VoiceSessionEvent::SessionEnded { .. } => return Some(EndReason::Failed),
            _ => {}
        }
        None
    }

    async fn turn_event(&mut self, event: RuntimeEvent) {
        let turn_id = event.turn_id();
        if turn_id.get() <= self.closed_turn {
            return;
        }
        match event {
            RuntimeEvent::TurnStarted { .. } => {
                self.answering = Some(turn_id);
                self.turns += 1;
            }
            RuntimeEvent::TextDelta { delta, .. } => {
                self.send(ServerMessage::Answer {
                    turn: turn_id.get(),
                    delta,
                })
                .await;
            }
            RuntimeEvent::TurnCompleted { .. } => {
                self.end_answer(turn_id, AnswerOutcome::Completed).await;
            }
            RuntimeEvent::TurnCancelled { .. } => {
                self.end_answer(turn_id, AnswerOutcome::Interrupted).await;
            }
            RuntimeEvent::TurnFailed { .. } => {
                self.end_answer(turn_id, AnswerOutcome::Failed).await;
            }
            _ => {}
        }
    }

    async fn end_answer(&mut self, turn_id: TurnId, outcome: AnswerOutcome) {
        if turn_id.get() <= self.closed_turn {
            return;
        }
        self.closed_turn = turn_id.get();
        self.answering = None;
        self.send(ServerMessage::AnswerEnd {
            turn: turn_id.get(),
            outcome,
        })
        .await;
    }

    async fn show_state(&mut self) {
        let state = if self.hearing {
            CallState::Hearing
        } else if self.link.is_playing() {
            CallState::Speaking
        } else if self.answering.is_some() {
            CallState::Thinking
        } else {
            CallState::Listening
        };
        if self.shown != Some(state) {
            self.shown = Some(state);
            self.send(ServerMessage::State { state }).await;
        }
    }

    async fn send(&self, message: ServerMessage) {
        // Fails only when the writer has gone, which ends the call by itself.
        let _ = self.outbound.send(Outbound::Message(message)).await;
    }
}

async fn until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn problem(stage: RuntimeStage) -> ProblemCode {
    match stage {
        RuntimeStage::SpeechRecognizer => ProblemCode::Recognition,
        RuntimeStage::LanguageModel => ProblemCode::Agent,
        RuntimeStage::SpeechSynthesizer => ProblemCode::Speech,
        RuntimeStage::ContinuousAudioOutput | RuntimeStage::AudioOutput => ProblemCode::Playback,
        _ => ProblemCode::Internal,
    }
}

async fn write(
    mut sink: SplitSink<WebSocket, Message>,
    mut messages: mpsc::Receiver<Outbound>,
    _gone: tokio_util::sync::DropGuard,
) {
    while let Some(message) = messages.recv().await {
        let message = match message {
            Outbound::Message(message) => match serde_json::to_string(&message) {
                Ok(text) => Message::Text(text.into()),
                Err(_) => return,
            },
            Outbound::Audio(audio) => Message::Binary(audio.into()),
            Outbound::Ping => Message::Ping(Vec::new().into()),
        };
        match tokio::time::timeout(WRITE_TIMEOUT, sink.send(message)).await {
            Ok(Ok(())) => {}
            _ => return,
        }
    }
    let _ = tokio::time::timeout(WRITE_TIMEOUT, sink.close()).await;
}
