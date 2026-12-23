@preconcurrency import AVFoundation
import CoreML
import Foundation
import VoiceSidecarCore
@preconcurrency import WhisperKit

enum TurnAudioProcessorError: Error, Equatable {
    case capacityExceeded
}

final class TurnAudioProcessor: AudioProcessing, @unchecked Sendable {
    typealias FailureHandler = @Sendable () -> Void

    /// One appended chunk: the capture position just past its last sample
    /// and when its buffer arrived, on the uptime clock.
    private struct CaptureStamp {
        let endPosition: UInt64
        let arrivedAtNanoseconds: UInt64
    }

    private struct State {
        var preRoll: ContiguousArray<Float> = []
        var transitionSamples: ContiguousArray<Float> = []
        var audioSamples: ContiguousArray<Float> = []
        var energy: [(relative: Float, average: Float)] = []
        var relativeEnergyWindow = 20
        var callback: (([Float]) -> Void)?
        var failureHandler: FailureHandler?
        var isRecording = false
        var isPaused = true
        var isTransitioning = false
        var hasFailed = false
        /// Samples appended since the processor was created or reset; the
        /// clock the turn's speech marks are on.
        var capturePosition: UInt64 = 0
        /// The capture position of `audioSamples`' first sample.
        var audioStartPosition: UInt64 = 0
        /// Capture skipped while the turn buffer held samples, so positions
        /// past the gap no longer map onto it.
        var audioHasGap = false
        /// The voice window that published the turn's first speech start.
        var firstSpeechStart: UInt64?
        /// The voice window that published the turn's last speech end.
        var lastSpeechEnd: UInt64?
        /// One stamp per appended chunk still held by the turn buffer, the
        /// pre-roll or the transition samples, oldest first.
        var captureStamps: [CaptureStamp] = []
    }

    /// How much audio the turn buffer may hold before any speech, 10 s. A
    /// turn that starts sooner is decoded with all the audio before it.
    static let idleSampleLimit = 160_000

    private let preRollSampleLimit: Int
    private let maxTurnSampleLimit: Int
    private let maxTransitionSampleLimit: Int
    private let stateLock = NSLock()
    private var state = State()

    var audioSamples: ContiguousArray<Float> {
        stateLock.withLock {
            state.audioSamples
        }
    }

    var relativeEnergy: [Float] {
        stateLock.withLock {
            state.energy.map(\.relative)
        }
    }

    var relativeEnergyWindow: Int {
        get {
            stateLock.withLock {
                state.relativeEnergyWindow
            }
        }
        set {
            stateLock.withLock {
                state.relativeEnergyWindow = max(1, newValue)
            }
        }
    }

    init(
        preRollSamples: Int = Int(turnAudioPreRollMilliseconds) * 16,
        maxTurnSamples: Int = 9_600_000,
        maxTransitionSamples: Int = 480_000
    ) {
        let maxTurnSampleLimit = max(1, maxTurnSamples)
        let preRollSampleLimit = min(
            max(0, preRollSamples),
            maxTurnSampleLimit
        )
        self.preRollSampleLimit = preRollSampleLimit
        self.maxTurnSampleLimit = maxTurnSampleLimit
        maxTransitionSampleLimit = min(
            maxTurnSampleLimit,
            max(preRollSampleLimit, maxTransitionSamples)
        )
    }

    static func loadAudio(
        fromPath audioFilePath: String,
        channelMode: ChannelMode,
        startTime: Double?,
        endTime: Double?,
        maxReadFrameSize: AVAudioFrameCount?
    ) throws -> AVAudioPCMBuffer {
        try AudioProcessor.loadAudio(
            fromPath: audioFilePath,
            channelMode: channelMode,
            startTime: startTime,
            endTime: endTime,
            maxReadFrameSize: maxReadFrameSize
        )
    }

    static func loadAudio(
        at audioPaths: [String],
        channelMode: ChannelMode
    ) async -> [Result<[Float], Error>] {
        await AudioProcessor.loadAudio(
            at: audioPaths,
            channelMode: channelMode
        )
    }

