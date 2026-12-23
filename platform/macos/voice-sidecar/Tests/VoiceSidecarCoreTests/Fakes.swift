import Foundation
@testable import VoiceSidecarCore

func fixture(_ relativePath: String) throws -> URL {
    let root = ProcessInfo.processInfo.environment["VOICE_SIDECAR_FIXTURES_DIR"]
        .map { URL(fileURLWithPath: $0, isDirectory: true) }
        ?? URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .appendingPathComponent("../../../../../tests/fixtures/voice-sidecar-v1")
        .standardizedFileURL
    return root.appendingPathComponent(relativePath)
}

func fixtureV2(_ relativePath: String) throws -> URL {
    let root = ProcessInfo.processInfo.environment["VOICE_SIDECAR_V2_FIXTURES_DIR"]
        .map { URL(fileURLWithPath: $0, isDirectory: true) }
        ?? URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .appendingPathComponent("../../../../../tests/fixtures/voice-sidecar-v2")
        .standardizedFileURL
    return root.appendingPathComponent(relativePath)
}

enum TestSupportError: Error {
    case missingFixtureDirectory
    case unexpectedRead
}

actor ChunkedFrameReader: FrameByteReader {
    private var chunks: [Data]
    private(set) var requests: [Int] = []

    init(chunks: [Data]) {
        self.chunks = chunks
    }

    func read(upToCount count: Int) async throws -> Data {
        requests.append(count)
        guard !chunks.isEmpty else {
            return Data()
        }
        var chunk = chunks.removeFirst()
        if chunk.count > count {
            let remainder = chunk.dropFirst(count)
            chunk = Data(chunk.prefix(count))
            chunks.insert(Data(remainder), at: 0)
        }
        return chunk
    }
}

actor DelayedFrameReader: FrameByteReader {
    private var chunks: [Data]
    private let delayNanoseconds: UInt64

    init(chunks: [Data], delayNanoseconds: UInt64 = 10_000_000) {
        self.chunks = chunks
        self.delayNanoseconds = delayNanoseconds
    }

    func read(upToCount count: Int) async throws -> Data {
        try await Task.sleep(nanoseconds: delayNanoseconds)
        guard !chunks.isEmpty else {
            return Data()
        }
        var chunk = chunks.removeFirst()
        if chunk.count > count {
            let remainder = chunk.dropFirst(count)
            chunk = Data(chunk.prefix(count))
            chunks.insert(Data(remainder), at: 0)
        }
        return chunk
    }
}

actor BlockingFrameReader: FrameByteReader {
    private var chunks: [Data]
    private var released = false
    private var releaseContinuations: [CheckedContinuation<Void, Never>] = []

    init(chunks: [Data]) {
        self.chunks = chunks
    }

    func release() {
        released = true
        let continuations = releaseContinuations
        releaseContinuations.removeAll()
        for continuation in continuations {
            continuation.resume()
        }
    }

    func read(upToCount count: Int) async throws -> Data {
        if !released {
            await withCheckedContinuation { continuation in
                releaseContinuations.append(continuation)
            }
        }
        guard !chunks.isEmpty else {
            return Data()
        }
        var chunk = chunks.removeFirst()
        if chunk.count > count {
            let remainder = chunk.dropFirst(count)
            chunk = Data(chunk.prefix(count))
            chunks.insert(Data(remainder), at: 0)
        }
        return chunk
    }
}

actor SuspendedFrameReader: FrameByteReader {
    private var started = false
    private var startContinuations: [CheckedContinuation<Void, Never>] = []
    private var readContinuation: CheckedContinuation<Data, Error>?

    func waitUntilStarted() async {
        if started {
            return
        }
        await withCheckedContinuation { continuation in
            startContinuations.append(continuation)
        }
    }

    func read(upToCount _: Int) async throws -> Data {
        started = true
        let continuations = startContinuations
        startContinuations.removeAll()
        for continuation in continuations {
            continuation.resume()
        }
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                readContinuation = continuation
            }
        } onCancel: {
            Task {
                await self.cancelRead()
            }
        }
    }

    private func cancelRead() {
        readContinuation?.resume(throwing: CancellationError())
        readContinuation = nil
    }
}

actor RecordingByteWriter: FrameByteWriter {
    private(set) var writes: [Data] = []

    func write(_ data: Data) async throws {
        writes.append(data)
    }
}

