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

/// A person answers three tones; under each round's marker it prints what the
/// session decided for every turn it sent. Only counts and times are printed.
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
    let reports = TurnPlaybackReportQueue()
    let failureController = SidecarFailureController(
        session: session,
        exitHandler: {
            reports.markSessionFailed()
        }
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
            try await runPlaybackFlagCheckRounds(
                3,
                reports: reports,
                playTone: { round in
                    let frame = ChildFrame(
                        audioSessionID: sessionID,
                        frame: try toneFrame(generationID: round)
                    ).atVersion(ChildProtocol.turnAudioVersion)
                    do {
                        try await session.handleMedia(frame)
                    } catch {
                        // As in the sidecar's media loop, a media error ends
                        // the session.
                        await failureController.terminate(
                            with: error,
                            fallbackSessionID: sessionID
                        )
                        throw error
                    }
                },
                printLine: { print($0) }
            )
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

/// How long the hardware check waits for the person's turns.
private struct PlaybackFlagCheckTiming {
    /// How long a round waits for its first turn, from the start of its tone.
    let roundWait: Duration
    /// How long a round stays open after its first turn, for any further one.
    let roundSettle: Duration
    /// How long the check keeps printing turns after the last round.
    let finalWait: Duration

    static let person = PlaybackFlagCheckTiming(
        roundWait: .seconds(30),
        roundSettle: .seconds(3),
        finalWait: .seconds(5)
    )
}

/// Plays each round's tone after a marker line and prints every report as it
/// arrives, so the lines under a marker are the turns of that round. A round
/// with none prints `turn-audio none`. Reports after the last round are
/// printed for `finalWait`. A failed session prints one line and throws; a
/// tone that fails while the session is still up rethrows its own error.
private func runPlaybackFlagCheckRounds(
    _ rounds: UInt64,
    reports: TurnPlaybackReportQueue,
    timing: PlaybackFlagCheckTiming = .person,
    playTone: (UInt64) async throws -> Void,
    printLine: (String) -> Void
) async throws {
    func sessionFailed() -> HardwareAcceptanceError {
        printLine("playback-flag-check session-failed")
        return .sessionFailed
    }
    /// Prints reports until the deadline, or until `settle` after the first.
    func printReports(
        until deadline: ContinuousClock.Instant,
        settle: Duration?
    ) async throws -> Int {
        var deadline = deadline
        var printed = 0
        while let report = try await reports.next(before: deadline) {
            printLine(playbackFlagCheckLine(report))
            if printed == 0, let settle {
                deadline = min(deadline, .now + settle)
            }
            printed += 1
        }
        if reports.sessionFailed {
            throw sessionFailed()
        }
        return printed
    }

    for round in 1...rounds {
        printLine("playback-flag-check round=\(round)")
        let toneStart = ContinuousClock.now
        do {
            try await playTone(round)
        } catch {
            if reports.sessionFailed {
                throw sessionFailed()
            }
            throw error
        }
        let printed = try await printReports(
            until: toneStart + timing.roundWait,
            settle: timing.roundSettle
        )
        if printed == 0 {
            printLine("turn-audio none")
        }
    }
    _ = try await printReports(until: .now + timing.finalWait, settle: nil)
}

/// The session's turn reports, taken one at a time in the order they came.
private final class TurnPlaybackReportQueue: @unchecked Sendable {
    private let lock = NSLock()
    private var reports: [TurnPlaybackReport] = []
    private var failed = false

    func append(_ report: TurnPlaybackReport) {
        lock.withLock { reports.append(report) }
    }

    func markSessionFailed() {
        lock.withLock { failed = true }
    }

    var sessionFailed: Bool {
        lock.withLock { failed }
    }

    /// The next report, or nil at the deadline or once the session has
    /// failed with no report left.
    func next(before deadline: ContinuousClock.Instant) async throws -> TurnPlaybackReport? {
        while true {
            let (report, failed) = lock.withLock {
                (reports.isEmpty ? nil : reports.removeFirst(), self.failed)
            }
            if let report {
                return report
            }
            guard !failed, ContinuousClock.now < deadline else {
                return nil
            }
            try await Task.sleep(for: .milliseconds(20))
        }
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

/// A report told apart from others by its sample count alone.
private func report(samples: Int) -> TurnPlaybackReport {
    TurnPlaybackReport(
        sampleCount: samples,
        playbackOverlap: false,
        trimmedSamples: 0,
        sinceLastPlaybackEndNanoseconds: nil,
        marginNanoseconds: 100_000_000,
        latency: ReportedAudioLatency(inputNanoseconds: 0, outputNanoseconds: 0)
    )
}

private let shortCheckTiming = PlaybackFlagCheckTiming(
    roundWait: .milliseconds(200),
    roundSettle: .milliseconds(100),
    finalWait: .milliseconds(100)
)

@Test
func theHardwareCheckPrintsEveryReportUnderItsRound() async throws {
    let reports = TurnPlaybackReportQueue()
    var lines: [String] = []
    try await runPlaybackFlagCheckRounds(
        3,
        reports: reports,
        timing: shortCheckTiming,
        playTone: { round in
            switch round {
            case 1:
                // A sentence split in two by a long pause.
                reports.append(report(samples: 1))
                reports.append(report(samples: 2))
            default:
                break
            }
        },
        printLine: { line in
            // A turn that finalizes after the last round's wait: it is
            // queued once round 3 has printed that it saw no turn.
            if line == "turn-audio none",
                lines.last == "playback-flag-check round=3"
            {
                reports.append(report(samples: 3))
            }
            lines.append(line)
        }
    )

    #expect(
        lines == [
            "playback-flag-check round=1",
            playbackFlagCheckLine(report(samples: 1)),
            playbackFlagCheckLine(report(samples: 2)),
            "playback-flag-check round=2",
            "turn-audio none",
            "playback-flag-check round=3",
            "turn-audio none",
            playbackFlagCheckLine(report(samples: 3)),
        ]
    )
}

@Test
func theHardwareCheckStopsWithALineWhenTheSessionFails() async throws {
    let reports = TurnPlaybackReportQueue()
    var lines: [String] = []
    await #expect(throws: HardwareAcceptanceError.sessionFailed) {
        try await runPlaybackFlagCheckRounds(
            3,
            reports: reports,
            timing: shortCheckTiming,
            playTone: { round in
                if round == 1 {
                    reports.append(report(samples: 1))
                } else {
                    reports.markSessionFailed()
                }
            },
            printLine: { lines.append($0) }
        )
    }

    #expect(
        lines == [
            "playback-flag-check round=1",
            playbackFlagCheckLine(report(samples: 1)),
            "playback-flag-check round=2",
            "playback-flag-check session-failed",
        ]
    )
}

