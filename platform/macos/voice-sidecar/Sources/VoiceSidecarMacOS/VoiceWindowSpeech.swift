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

    /// Sound that holds a segment open for 5 s without one quiet tenth is
    /// treated as the room: its later tenths are recorded, so the floor
    /// rises, the level returns to the highest level and the segment ends.
    /// The longest segment in the one recorded session was 31 tenths.
    static let longSegmentTenths = 50

    private var adaptiveLevel = AdaptiveSpeechLevel()
    /// The level of the last decided window, when it may be recorded.
    private var recordableLevel: Float?
    /// Consecutive windows the gate observed with a segment open.
    private var openSegmentTenths = 0

    init() {}

    /// Decides one 100 ms window before the speech gate sees it.
    mutating func decide(_ window: [Float]) -> Decision {
        // The measure and the strict comparison WhisperKit's energy detector
        // uses, so a window at the highest level is decided as before.
        let level =
            window.isEmpty ? 0 : AudioProcessor.calculateAverageEnergy(of: window)
        recordableLevel = !window.isEmpty && level.isFinite ? level : nil
        // Read once: the median sorts the history. The comparison is
        // `AdaptiveSpeechLevel.isSpeech(level:)` against this value.
        let speechLevel = adaptiveLevel.speechLevel
        return Decision(
            level: level,
            speechLevel: speechLevel,
            isSpeech: level.isFinite && level > speechLevel
        )
    }

    /// Call once after the speech gate observed that window.
    mutating func gateObserved(segmentOpen: Bool) {
        if segmentOpen {
            openSegmentTenths += 1
        } else {
            openSegmentTenths = 0
        }
        if !segmentOpen || openSegmentTenths > Self.longSegmentTenths,
            let level = recordableLevel
        {
            adaptiveLevel.recordClosedTenth(level: level)
        }
        recordableLevel = nil
    }

    mutating func reset() {
        adaptiveLevel.reset()
        recordableLevel = nil
        openSegmentTenths = 0
    }
}
