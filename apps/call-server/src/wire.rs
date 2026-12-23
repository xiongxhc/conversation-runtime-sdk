//! Messages between the browser and the call server.

use serde::{Deserialize, Serialize};

pub(crate) const PROTOCOL_VERSION: u32 = 1;
pub(crate) const MAX_TEXT_MESSAGE_BYTES: usize = 16 * 1024;
pub(crate) const MAX_AUDIO_MESSAGE_BYTES: usize = 64 * 1024;
const AUDIO_HEADER_BYTES: usize = 16;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ClientMessage {
    Start { version: u32, ticket: String },
    Played { sequence: u32 },
    Flushed { generation: u32 },
    Mute { muted: bool },
    End {},
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ServerMessage {
    Ready {
        call_id: String,
        capture_rate: u32,
    },
    State {
        state: CallState,
    },
    Transcript {
        text: String,
        #[serde(rename = "final")]
        is_final: bool,
    },
    Answer {
        turn: u64,
        delta: String,
    },
    AnswerEnd {
        turn: u64,
        outcome: AnswerOutcome,
    },
    Flush {
        generation: u32,
    },
    AgentEvent {
        event: serde_json::Value,
    },
    Problem {
        code: ProblemCode,
    },
    Ended {
        reason: EndReason,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CallState {
    Listening,
    Hearing,
    Thinking,
    Speaking,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AnswerOutcome {
    Completed,
    Interrupted,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProblemCode {
    Recognition,
    Agent,
    Speech,
    Playback,
    Internal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EndReason {
    /// The browser asked to end the call.
    Hangup,
    /// The ticket was unknown, used or expired.
    Ticket,
    /// The browser speaks another version of this protocol.
    Version,
    /// Too many calls, in total or for this subject.
    Busy,
    /// A message broke the protocol.
    Protocol,
    /// The browser stopped answering.
    Network,
    Idle,
    TimeLimit,
    ServerStopping,
    Failed,
}

/// What the socket writer sends.
#[derive(Debug)]
pub(crate) enum Outbound {
    Message(ServerMessage),
    Audio(Vec<u8>),
    Ping,
}

/// One binary message: a header, then 16-bit little-endian mono PCM.
pub(crate) fn audio_message(
    sequence: u32,
    generation: u32,
    sample_rate: u32,
    pcm: impl ExactSizeIterator<Item = u8>,
) -> Vec<u8> {
    let mut message = Vec::with_capacity(AUDIO_HEADER_BYTES + pcm.len());
    for field in [sequence, generation, sample_rate, 0] {
        message.extend_from_slice(&field.to_be_bytes());
    }
    message.extend(pcm);
    message
}