    static func padOrTrimAudio(
        fromArray audioArray: [Float],
        startAt startIndex: Int,
        toLength frameLength: Int,
        saveSegment: Bool
    ) -> MLMultiArray? {
        AudioProcessor.padOrTrimAudio(
            fromArray: audioArray,
            startAt: startIndex,
            toLength: frameLength,
            saveSegment: saveSegment
        )
    }

    func padOrTrim(
        fromArray audioArray: [Float],
        startAt startIndex: Int,
        toLength frameLength: Int
    ) -> (any AudioProcessorOutputType)? {
        Self.padOrTrimAudio(
            fromArray: audioArray,
            startAt: startIndex,
            toLength: frameLength,
            saveSegment: false
        )
    }

    func append(
        _ samples: [Float],
        arrivedAtNanoseconds: UInt64
    ) {
        guard !samples.isEmpty else {
            return
        }

        let delivery = stateLock.withLock {
            let relativeEnergyWindow = state.relativeEnergyWindow
            state.capturePosition &+= UInt64(samples.count)
            append(samples, to: &state.preRoll, limit: preRollSampleLimit)

            var failure: FailureHandler?
            if state.isTransitioning, !state.hasFailed {
                if canAppend(
                    samples,
                    toCount: state.transitionSamples.count,
                    limit: maxTransitionSampleLimit
                ) {
                    state.transitionSamples.append(contentsOf: samples)
                } else {
                    state.hasFailed = true
                    state.isRecording = false
                    state.isPaused = true
                    state.callback = nil
                    failure = state.failureHandler
                }
            }

            var callback: (([Float]) -> Void)?
            if state.isRecording, !state.isPaused, !state.hasFailed {
                if canAppend(
                    samples,
                    toCount: state.audioSamples.count,
                    limit: maxTurnSampleLimit
                ) {
                    state.audioSamples.append(contentsOf: samples)
                    appendEnergy(
                        for: samples,
                        relativeEnergyWindow: relativeEnergyWindow,
                        to: &state.energy
                    )
                    callback = state.callback
                } else {
                    state.hasFailed = true
                    state.isRecording = false
                    state.isPaused = true
                    state.callback = nil
                    failure = state.failureHandler
                }
            } else if !state.audioSamples.isEmpty {
                state.audioHasGap = true
            }
            state.captureStamps.append(
                CaptureStamp(
                    endPosition: state.capturePosition,
                    arrivedAtNanoseconds: arrivedAtNanoseconds
                )
            )
            forgetUnheldCaptureStamps()
            return (callback: callback, failure: failure)
        }
        delivery.failure?()
        delivery.callback?(samples)
    }

    func purgeAudioSamples(keepingLast keep: Int) {
        stateLock.withLock {
            let retained = max(0, keep)
            if state.audioSamples.count > retained {
                let removed = state.audioSamples.count - retained
                state.audioSamples.removeFirst(removed)
                state.audioStartPosition &+= UInt64(removed)
            }
            forgetUnheldCaptureStamps()
        }
    }

    func startRecordingLive(
        inputDeviceID _: DeviceID?,
        callback: (([Float]) -> Void)?
    ) throws {
        let hasFailed = stateLock.withLock {
            guard !state.hasFailed else {
                return true
            }
            if state.isTransitioning {
                state.audioSamples = state.transitionSamples
            } else {
                state.audioSamples = state.preRoll
            }
            // Pre-roll and transition audio both run up to the latest sample.
            state.audioStartPosition = state.capturePosition
                &- UInt64(state.audioSamples.count)
            state.audioHasGap = false
            state.energy = energyEntries(
                for: state.audioSamples,
                relativeEnergyWindow: state.relativeEnergyWindow
            )
            state.transitionSamples = []
            state.isTransitioning = false
            state.callback = callback
            state.isRecording = true
            state.isPaused = false
            return false
        }
        if hasFailed {
            throw TurnAudioProcessorError.capacityExceeded
        }
    }