private enum ToneTestError: Error {
    case unbuildable
}

@Test
func aToneThatFailsTheSessionPrintsTheSessionFailedLine() async throws {
    let reports = TurnPlaybackReportQueue()
    var lines: [String] = []
    await #expect(throws: HardwareAcceptanceError.sessionFailed) {
        try await runPlaybackFlagCheckRounds(
            3,
            reports: reports,
            timing: shortCheckTiming,
            playTone: { _ in
                reports.markSessionFailed()
                throw ToneTestError.unbuildable
            },
            printLine: { lines.append($0) }
        )
    }

    #expect(
        lines == [
            "playback-flag-check round=1",
            "playback-flag-check session-failed",
        ]
    )
}

@Test
func aToneThatFailsWhileTheSessionIsUpRethrowsItsOwnError() async throws {
    let reports = TurnPlaybackReportQueue()
    var lines: [String] = []
    await #expect(throws: ToneTestError.unbuildable) {
        try await runPlaybackFlagCheckRounds(
            3,
            reports: reports,
            timing: shortCheckTiming,
            playTone: { _ in
                throw ToneTestError.unbuildable
            },
            printLine: { lines.append($0) }
        )
    }

    #expect(lines == ["playback-flag-check round=1"])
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
    case sessionFailed
}

private actor CleanupRecorder {
    private(set) var count = 0

    func run() {
        count += 1
    }
}
