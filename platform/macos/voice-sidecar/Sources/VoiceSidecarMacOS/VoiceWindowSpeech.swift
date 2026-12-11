import VoiceSidecarCore
@preconcurrency import WhisperKit

/// Decides whether a 100 ms capture window is speech against the level the
/// microphone's own floor sets, and records the windows the speech gate saw
/// with no segment open.
struct VoiceWindowSpeech: Sendable {
    struct Decision: Equatable, Sendable {
        /// The window's RMS; 0 for an empty window.
        let level: Float
        /// The level in use for this window.
        let speechLevel: Float
        let isSpeech: Bool
    }

    private var adaptiveLevel = AdaptiveSpeechLevel()
    /// The level of the last decided window, when it may be recorded.
    private var recordableLevel: Float?

    init() {}

    /// Decides one 100 ms window before the speech gate sees it.
    mutating func decide(_ window: [Float]) -> Decision {
        // The measure and the strict comparison WhisperKit's energy detector
        // uses, so a window at the highest level is decided as before.
        let level =
            window.isEmpty ? 0 : AudioProcessor.calculateAverageEnergy(of: window)
        recordableLevel = !window.isEmpty && level.isFinite ? level : nil
        return Decision(
            level: level,
            speechLevel: adaptiveLevel.speechLevel,
            isSpeech: adaptiveLevel.isSpeech(level: level)
        )
    }

    /// Call once after the speech gate observed that window.
    mutating func gateObserved(segmentOpen: Bool) {
        if !segmentOpen, let level = recordableLevel {
            adaptiveLevel.recordClosedTenth(level: level)
        }
        recordableLevel = nil
    }

    mutating func reset() {
        adaptiveLevel.reset()
        recordableLevel = nil
    }
}