    func startStreamingRecordingLive(
        inputDeviceID: DeviceID?
    ) -> (
        AsyncThrowingStream<[Float], Error>,
        AsyncThrowingStream<[Float], Error>.Continuation
    ) {
        let (stream, continuation) = AsyncThrowingStream<
            [Float],
            Error
        >.makeStream(bufferingPolicy: .bufferingNewest(8))
        continuation.onTermination = { [weak self] _ in
            self?.stopRecording()
        }
        do {
            try startRecordingLive(inputDeviceID: inputDeviceID) { samples in
                continuation.yield(samples)
            }
        } catch {
            continuation.finish(throwing: error)
        }
        return (stream, continuation)
    }

    func pauseRecording() {
        stateLock.withLock {
            state.isPaused = true
        }
    }

    func resumeRecordingLive(
        inputDeviceID _: DeviceID?,
        callback: (([Float]) -> Void)?
    ) throws {
        let hasFailed = stateLock.withLock {
            guard !state.hasFailed else {
                return true
            }
            if let callback {
                state.callback = callback
            }
            state.isRecording = true
            state.isPaused = false
            return false
        }
        if hasFailed {
            throw TurnAudioProcessorError.capacityExceeded
        }
    }

    func stopRecording() {
        stateLock.withLock {
            state.audioSamples = []
            state.audioStartPosition = state.capturePosition
            state.audioHasGap = false
            state.energy = []
            state.callback = nil
            state.isRecording = false
            state.isPaused = true
        }
    }

    /// The capture position just past the latest appended sample. A voice
    /// window that ends `n` samples before the latest one ends at this
    /// position minus `n`.
    var capturePosition: UInt64 {
        stateLock.withLock {
            state.capturePosition
        }
    }

    var exceedsIdleLimit: Bool {
        stateLock.withLock {
            state.audioSamples.count > Self.idleSampleLimit
        }
    }

    /// The buffered samples between two capture positions, and the position
    /// just past the last of them.
    func samples(
        from position: UInt64,
        through limit: UInt64 = .max
    ) -> (samples: [Float], endPosition: UInt64) {
        stateLock.withLock {
            let first = state.audioStartPosition
            let end = max(min(limit, first &+ UInt64(state.audioSamples.count)), first)
            let start = min(max(position, first), end)
            return (
                Array(state.audioSamples[Int(start - first)..<Int(end - first)]),
                end
            )
        }
    }

    /// When the sample at a capture position was captured, on the uptime
    /// clock: its chunk's arrival marks the end of the chunk's last sample
    /// period, so a sample's time is the arrival less one sample period for
    /// that sample and every sample after it in the chunk. Nil for a
    /// position not yet captured or no longer held.
    func captureNanoseconds(ofPosition position: UInt64) -> UInt64? {
        stateLock.withLock {
            captureNanoseconds(heldAt: position)
        }
    }

    /// Records where the turn's speech lies, from the speech gate's
    /// transition at a voice window that ended at `capturePosition`: the
    /// turn's first speech start and its last speech end.
    func observe(
        _ transition: RecognitionSpeechTransition,
        windowEndingAt capturePosition: UInt64
    ) {
        stateLock.withLock {
            switch transition {
            case .started:
                if state.firstSpeechStart == nil {
                    state.firstSpeechStart = capturePosition
                }
            case .ended:
                state.lastSpeechEnd = capturePosition
            case .none, .continued:
                break
            }
        }
    }