actor SuspendingByteWriter: FrameByteWriter {
    private(set) var startedCount = 0
    private var startedContinuations: [
        (count: Int, continuation: CheckedContinuation<Void, Never>)
    ] = []
    private var firstWriteContinuation: CheckedContinuation<Void, Never>?

    func waitUntilStarted(_ count: Int) async {
        if startedCount >= count {
            return
        }
        await withCheckedContinuation { continuation in
            startedContinuations.append((count, continuation))
        }
    }

    func releaseFirstWrite() {
        firstWriteContinuation?.resume()
        firstWriteContinuation = nil
    }

    func write(_: Data) async throws {
        startedCount += 1
        let ready = startedContinuations.filter { startedCount >= $0.count }
        startedContinuations.removeAll { startedCount >= $0.count }
        for item in ready {
            item.continuation.resume()
        }
        if startedCount == 1 {
            await withCheckedContinuation { continuation in
                firstWriteContinuation = continuation
            }
        }
    }
}

actor FrameRecorder {
    private(set) var controlFrames: [ChildFrame] = []
    private(set) var mediaFrames: [ChildFrame] = []

    func recordControl(_ frame: ChildFrame) {
        controlFrames.append(frame)
    }

    func recordMedia(_ frame: ChildFrame) {
        mediaFrames.append(frame)
    }
}

actor CallLog {
    private(set) var entries: [String] = []

    func append(_ entry: String) {
        entries.append(entry)
    }

    func clear() {
        entries.removeAll()
    }
}

actor CompletionFlag {
    private(set) var isComplete = false

    func complete() {
        isComplete = true
    }
}

actor RecordingEventSink: SidecarEventSink {
    private let callLog: CallLog?
    private(set) var frames: [ChildFrame] = []

    init(callLog: CallLog? = nil) {
        self.callLog = callLog
    }

    func send(_ frame: ChildFrame) async throws {
        frames.append(frame)
        if let callLog {
            await callLog.append("event.\(frame.kind)")
        }
    }
}

actor RecordingAudioService: SidecarAudioService {
    private let callLog: CallLog?
    private(set) var configurations: [SidecarConfiguration] = []
    private(set) var stopCount = 0
    private(set) var pauseCaptureCount = 0
    private(set) var resumeCaptureCount = 0
    private var startFailure: SidecarServiceFailure?

    init(callLog: CallLog? = nil) {
        self.callLog = callLog
    }

    func setStartFailure(_ failure: SidecarServiceFailure) {
        startFailure = failure
    }

    func start(configuration: SidecarConfiguration) async throws {
        configurations.append(configuration)
        if let callLog {
            await callLog.append("audio.start")
        }
        if let startFailure {
            throw startFailure
        }
    }

    func stop() async {
        stopCount += 1
        if let callLog {
            await callLog.append("audio.stop")
        }
    }

    func pauseCapture() async throws {
        pauseCaptureCount += 1
        if let callLog {
            await callLog.append("audio.pause")
        }
    }

    func resumeCapture() async throws {
        resumeCaptureCount += 1
        if let callLog {
            await callLog.append("audio.resume")
        }
    }
}

actor RecordingDeviceAudioService:
    SidecarAudioService,
    SidecarAudioDeviceStatusProviding
{
    let status: AudioDeviceStatus?
    private(set) var statusLookupCount = 0

    init(status: AudioDeviceStatus?) {
        self.status = status
    }

    func start(configuration _: SidecarConfiguration) async throws {}
    func pauseCapture() async throws {}
    func resumeCapture() async throws {}
    func stop() async {}

    func activeAudioDeviceStatus() async throws -> AudioDeviceStatus {
        statusLookupCount += 1
        guard let status else {
            throw SidecarServiceFailure(
                stage: .audioCapture,
                code: .audioDeviceUnavailable
            )
        }
        return status
    }
}

actor LatencyReportingAudioService:
    SidecarAudioService,
    SidecarAudioLatencyProviding
{
    let latency: ReportedAudioLatency

    init(latency: ReportedAudioLatency) {
        self.latency = latency
    }

    func start(configuration _: SidecarConfiguration) async throws {}
    func pauseCapture() async throws {}
    func resumeCapture() async throws {}
    func stop() async {}

    func reportedAudioLatency() async -> ReportedAudioLatency {
        latency
    }
}

actor RecordingRecognitionService: SidecarRecognitionService {
    private let callLog: CallLog?
    private(set) var preparedConfigurations: [SidecarConfiguration] = []
    private(set) var configurations: [SidecarConfiguration] = []
    private(set) var stopCount = 0
    private var prepareFailure: SidecarServiceFailure?
    private var startFailure: SidecarServiceFailure?

    init(callLog: CallLog? = nil) {
        self.callLog = callLog
    }

    func setStartFailure(_ failure: SidecarServiceFailure) {
        startFailure = failure
    }

    func setPrepareFailure(_ failure: SidecarServiceFailure) {
        prepareFailure = failure
    }

    func prepare(configuration: SidecarConfiguration) async throws {
        preparedConfigurations.append(configuration)
        if let callLog {
            await callLog.append("recognition.prepare")
        }
        if let prepareFailure {
            throw prepareFailure
        }
    }

    func start(configuration: SidecarConfiguration) async throws {
        configurations.append(configuration)
        if let callLog {
            await callLog.append("recognition.start")
        }
        if let startFailure {
            throw startFailure
        }
    }

    func stop() async {
        stopCount += 1
        if let callLog {
            await callLog.append("recognition.stop")
        }
    }
}

