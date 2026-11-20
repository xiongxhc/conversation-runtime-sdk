@preconcurrency import AVFoundation
import CoreML
import Foundation
import VoiceSidecarCore
@preconcurrency import WhisperKit

public final class VoiceProcessingAudioProcessor:
    AudioProcessing,
    @unchecked Sendable
{
    /// A 100 ms voice window, and how many samples the capture callback
    /// received after the window's last sample by the time it is handed on.
    public typealias VoiceWindowHandler = @Sendable (
        _ window: [Float],
        _ samplesAfter: Int
    ) -> Void
    /// Each buffer's converted samples and when the capture tap received
    /// the buffer, on the uptime clock. It runs before the buffer's voice
    /// windows are handed on.
    public typealias StampedSamplesHandler = @Sendable (
        _ samples: [Float],
        _ arrivedAtNanoseconds: UInt64
    ) -> Void
    public typealias DiscontinuityHandler = @Sendable () -> Void
    public typealias ConversionFailureHandler =
        @Sendable (SidecarServiceFailure) -> Void

    private struct State {
        var audioSamples: ContiguousArray<Float> = []
        var energy: [(relative: Float, average: Float)] = []
        var relativeEnergyWindow = 20
        var callback: (([Float]) -> Void)?
        var voiceWindowHandler: VoiceWindowHandler?
        var stampedSamplesHandler: StampedSamplesHandler?
        var discontinuityHandler: DiscontinuityHandler?
        var conversionFailureHandler: ConversionFailureHandler?
        var windowSamples: [Float] = []
        var paused = true
        var recordingStartWaiters: [CheckedContinuation<Void, Never>] = []
    }

    private static let voiceWindowSamples = 1_600
    private static let sampleHistoryLimit = 4_800
    private static let energyHistoryLimit = 200

    private let engine: VoiceProcessingEngine
    private let recognizerConverter = StreamingPCMRecognizerConverter()
    private let stateLock = NSLock()
    private var state = State()

    public var audioSamples: ContiguousArray<Float> {
        stateLock.withLock {
            state.audioSamples
        }
    }

    public var relativeEnergy: [Float] {
        stateLock.withLock {
            state.energy.map(\.relative)
        }
    }

    public var relativeEnergyWindow: Int {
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

    public init(engine: VoiceProcessingEngine) {
        self.engine = engine
    }

    public static func loadAudio(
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

    public static func loadAudio(
        at audioPaths: [String],
        channelMode: ChannelMode
    ) async -> [Result<[Float], Error>] {
        await AudioProcessor.loadAudio(
            at: audioPaths,
            channelMode: channelMode
        )
    }

    public static func padOrTrimAudio(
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

    public func padOrTrim(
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

    public func setVoiceWindowHandler(_ handler: VoiceWindowHandler?) {
        stateLock.withLock {
            state.voiceWindowHandler = handler
        }
    }

    public func setStampedSamplesHandler(_ handler: StampedSamplesHandler?) {
        stateLock.withLock {
            state.stampedSamplesHandler = handler
        }
    }

    public func setDiscontinuityHandler(
        _ handler: DiscontinuityHandler?
    ) {
        stateLock.withLock {
            state.discontinuityHandler = handler
        }
    }

    public func setConversionFailureHandler(
        _ handler: ConversionFailureHandler?
    ) {
        stateLock.withLock {
            state.conversionFailureHandler = handler
        }
    }

    public func waitUntilRecordingStarted() async {
        let shouldWait = stateLock.withLock {
            state.paused
        }
        guard shouldWait else {
            return
        }
        await withCheckedContinuation { continuation in
            let resumeImmediately = stateLock.withLock {
                guard state.paused else {
                    return true
                }
                state.recordingStartWaiters.append(continuation)
                return false
            }
            if resumeImmediately {
                continuation.resume()
            }
        }
    }

    public func purgeAudioSamples(keepingLast keep: Int) {
        stateLock.withLock {
            let retained = max(0, keep)
            if state.audioSamples.count > retained {
                state.audioSamples.removeFirst(
                    state.audioSamples.count - retained
                )
            }
        }
    }

    public func startRecordingLive(
        inputDeviceID _: DeviceID?,
        callback: (([Float]) -> Void)?
    ) throws {
        recognizerConverter.reset()
        let waiters = stateLock.withLock {
            state.audioSamples = []
            state.energy = []
            state.windowSamples = []
            state.callback = callback
            state.paused = false
            let values = state.recordingStartWaiters
            state.recordingStartWaiters.removeAll()
            return values
        }
        engine.setCaptureHandler { [weak self] event in
            self?.consumeCaptureEvent(event)
        }
        for waiter in waiters {
            waiter.resume()
        }
    }

    public func startStreamingRecordingLive(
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

    public func pauseRecording() {
        stateLock.withLock {
            state.paused = true
        }
    }

    public func resumeRecordingLive(
        inputDeviceID _: DeviceID?,
        callback: (([Float]) -> Void)?
    ) throws {
        stateLock.withLock {
            if let callback {
                state.callback = callback
            }
            state.paused = false
        }
    }

    public func stopRecording() {
        stateLock.withLock {
            state.paused = true
            state.callback = nil
            state.voiceWindowHandler = nil
            state.stampedSamplesHandler = nil
            state.discontinuityHandler = nil
            state.conversionFailureHandler = nil
            state.windowSamples = []
        }
        engine.setCaptureHandler(nil)
        recognizerConverter.reset()
    }

    func consumeCaptureEvent(_ event: CapturePCMEvent) {
        switch event {
        case .buffer(let buffer, let arrivedAtNanoseconds):
            process(buffer, arrivedAtNanoseconds: arrivedAtNanoseconds)
        case .discontinuity:
            recognizerConverter.reset()
            let handler = stateLock.withLock {
                state.windowSamples = []
                return state.discontinuityHandler
            }
            handler?()
        }
    }

    private func process(
        _ buffer: AVAudioPCMBuffer,
        arrivedAtNanoseconds: UInt64
    ) {
        let samples: [Float]
        do {
            samples = try recognizerConverter.convert(buffer)
        } catch {
            let handler = stateLock.withLock {
                state.conversionFailureHandler
            }
            handler?(
                SidecarServiceFailure(
                    stage: .speechRecognizer,
                    code: .recognitionFailed
                )
            )
            return
        }
        guard !samples.isEmpty else {
            return
        }

        let delivery = stateLock.withLock {
            guard !state.paused else {
                return (
                    callback: Optional<(([Float]) -> Void)>.none,
                    stampedSamplesHandler: Optional<StampedSamplesHandler>.none,
                    handler: Optional<VoiceWindowHandler>.none,
                    windows: [[Float]](),
                    remainder: 0
                )
            }
            state.audioSamples.append(contentsOf: samples)
            if state.audioSamples.count > Self.sampleHistoryLimit {
                state.audioSamples.removeFirst(
                    state.audioSamples.count - Self.sampleHistoryLimit
                )
            }
            let energy = AudioProcessor.calculateEnergy(of: samples)
            let baseline = state.energy
                .suffix(state.relativeEnergyWindow)
                .map(\.average)
                .min()
            let relative = AudioProcessor.calculateRelativeEnergy(
                of: samples,
                relativeTo: baseline
            )
            state.energy.append(
                (relative: relative, average: energy.avg)
            )
            if state.energy.count > Self.energyHistoryLimit {
                state.energy.removeFirst(
                    state.energy.count - Self.energyHistoryLimit
                )
            }
            state.windowSamples.append(contentsOf: samples)
            var windows: [[Float]] = []
            while state.windowSamples.count >= Self.voiceWindowSamples {
                windows.append(
                    Array(
                        state.windowSamples.prefix(
                            Self.voiceWindowSamples
                        )
                    )
                )
                state.windowSamples.removeFirst(Self.voiceWindowSamples)
            }
            return (
                callback: state.callback,
                stampedSamplesHandler: state.stampedSamplesHandler,
                handler: state.voiceWindowHandler,
                windows: windows,
                remainder: state.windowSamples.count
            )
        }

        delivery.callback?(samples)
        delivery.stampedSamplesHandler?(samples, arrivedAtNanoseconds)
        for (index, window) in delivery.windows.enumerated() {
            delivery.handler?(
                window,
                delivery.remainder
                    + (delivery.windows.count - 1 - index) * Self.voiceWindowSamples
            )
        }
    }
}
