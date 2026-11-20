import Foundation
import Testing

@testable import VoiceSidecarCore
@testable import VoiceSidecarMacOS

@Test
func captureTimeoutCancelsWaiterAndAlwaysRunsCleanup() async {
    let waiter = CaptureBufferWaiter()
    let cleanup = CleanupRecorder()

    await #expect(throws: HardwareAcceptanceError.captureTimedOut) {
        try await withGuaranteedAsyncCleanup(
            operation: {
                try await waiter.wait(timeout: .milliseconds(1))
            },
            cleanup: {
                await cleanup.run()
            }
        )
    }

    waiter.signal()
    #expect(await cleanup.count == 1)
}

@Test
func optInFullDuplexHardwareSmoke() async throws {
    guard
        ProcessInfo.processInfo.environment[
            "CONVERSATION_RUN_HARDWARE_ACCEPTANCE"
        ] == "1"
    else {
        return
    }
    _ = try hardwareModelPath()

    let engine = VoiceProcessingEngine()
    let processor = VoiceProcessingAudioProcessor(engine: engine)
    let playback = ContinuousPCMPlayback(scheduler: engine)
    let captured = CaptureBufferWaiter()
    let rendered = PlaybackRenderWaiter()
    try await withGuaranteedAsyncCleanup(
        operation: {
            await playback.setRenderedHandler { identity in
                rendered.signal(identity)
            }
            try processor.startRecordingLive { samples in
                guard !samples.isEmpty else {
                    return
                }
                captured.signal()
            }
            try await engine.start(
                configuration: SidecarConfiguration(
                    sessionID: 1,
                    speechStartMilliseconds: 200,
                    finalSilenceMilliseconds: 600
                )
            )
            let devices = try await engine.activeAudioDeviceStatus()
            #expect(!devices.inputLabel.isEmpty)
            #expect(!devices.outputLabel.isEmpty)
            try await captured.wait(timeout: .seconds(10))
            #expect(engine.isRunning)

            let frame = try PCMFrame(
                turnID: 1,
                generationID: 1,
                utteranceID: 1,
                sequence: 0,
                format: PCMFormat(
                    sampleRateHz: 16_000,
                    channels: 1,
                    sampleFormat: .float32LittleEndian
                ),
                bytes: Data(
                    count: 1_600 * MemoryLayout<Float>.size
                )
            )
            try await playback.enqueue(frame)
            let renderedIdentity = try await rendered.wait(
                timeout: .seconds(5)
            )
            #expect(renderedIdentity == frame.identity)
            try await playback.flush(throughGenerationID: 1)
        },
        cleanup: {
            await playback.stop()
            processor.stopRecording()
            await engine.stop()
        }
    )

    #expect(!engine.isRunning)
}

/// The WhisperKit model directory the hardware tests load.
private func hardwareModelPath() throws -> String {
    let modelPath = try #require(
        ProcessInfo.processInfo.environment[
            "CONVERSATION_WHISPERKIT_MODEL_PATH"
        ]
    )
    let modelURL = URL(fileURLWithPath: modelPath, isDirectory: true)
    var modelIsDirectory = ObjCBool(false)
    try #require((modelPath as NSString).isAbsolutePath)
    try #require(
        FileManager.default.fileExists(
            atPath: modelURL.path,
            isDirectory: &modelIsDirectory
        )
    )
    try #require(modelIsDirectory.boolValue)
    return modelPath
}