/// Suspends at one chosen step until released. As both backends do, it
/// refuses to prepare again until it has been stopped.
actor SuspendingRecognitionService: SidecarRecognitionService {
    enum Step: Sendable {
        case prepare
        case stop
    }

    private(set) var startCount = 0
    private(set) var stopCount = 0
    private var isPrepared = false
    private var suspendedStep: Step?
    private var isSuspended = false
    private var suspensionWaiters: [CheckedContinuation<Void, Never>] = []
    private var continuations: [CheckedContinuation<Void, Never>] = []

    func suspend(at step: Step) {
        suspendedStep = step
    }

    func waitUntilSuspended() async {
        if isSuspended {
            return
        }
        await withCheckedContinuation { continuation in
            suspensionWaiters.append(continuation)
        }
    }

    func release() {
        suspendedStep = nil
        isSuspended = false
        let suspended = continuations
        continuations.removeAll()
        for continuation in suspended {
            continuation.resume()
        }
    }

    func prepare(configuration _: SidecarConfiguration) async throws {
        guard !isPrepared else {
            throw SidecarServiceFailure(stage: .speechRecognizer, code: .invalidState)
        }
        await suspendIfAsked(at: .prepare)
        isPrepared = true
    }

    func start(configuration _: SidecarConfiguration) async throws {
        startCount += 1
    }

    func stop() async {
        stopCount += 1
        await suspendIfAsked(at: .stop)
        isPrepared = false
    }

    private func suspendIfAsked(at step: Step) async {
        guard suspendedStep == step else {
            return
        }
        isSuspended = true
        let waiters = suspensionWaiters
        suspensionWaiters.removeAll()
        for waiter in waiters {
            waiter.resume()
        }
        await withCheckedContinuation { continuation in
            continuations.append(continuation)
        }
    }
}

actor RecordingPlaybackService: SidecarPlaybackService {
    private let callLog: CallLog?
    private(set) var frames: [PCMFrame] = []
    private(set) var flushedGenerations: [UInt64] = []
    private(set) var stopCount = 0
    var enqueueFailure: SidecarServiceFailure?
    var flushFailure: SidecarServiceFailure?

    init(callLog: CallLog? = nil) {
        self.callLog = callLog
    }

    func setEnqueueFailure(_ failure: SidecarServiceFailure) {
        enqueueFailure = failure
    }

    func enqueue(_ frame: PCMFrame) async throws {
        if let enqueueFailure {
            throw enqueueFailure
        }
        frames.append(frame)
        if let callLog {
            await callLog.append("playback.enqueue.\(frame.sequence)")
        }
    }

    func flush(throughGenerationID generationID: UInt64) async throws {
        if let flushFailure {
            throw flushFailure
        }
        flushedGenerations.append(generationID)
        if let callLog {
            await callLog.append("playback.flush.\(generationID)")
        }
    }

    func stop() async {
        stopCount += 1
        if let callLog {
            await callLog.append("playback.stop")
        }
    }
}

actor SuspendingAudioService: SidecarAudioService {
    private(set) var startCount = 0
    private(set) var stopCount = 0
    private var startContinuations: [CheckedContinuation<Void, Never>] = []
    private var startCountWaiters: [
        (count: Int, continuation: CheckedContinuation<Void, Never>)
    ] = []

    func waitUntilStarted(_ count: Int = 1) async {
        if startCount >= count {
            return
        }
        await withCheckedContinuation { continuation in
            startCountWaiters.append((count, continuation))
        }
    }

    func releaseStarts() {
        let continuations = startContinuations
        startContinuations.removeAll()
        for continuation in continuations {
            continuation.resume()
        }
    }

    func start(configuration _: SidecarConfiguration) async throws {
        startCount += 1
        let ready = startCountWaiters.filter { startCount >= $0.count }
        startCountWaiters.removeAll { startCount >= $0.count }
        for item in ready {
            item.continuation.resume()
        }
        await withCheckedContinuation { continuation in
            startContinuations.append(continuation)
        }
    }

    func pauseCapture() async throws {}

    func resumeCapture() async throws {}

    func stop() async {
        stopCount += 1
    }
}

