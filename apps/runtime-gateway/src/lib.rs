mod config;
mod framing;
mod input_relay;
#[cfg(feature = "media-admission-evidence")]
mod media_admission_evidence;
mod media_server;
mod memory_extraction;
mod people_command;
mod provider_supervisor;
mod session;
mod speaker_audio;
mod speaker_identity;
mod turn_audio_record;
mod voice_adapters;

#[cfg(feature = "scripted-providers")]
pub use config::ScriptedGatewayConfig;
pub use config::{
    GatewayAdapters, GatewayConfig, GatewayConfigError, GatewayDeploymentConfig,
    GatewayMemoryExtraction, LanguageDeployment, PeopleAccess, ProviderEnvironmentPolicy,
    ProviderHost, ProviderHostOwnership, SpeakerIdentitySettings, VoiceModelSettings,
    DEPLOYMENT_NUM_CTX,
};
pub use framing::{FrameError, FrameReader, FrameWriter};
pub use input_relay::{input_relay, InputRelay};
pub use media_server::{MediaLease, MediaServer, MediaServerConfig};
pub use memory_extraction::MemoryExtractionSettings;
pub use people_command::{
    parse_people_arguments, run_people_command, PeopleCommand, PeopleCommandError,
    MAX_ENROLMENT_CLIP_SAMPLES,
};
pub use provider_supervisor::{ProviderSupervisor, ProviderSupervisorError};
pub use session::{GatewaySession, GatewaySessionError};
pub use speaker_audio::{GatewayTurnAudio, MediaTurnAudio, MediaTurnAudioRegistration};
pub use speaker_identity::{attach_speaker_identity, GatewaySpeakerIdentity};
pub use turn_audio_record::TurnAudioRecord;
pub use voice_adapters::{GatewayVoiceAdapters, VoicePolicyTemplate};