/// A person answers three tones; each round prints what the session decided
/// for the turn it sent. Only counts and times are printed.
@Test
func optInPlaybackFlagHardwareCheck() async throws {
    let environment = ProcessInfo.processInfo.environment
    guard environment["CONVERSATION_RUN_HARDWARE_ACCEPTANCE"] == "1",
        environment["CONVERSATION_PLAYBACK_FLAG_CHECK"] == "1"
    else {
        return
    }
    let modelPath = try hardwareModelPath()

    let engine = VoiceProcessingEngine()
    let processor = VoiceProcessingAudioProcessor(engine: engine)
    let recognition = WhisperKitRecognition(
        modelPath: modelPath,
        audioProcessor: processor
    )
    let playback = ContinuousPCMPlayback(scheduler: engine)
    let session = SidecarSession(
        audioService: engine,
        recognitionService: recognition,
        playbackService: playback,
        eventSink: InMemoryFrameSink()
    )
    let failureController = SidecarFailureController(
        session: session,
        exitHandler: {}
    )
    await playback.setRenderedHandler { identity in
        await failureController.perform {
            try await session.playbackRendered(identity)
        }
    }
    await playback.setFailureHandler { failure in
        await failureController.terminate(with: failure, fallbackSessionID: 0)
    }
    let recognitionPublisher = SidecarRecognitionEventPublisher(session: session)
    await recognition.setEventHandler { event in
        try await recognitionPublisher.publish(event)
    }
    await recognition.setFailureHandler { sessionID, failure in
        Task {
            await failureController.reportRecoverableRecognitionFailure(
                failure,
                fallbackSessionID: sessionID
            )
        }
    }
    engine.setFailureHandler { sessionID, failure in
        await failureController.terminate(
            with: failure,
            fallbackSessionID: sessionID
        )
    }
    let reports = TurnPlaybackReportQueue()
    await session.setTurnPlaybackReportHandler { report in
        reports.append(report)
    }

    let sessionID: UInt64 = 1
    try await withGuaranteedAsyncCleanup(
        operation: {
            try await session.handleControl(
                ChildFrame(
                    control: .startSession(
                        sessionID: sessionID,
                        speechStartMilliseconds: 200,
                        finalSilenceMilliseconds: 600
                    )
                ).atVersion(ChildProtocol.turnAudioVersion)
            )
            try await session.handleControl(
                ChildFrame(
                    control: .startCapture(sessionID: sessionID, operationID: 1)
                ).atVersion(ChildProtocol.turnAudioVersion)
            )
            for round in UInt64(1)...3 {
                try await session.handleMedia(
                    ChildFrame(
                        audioSessionID: sessionID,
                        frame: try toneFrame(generationID: round)
                    ).atVersion(ChildProtocol.turnAudioVersion)
                )
                let report = try await reports.next(timeout: .seconds(30))
                print(report.map(playbackFlagCheckLine) ?? "turn-audio none")
            }
        },
        cleanup: {
            if !(await session.isTerminated) {
                try? await session.handleControl(
                    ChildFrame(control: .shutdown(sessionID: sessionID))
                        .atVersion(ChildProtocol.turnAudioVersion)
                )
            }
            await playback.stop()
            await engine.stop()
        }
    )

    #expect(!engine.isRunning)
}

/// One line per sent turn, times in whole milliseconds rounded down.
func playbackFlagCheckLine(_ report: TurnPlaybackReport) -> String {
    func milliseconds(_ nanoseconds: UInt64) -> UInt64 {
        nanoseconds / 1_000_000
    }
    let sincePlayback = report.sinceLastPlaybackEndNanoseconds
        .map { String(milliseconds($0)) } ?? "none"
    return "turn-audio samples=\(report.sampleCount)"
        + " flagged=\(report.playbackOverlap)"
        + " trimmed=\(report.trimmedSamples)"
        + " since_playback_ms=\(sincePlayback)"
        + " margin_ms=\(milliseconds(report.marginNanoseconds))"
        + " input_latency_ms=\(milliseconds(report.latency.inputNanoseconds))"
        + " output_latency_ms=\(milliseconds(report.latency.outputNanoseconds))"
}

/// A 1.5 second 440 Hz tone, the reply a person answers.
private func toneFrame(generationID: UInt64) throws -> PCMFrame {
    let sampleRate = 16_000
    var bytes = Data(capacity: sampleRate * 3 / 2 * MemoryLayout<Int16>.size)
    for index in 0..<(sampleRate * 3 / 2) {
        let phase = 2 * Double.pi * 440 * Double(index) / Double(sampleRate)
        let sample = Int16(sin(phase) * 0.2 * Double(Int16.max))
        withUnsafeBytes(of: sample.littleEndian) { bytes.append(contentsOf: $0) }
    }
    return try PCMFrame(
        turnID: generationID,
        generationID: generationID,
        utteranceID: 1,
        sequence: 0,
        format: PCMFormat(
            sampleRateHz: UInt32(sampleRate),
            channels: 1,
            sampleFormat: .signed16LittleEndian
        ),
        bytes: bytes
    )
}

/// Holds every frame the session sends; nothing is printed from it.
private actor InMemoryFrameSink: SidecarEventSink {
    private(set) var frames: [ChildFrame] = []

    func send(_ frame: ChildFrame) async throws {
        frames.append(frame)
    }
}

/// The session's turn reports, taken one at a time in the order they came.
private final class TurnPlaybackReportQueue: @unchecked Sendable {
    private let lock = NSLock()
    private var reports: [TurnPlaybackReport] = []