actor ControllablePlaybackService: SidecarPlaybackService {
    private(set) var frames: [PCMFrame] = []
    private(set) var flushedGenerations: [UInt64] = []
    private(set) var stopCount = 0
    private var suspendEnqueue = false
    private var suspendFlush = false
    private var enqueueStarted = false
    private var flushStarted = false
    private var enqueueStartWaiters: [CheckedContinuation<Void, Never>] = []
    private var flushStartWaiters: [CheckedContinuation<Void, Never>] = []
    private var enqueueContinuations: [CheckedContinuation<Void, Never>] = []
    private var flushContinuations: [CheckedContinuation<Void, Never>] = []

    func setSuspendEnqueue(_ value: Bool) {
        suspendEnqueue = value
    }

    func setSuspendFlush(_ value: Bool) {
        suspendFlush = value
    }

    func waitUntilEnqueueStarted() async {
        if enqueueStarted {
            return
        }
        await withCheckedContinuation { continuation in
            enqueueStartWaiters.append(continuation)
        }
    }

    func waitUntilFlushStarted() async {
        if flushStarted {
            return
        }
        await withCheckedContinuation { continuation in
            flushStartWaiters.append(continuation)
        }
    }

    func releaseEnqueues() {
        suspendEnqueue = false
        let continuations = enqueueContinuations
        enqueueContinuations.removeAll()
        for continuation in continuations {
            continuation.resume()
        }
    }

    func releaseFlushes() {
        suspendFlush = false
        let continuations = flushContinuations
        flushContinuations.removeAll()
        for continuation in continuations {
            continuation.resume()
        }
    }

    func enqueue(_ frame: PCMFrame) async throws {
        frames.append(frame)
        enqueueStarted = true
        let waiters = enqueueStartWaiters
        enqueueStartWaiters.removeAll()
        for continuation in waiters {
            continuation.resume()
        }
        if suspendEnqueue {
            await withCheckedContinuation { continuation in
                enqueueContinuations.append(continuation)
            }
        }
    }

    func flush(throughGenerationID generationID: UInt64) async throws {
        flushedGenerations.append(generationID)
        flushStarted = true
        let waiters = flushStartWaiters
        flushStartWaiters.removeAll()
        for continuation in waiters {
            continuation.resume()
        }
        if suspendFlush {
            await withCheckedContinuation { continuation in
                flushContinuations.append(continuation)
            }
        }
    }

    func stop() async {
        stopCount += 1
    }
}

/// An uptime clock the test sets by hand, in nanoseconds.
final class ManualClock: @unchecked Sendable {
    private let lock = NSLock()
    private var nanoseconds: UInt64

    init(_ nanoseconds: UInt64 = 0) {
        self.nanoseconds = nanoseconds
    }

    func set(_ nanoseconds: UInt64) {
        lock.withLock {
            self.nanoseconds = nanoseconds
        }
    }

    var read: @Sendable () -> UInt64 {
        { [self] in
            lock.withLock { nanoseconds }
        }
    }
}

func waitUntil(
    timeout: Duration = .seconds(30),
    condition: @escaping @Sendable () async -> Bool
) async -> Bool {
    let clock = ContinuousClock()
    let deadline = clock.now.advanced(by: timeout)
    while clock.now < deadline {
        if await condition() {
            return true
        }
        try? await Task.sleep(for: .milliseconds(1))
    }
    return await condition()
}

func pcmFrame(
    turnID: UInt64? = nil,
    generationID: UInt64 = 1,
    utteranceID: UInt64 = 1,
    sequence: UInt64 = 0,
    format: PCMFormat = PCMFormat(
        sampleRateHz: 24_000,
        channels: 1,
        sampleFormat: .signed16LittleEndian
    ),
    byteCount: Int = 960
) throws -> PCMFrame {
    try PCMFrame(
        turnID: turnID ?? generationID,
        generationID: generationID,
        utteranceID: utteranceID,
        sequence: sequence,
        format: format,
        bytes: Data(repeating: 0, count: byteCount)
    )
}

extension Data {
    mutating func appendBigEndian(_ value: UInt16) {
        append(UInt8(truncatingIfNeeded: value >> 8))
        append(UInt8(truncatingIfNeeded: value))
    }

    mutating func appendBigEndian(_ value: UInt32) {
        append(UInt8(truncatingIfNeeded: value >> 24))
        append(UInt8(truncatingIfNeeded: value >> 16))
        append(UInt8(truncatingIfNeeded: value >> 8))
        append(UInt8(truncatingIfNeeded: value))
    }

    mutating func appendBigEndian(_ value: UInt64) {
        append(UInt8(truncatingIfNeeded: value >> 56))
        append(UInt8(truncatingIfNeeded: value >> 48))
        append(UInt8(truncatingIfNeeded: value >> 40))
        append(UInt8(truncatingIfNeeded: value >> 32))
        append(UInt8(truncatingIfNeeded: value >> 24))
        append(UInt8(truncatingIfNeeded: value >> 16))
        append(UInt8(truncatingIfNeeded: value >> 8))
        append(UInt8(truncatingIfNeeded: value))
    }
}
