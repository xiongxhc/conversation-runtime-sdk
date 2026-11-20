/// The margin every playback interval is widened by, before the audio
/// engine's reported latency is added.
public let playbackMarginBaseNanoseconds: UInt64 = 100_000_000

/// One 16 kHz sample, in nanoseconds.
public let turnAudioSampleNanoseconds: UInt64 = 62_500

/// When a turn's sent samples were captured, on the uptime clock.
public struct TurnCapture: Equatable, Sendable {
    public let firstSampleNanoseconds: UInt64
    public let lastSampleNanoseconds: UInt64
    /// Leading samples captured before the first window taken for speech.
    public let preRollSamples: Int
    /// Capture time of the earliest sample the next turn can hold.
    public let nextTurnEarliestNanoseconds: UInt64

    public init(
        firstSampleNanoseconds: UInt64,
        lastSampleNanoseconds: UInt64,
        preRollSamples: Int,
        nextTurnEarliestNanoseconds: UInt64
    ) {
        self.firstSampleNanoseconds = firstSampleNanoseconds
        self.lastSampleNanoseconds = lastSampleNanoseconds
        self.preRollSamples = preRollSamples
        self.nextTurnEarliestNanoseconds = nextTurnEarliestNanoseconds
    }
}

public enum TurnPlaybackVerdict: Equatable, Sendable {
    case clear
    case trimmed(leadingSamples: Int)
    case flagged
}

/// The companion's own playback as intervals on the uptime clock, and the
/// rule that decides whether a voice turn overlapped it.
public struct PlaybackIntervals: Sendable {
    public static let maximumCount = 32

    private struct Interval: Sendable {
        var start: UInt64
        var end: UInt64?
    }

    private var intervals: [Interval] = []

    public init() {}

    public var count: Int { intervals.count }

    /// No effect while an interval is open.
    public mutating func open(atNanoseconds start: UInt64) {
        if intervals.last?.end == nil, !intervals.isEmpty { return }
        if intervals.count >= Self.maximumCount {
            let merged = Interval(start: intervals[0].start, end: intervals[1].end)
            intervals.removeFirst(2)
            intervals.insert(merged, at: 0)
        }
        intervals.append(Interval(start: start, end: nil))
    }

    /// No effect when no interval is open.
    public mutating func close(atNanoseconds end: UInt64) {
        guard let last = intervals.last, last.end == nil else { return }
        intervals[intervals.count - 1].end = end
    }

    public func verdict(for capture: TurnCapture, marginNanoseconds margin: UInt64) -> TurnPlaybackVerdict {
        let first = capture.firstSampleNanoseconds
        let preRoll = UInt64(max(capture.preRollSamples, 0))
        let speechStart = Self.add(first, Self.multiply(preRoll, turnAudioSampleNanoseconds))

        var touched = false
        var greatestEnd: UInt64 = 0
        for interval in intervals {
            guard Self.subtract(interval.start, margin) < capture.lastSampleNanoseconds else { continue }
            guard let end = interval.end else { return .flagged }
            let widenedEnd = Self.add(end, margin)
            guard widenedEnd > first else { continue }
            if widenedEnd > speechStart { return .flagged }
            touched = true
            greatestEnd = max(greatestEnd, widenedEnd)
        }
        guard touched else { return .clear }

        let lead = greatestEnd - first
        let samples = lead / turnAudioSampleNanoseconds + (lead % turnAudioSampleNanoseconds == 0 ? 0 : 1)
        return .trimmed(leadingSamples: Int(min(samples, preRoll)))
    }

    /// The latest end of a closed interval at or before the given time.
    public func latestEnd(atOrBefore nanoseconds: UInt64) -> UInt64? {
        intervals.compactMap(\.end).filter { $0 <= nanoseconds }.max()
    }

    /// Drops closed intervals whose widened end is before the given time.
    public mutating func forget(endedBefore nanoseconds: UInt64, marginNanoseconds margin: UInt64) {
        intervals.removeAll { interval in
            guard let end = interval.end else { return false }
            return Self.add(end, margin) < nanoseconds
        }
    }

    private static func add(_ a: UInt64, _ b: UInt64) -> UInt64 {
        let (sum, overflow) = a.addingReportingOverflow(b)
        return overflow ? UInt64.max : sum
    }

    private static func subtract(_ a: UInt64, _ b: UInt64) -> UInt64 {
        let (difference, overflow) = a.subtractingReportingOverflow(b)
        return overflow ? 0 : difference
    }

    private static func multiply(_ a: UInt64, _ b: UInt64) -> UInt64 {
        let (product, overflow) = a.multipliedReportingOverflow(by: b)
        return overflow ? UInt64.max : product
    }
}