    func append(_ report: TurnPlaybackReport) {
        lock.withLock { reports.append(report) }
    }

    /// The next report, or nil when none comes within the timeout.
    func next(timeout: Duration) async throws -> TurnPlaybackReport? {
        let deadline = ContinuousClock.now + timeout
        while true {
            if let report = takeFirst() {
                return report
            }
            guard ContinuousClock.now < deadline else {
                return nil
            }
            try await Task.sleep(for: .milliseconds(50))
        }
    }

    private func takeFirst() -> TurnPlaybackReport? {
        lock.withLock { reports.isEmpty ? nil : reports.removeFirst() }
    }
}

@Test
func thePlaybackFlagCheckLineHoldsOnlyCounts() {
    let trimmed = TurnPlaybackReport(
        sampleCount: 30_400,
        playbackOverlap: false,
        trimmedSamples: 1_600,
        sinceLastPlaybackEndNanoseconds: 300_000_000,
        marginNanoseconds: 100_000_000,
        latency: ReportedAudioLatency(inputNanoseconds: 0, outputNanoseconds: 0)
    )
    #expect(
        playbackFlagCheckLine(trimmed)
            == "turn-audio samples=30400 flagged=false trimmed=1600 since_playback_ms=300 "
            + "margin_ms=100 input_latency_ms=0 output_latency_ms=0"
    )

    // Times round down to whole milliseconds.
    let flagged = TurnPlaybackReport(
        sampleCount: 32_000,
        playbackOverlap: true,
        trimmedSamples: 0,
        sinceLastPlaybackEndNanoseconds: nil,
        marginNanoseconds: 113_999_999,
        latency: ReportedAudioLatency(
            inputNanoseconds: 12_999_999,
            outputNanoseconds: 1_000_000
        )
    )
    #expect(
        playbackFlagCheckLine(flagged)
            == "turn-audio samples=32000 flagged=true trimmed=0 since_playback_ms=none "
            + "margin_ms=113 input_latency_ms=12 output_latency_ms=1"
    )
}

final class PlaybackRenderWaiter: @unchecked Sendable {
    private let stream: AsyncStream<PlaybackFrameIdentity>
    private let continuation: AsyncStream<PlaybackFrameIdentity>.Continuation

    init() {
        (stream, continuation) = AsyncStream.makeStream(
            bufferingPolicy: .bufferingNewest(1)
        )
    }

    func signal(_ identity: PlaybackFrameIdentity) {
        continuation.yield(identity)
    }

    func wait(timeout: Duration) async throws -> PlaybackFrameIdentity {
        try await withThrowingTaskGroup(
            of: PlaybackFrameIdentity.self
        ) { group in
            group.addTask { [stream] in
                for await identity in stream {
                    return identity
                }
                throw CancellationError()
            }
            group.addTask {
                try await Task.sleep(for: timeout)
                throw HardwareAcceptanceError.playbackTimedOut
            }
            defer {
                group.cancelAll()
            }
            let identity = try await group.next()!
            group.cancelAll()
            return identity
        }
    }

    deinit {
        continuation.finish()
    }
}

func withGuaranteedAsyncCleanup<Result: Sendable>(
    operation: () async throws -> Result,
    cleanup: () async -> Void
) async throws -> Result {
    do {
        let result = try await operation()
        await cleanup()
        return result
    } catch {
        await cleanup()
        throw error
    }
}

final class CaptureBufferWaiter: @unchecked Sendable {
    private let stream: AsyncStream<Void>
    private let continuation: AsyncStream<Void>.Continuation

    init() {
        (stream, continuation) = AsyncStream.makeStream(
            bufferingPolicy: .bufferingNewest(1)
        )
    }

    func signal() {
        continuation.yield()
    }

    func wait(timeout: Duration) async throws {
        try await withThrowingTaskGroup(of: Void.self) { group in
            group.addTask { [stream] in
                for await _ in stream {
                    return
                }
                throw CancellationError()
            }
            group.addTask {
                try await Task.sleep(for: timeout)
                throw HardwareAcceptanceError.captureTimedOut
            }
            defer {
                group.cancelAll()
            }
            _ = try await group.next()!
            group.cancelAll()
        }
    }

    deinit {
        continuation.finish()
    }
}

private enum HardwareAcceptanceError: Error {
    case captureTimedOut
    case playbackTimedOut
}

private actor CleanupRecorder {
    private(set) var count = 0

    func run() {
        count += 1
    }
}