    /// The turn that a final-silence reset ends, as a backend hands it on:
    /// only the turn's speech, and when it was captured. The speech runs
    /// from the turn's first speech start, moved earlier by the speech-start
    /// threshold and the pre-roll so the onset is kept, to its last speech
    /// end; a turn without both has none. Its pre-roll is the samples before
    /// the first window the gate took for speech, none when the 160,000
    /// sample limit cut the speech later. The next turn starts with the
    /// transition samples when a transition is open, and with the pre-roll
    /// held now otherwise. When any of these capture times is no longer
    /// held, the turn hands on no speech. The marks are consumed: what the
    /// speech gate reports from here on belongs to the next turn.
    func turnEnd(
        configuration: SidecarConfiguration,
        discontinuities: UInt64
    ) -> RecognitionTurnEnd {
        let thresholdSamples = Self.thresholdSamples(configuration)
        let (speech, capture) = stateLock.withLock {
            () -> (ContiguousArray<Float>, TurnCapture?) in
            defer {
                state.firstSpeechStart = nil
                state.lastSpeechEnd = nil
            }
            guard !state.audioHasGap,
                let firstSpeechStart = state.firstSpeechStart,
                let range = TurnAudioSnapshot.speechRange(
                    bufferStart: state.audioStartPosition,
                    bufferCount: state.audioSamples.count,
                    firstSpeechStart: firstSpeechStart,
                    lastSpeechEnd: state.lastSpeechEnd,
                    leadSamples: thresholdSamples + UInt64(preRollSampleLimit)
                )
            else {
                return ([], nil)
            }
            let firstPosition = state.audioStartPosition + UInt64(range.lowerBound)
            let lastPosition = state.audioStartPosition + UInt64(range.upperBound - 1)
            let speechPosition = firstSpeechStart > thresholdSamples
                ? firstSpeechStart - thresholdSamples
                : 0
            let preRoll = speechPosition > firstPosition
                ? Int(min(speechPosition - firstPosition, UInt64(range.count)))
                : 0
            // An open transition already holds the next turn's audio, from
            // the pre-roll it took; capture after that only extends it.
            let nextTurnPosition = state.capturePosition
                &- UInt64(
                    state.isTransitioning
                        ? state.transitionSamples.count
                        : state.preRoll.count
                )
            guard let first = captureNanoseconds(heldAt: firstPosition),
                let last = captureNanoseconds(heldAt: lastPosition),
                let nextTurnEarliest = captureNanoseconds(heldAt: nextTurnPosition)
            else {
                return ([], nil)
            }
            return (
                ContiguousArray(state.audioSamples[range]),
                TurnCapture(
                    firstSampleNanoseconds: first,
                    lastSampleNanoseconds: last,
                    preRollSamples: preRoll,
                    nextTurnEarliestNanoseconds: nextTurnEarliest
                )
            )
        }
        return RecognitionTurnEnd(
            samples: speech,
            capture: capture,
            discontinuities: discontinuities
        )
    }

    /// The gate starts after whole 100 ms windows of speech.
    private static func thresholdSamples(_ configuration: SidecarConfiguration) -> UInt64 {
        (configuration.speechStartMilliseconds + 99) / 100 * 1_600
    }

    func setFailureHandler(_ handler: FailureHandler?) {
        stateLock.withLock {
            state.failureHandler = handler
        }
    }

    func beginTransition() {
        stateLock.withLock {
            guard !state.hasFailed else {
                return
            }
            state.transitionSamples = state.preRoll
            state.isTransitioning = true
        }
    }

    /// Opens a transition that drops the audio no turn can use: every sample
    /// more than the speech-start threshold and the pre-roll before the end
    /// of the latest processed voice window, which started no speech. A
    /// speech start published by any later window takes its lead from what
    /// is kept, however far capture has run ahead of the windows.
    func beginIdleTransition(
        windowEndingAt position: UInt64,
        configuration: SidecarConfiguration
    ) {
        let lead = Self.thresholdSamples(configuration) + UInt64(preRollSampleLimit)
        stateLock.withLock {
            guard !state.hasFailed else {
                return
            }
            let kept = state.capturePosition &- position &+ lead
            state.transitionSamples = state.audioHasGap
                ? state.preRoll
                : ContiguousArray(state.audioSamples.suffix(Int(clamping: kept)))
            state.isTransitioning = true
        }
    }

