/// The RMS level a tenth of a second of microphone audio must exceed to count
/// as speech, derived from the microphone's own floor.
///
/// The level is `lowestSpeechLevel + floorFactor * floor`, held between
/// `lowestSpeechLevel` and `highestSpeechLevel`. The floor is the median level
/// of the last `historyTenths` tenths in which no segment was open.
public struct AdaptiveSpeechLevel: Equatable, Sendable {
    /// The earlier fixed level of 0.04, and the ceiling of the adaptive one, so
    /// a tenth that counted as speech at the fixed level still counts. It was
    /// calibrated against capture with the voice-processing AGC disabled:
    /// quiet-room RMS measures 0.004-0.028 and near-mic speech peaks
    /// 0.05-0.13, so 0.04 rejects the noise floor while keeping speech onsets
    /// detectable. WhisperKit's default (0.02) sits inside the noise band and
    /// fires on ambient sound.
    public static let highestSpeechLevel: Float = 0.04

    /// The level for a silent floor. A headset that gates to silence reads
    /// exactly 0, and its quietest speech sits well above this.
    public static let lowestSpeechLevel: Float = 0.01

    /// How far the level rises per unit of floor. 15 makes a floor of 0.002
    /// reach the ceiling, while the lowest quiet-room reading seen on the
    /// MacBook (0.004) is twice that, so an open microphone stays at 0.04.
    public static let floorFactor: Float = 15

    /// 300 tenths is the last 30 seconds: long enough that one burst of
    /// speech cannot move the median, short enough to follow a change in the
    /// room within a session. A capture discontinuity, which the capture ring
    /// or the voice mailbox overflowing produces, clears the history; a device
    /// change ends the session, and the next session starts with an empty one.
    public static let historyTenths = 300

    /// Fewer tenths than this say too little about the floor, so the level
    /// stays at the highest level until 2 seconds of them have been recorded.
    public static let warmUpTenths = 20

    private var levels: [Float] = []
    private var oldestIndex = 0

    public init() {}

    /// The level a tenth must exceed to count as speech now.
    public var speechLevel: Float {
        guard levels.count >= Self.warmUpTenths else {
            return Self.highestSpeechLevel
        }
        // The median is the element at count / 2, so the floor is 0 exactly
        // when more than half the history is 0.
        let floor = levels.sorted()[levels.count / 2]
        let level = Self.lowestSpeechLevel + Self.floorFactor * floor
        return min(Self.highestSpeechLevel, max(Self.lowestSpeechLevel, level))
    }

    /// `level > speechLevel`; false for a level that is not finite.
    public func isSpeech(level: Float) -> Bool {
        level.isFinite && level > speechLevel
    }

    /// Records one tenth in which no segment is open. A level that is not
    /// finite or is negative is ignored. Tenths inside an open segment are
    /// never recorded, so a long turn does not raise the floor.
    public mutating func recordClosedTenth(level: Float) {
        guard level.isFinite, level >= 0 else { return }
        if levels.count < Self.historyTenths {
            levels.append(level)
        } else {
            levels[oldestIndex] = level
            oldestIndex = (oldestIndex + 1) % Self.historyTenths
        }
    }

    public mutating func reset() {
        levels.removeAll(keepingCapacity: true)
        oldestIndex = 0
    }
}