    func beginDiscontinuityTransition() {
        stateLock.withLock {
            guard !state.hasFailed else {
                return
            }
            state.preRoll = []
            state.transitionSamples = []
            state.audioSamples = []
            state.audioStartPosition = state.capturePosition
            state.audioHasGap = false
            state.firstSpeechStart = nil
            state.lastSpeechEnd = nil
            state.energy = []
            state.isTransitioning = true
        }
    }

    func cancelTransition() {
        stateLock.withLock {
            state.transitionSamples = []
            state.isTransitioning = false
        }
    }

    func reset() {
        stateLock.withLock {
            state = State()
        }
    }

    /// The earliest capture position the turn buffer, the pre-roll or the
    /// transition samples hold; the latest position when none holds any.
    /// The pre-roll and the transition samples run up to the latest sample.
    /// Call with the state lock held.
    private func earliestHeldPosition() -> UInt64 {
        var earliest = state.capturePosition
            &- UInt64(max(state.preRoll.count, state.transitionSamples.count))
        if !state.audioSamples.isEmpty {
            earliest = min(earliest, state.audioStartPosition)
        }
        return earliest
    }

    /// `captureNanoseconds(ofPosition:)`. Call with the state lock held.
    private func captureNanoseconds(heldAt position: UInt64) -> UInt64? {
        guard position >= earliestHeldPosition(),
            position < state.capturePosition
        else {
            return nil
        }
        let stamps = state.captureStamps
        var low = stamps.startIndex
        var high = stamps.endIndex
        while low < high {
            let middle = low + (high - low) / 2
            if stamps[middle].endPosition > position {
                high = middle
            } else {
                low = middle + 1
            }
        }
        guard low < stamps.endIndex else {
            return nil
        }
        let stamp = stamps[low]
        let (after, overflow) = (stamp.endPosition - position)
            .multipliedReportingOverflow(by: turnAudioSampleNanoseconds)
        guard !overflow, after < stamp.arrivedAtNanoseconds else {
            return 0
        }
        return stamp.arrivedAtNanoseconds - after
    }

    /// Drops the stamps of chunks that no held sample belongs to. Call with
    /// the state lock held.
    private func forgetUnheldCaptureStamps() {
        let earliest = earliestHeldPosition()
        let unheld = state.captureStamps.prefix {
            $0.endPosition <= earliest
        }.count
        if unheld > 0 {
            state.captureStamps.removeFirst(unheld)
        }
    }

    private func append(
        _ samples: [Float],
        to buffer: inout ContiguousArray<Float>,
        limit: Int
    ) {
        guard limit > 0 else {
            buffer = []
            return
        }
        buffer.append(contentsOf: samples)
        if buffer.count > limit {
            buffer.removeFirst(buffer.count - limit)
        }
    }

    private func appendEnergy(
        for samples: [Float],
        relativeEnergyWindow: Int,
        to entries: inout [(relative: Float, average: Float)]
    ) {
        let baseline = entries
            .suffix(relativeEnergyWindow)
            .map(\.average)
            .min()
        let average = AudioProcessor.calculateEnergy(of: samples).avg
        let relative = AudioProcessor.calculateRelativeEnergy(
            of: samples,
            relativeTo: baseline
        )
        entries.append((relative: relative, average: average))
    }

    private func energyEntries(
        for samples: ContiguousArray<Float>,
        relativeEnergyWindow: Int
    ) -> [(relative: Float, average: Float)] {
        var entries: [(relative: Float, average: Float)] = []
        let windowSamples = 1_600
        var startIndex = 0
        while startIndex < samples.count {
            let endIndex = min(startIndex + windowSamples, samples.count)
            appendEnergy(
                for: Array(samples[startIndex..<endIndex]),
                relativeEnergyWindow: relativeEnergyWindow,
                to: &entries
            )
            startIndex = endIndex
        }
        return entries
    }

    private func canAppend(
        _ samples: [Float],
        toCount count: Int,
        limit: Int
    ) -> Bool {
        samples.count <= limit - count
    }
}
