import Foundation
import NaturalLanguage
import VoiceSidecarCore
import os
@preconcurrency import WhisperKit

struct UnicodeTokenSplitter {
    static func split(
        tokens: [Int],
        decode: ([Int]) -> String
    ) -> (words: [String], wordTokens: [[Int]]) {
        let decodedFull = decode(tokens)
        let replacementString = "\u{fffd}"
        var words: [String] = []
        var wordTokens: [[Int]] = []
        var currentTokens: [Int] = []

        for token in tokens {
            currentTokens.append(token)
            let decoded = decode(currentTokens)
            let replacementExistsInFullText =
                decoded.range(of: replacementString).map {
                    replacementExists(
                        decodedRange: $0,
                        decoded: decoded,
                        decodedFull: decodedFull,
                        replacementString: replacementString
                    )
                } ?? false
            if !decoded.contains(replacementString)
                || replacementExistsInFullText
            {
                words.append(decoded)
                wordTokens.append(currentTokens)
                currentTokens = []
            }
        }
        return (words, wordTokens)
    }

    private static func replacementExists(
        decodedRange: Range<String.Index>,
        decoded: String,
        decodedFull: String,
        replacementString: String
    ) -> Bool {
        guard
            let decodedLower = decodedRange.lowerBound.samePosition(
                in: decoded.utf8
            ),
            let decodedUpper = decodedRange.upperBound.samePosition(
                in: decoded.utf8
            )
        else {
            return false
        }
        let lowerOffset = decoded.utf8.distance(
            from: decoded.utf8.startIndex,
            to: decodedLower
        )
        let upperOffset = decoded.utf8.distance(
            from: decoded.utf8.startIndex,
            to: decodedUpper
        )
        guard
            let fullLower = decodedFull.utf8.index(
                decodedFull.utf8.startIndex,
                offsetBy: lowerOffset,
                limitedBy: decodedFull.utf8.endIndex
            ),
            let fullUpper = decodedFull.utf8.index(
                decodedFull.utf8.startIndex,
                offsetBy: upperOffset,
                limitedBy: decodedFull.utf8.endIndex
            )
        else {
            return false
        }
        return decodedFull.utf8[fullLower..<fullUpper].elementsEqual(
            replacementString.utf8
        )
    }
}

public final class OfflineWhisperTokenizer:
    WhisperTokenizer,
    @unchecked Sendable
{
    private let tokenizer: TokenizerWrapper
    public let specialTokens: SpecialTokens
    public let allLanguageTokens: Set<Int>

    private init(tokenizer: TokenizerWrapper) {
        self.tokenizer = tokenizer
        let specialTokens = SpecialTokens(
            endToken: tokenizer.convertTokenToId("<|endoftext|>") ?? 50_257,
            englishToken: tokenizer.convertTokenToId("<|en|>") ?? 50_259,
            noSpeechToken: tokenizer.convertTokenToId("<|nospeech|>") ?? 50_362,
            noTimestampsToken:
                tokenizer.convertTokenToId("<|notimestamps|>") ?? 50_363,
            specialTokenBegin:
                tokenizer.convertTokenToId("<|endoftext|>") ?? 50_257,
            startOfPreviousToken:
                tokenizer.convertTokenToId("<|startofprev|>") ?? 50_361,
            startOfTranscriptToken:
                tokenizer.convertTokenToId("<|startoftranscript|>") ?? 50_258,
            timeTokenBegin:
                tokenizer.convertTokenToId("<|0.00|>") ?? 50_364,
            transcribeToken:
                tokenizer.convertTokenToId("<|transcribe|>") ?? 50_359,
            translateToken:
                tokenizer.convertTokenToId("<|translate|>") ?? 50_358,
            whitespaceToken: tokenizer.convertTokenToId(" ") ?? 220
        )
        self.specialTokens = specialTokens
        allLanguageTokens = Set(
            Constants.languages.values
                .compactMap {
                    tokenizer.convertTokenToId("<|\($0)|>")
                }
                .filter { $0 > specialTokens.specialTokenBegin }
        )
    }

    public static func load(
        from modelFolder: URL
    ) async throws -> OfflineWhisperTokenizer {
        let tokenizer = try await AutoTokenizerWrapper.from(
            modelFolder: modelFolder,
            strict: true
        )
        return OfflineWhisperTokenizer(tokenizer: tokenizer)
    }

    public func encode(text: String) -> [Int] {
        tokenizer.encode(text: text)
    }

    public func decode(tokens: [Int]) -> String {
        tokenizer.decode(tokens: tokens)
    }

    public func convertTokenToId(_ token: String) -> Int? {
        tokenizer.convertTokenToId(token)
    }

    public func convertIdToToken(_ id: Int) -> String? {
        tokenizer.convertIdToToken(id)
    }

    public func splitToWordTokens(
        tokenIds: [Int]
    ) -> (words: [String], wordTokens: [[Int]]) {
        let decodedWords = tokenizer.decode(
            tokens: tokenIds.filter {
                $0 < specialTokens.specialTokenBegin
            }
        )
        let recognizer = NLLanguageRecognizer()
        recognizer.processString(decodedWords)
        if ["zh", "ja", "th", "lo", "my", "yue"].contains(
            recognizer.dominantLanguage?.rawValue
        ) {
            return splitTokensOnUnicode(tokens: tokenIds)
        }
        return splitTokensOnSpaces(tokens: tokenIds)
    }

    private func splitTokensOnUnicode(
        tokens: [Int]
    ) -> (words: [String], wordTokens: [[Int]]) {
        UnicodeTokenSplitter.split(tokens: tokens) {
            tokenizer.decode(tokens: $0)
        }
    }

    private func splitTokensOnSpaces(
        tokens: [Int]
    ) -> (words: [String], wordTokens: [[Int]]) {
        let (subwords, subwordTokensList) =
            splitTokensOnUnicode(tokens: tokens)
        var words: [String] = []
        var wordTokens: [[Int]] = []

        for (subword, subwordTokens) in zip(
            subwords,
            subwordTokensList
        ) {
            let special =
                subwordTokens.first! >= specialTokens.specialTokenBegin
            let withSpace = subword.hasPrefix(" ")
            let stripped = subword.trimmingCharacters(in: .whitespaces)
            let punctuation =
                UnicodeScalar(stripped).map {
                    CharacterSet.punctuationCharacters.contains($0)
                } ?? false
            if special || withSpace || punctuation || words.isEmpty {
                words.append(subword)
                wordTokens.append(subwordTokens)
            } else {
                words[words.count - 1] += subword
                wordTokens[words.count - 1].append(
                    contentsOf: subwordTokens
                )
            }
        }
        return (words, wordTokens)
    }
}

public enum RecognitionWorkerCompletion: Equatable, Sendable {
    case stopped
    case failed(SidecarServiceFailure)
}

public enum RecognitionBatchEnqueueResult: Equatable, Sendable {
    case queued
    case coalescedPartial
    case evictedPartial
    case droppedPartial
    case finalOverflow
    case terminated
}

private enum RecognitionPipelineItem {
    case batch([RecognitionHypothesis])
    case turnEnded(RecognitionTurnEnd)

    var isPartialBatch: Bool {
        guard case .batch(let batch) = self else {
            return false
        }
        return batch.allSatisfy { !$0.engineFinal }
    }
}

private final class RecognitionBatchMailbox: @unchecked Sendable {
    private let capacity: Int
    private let lock = NSLock()
    private let notifications: AsyncStream<Void>
    private let continuation: AsyncStream<Void>.Continuation
    private var items: [RecognitionPipelineItem] = []
    private var batchCount = 0
    private var terminal: RecognitionWorkerCompletion?
    private var maximumCount = 0

    var stream: AsyncStream<Void> {
        notifications
    }

    var pendingCount: Int {
        lock.withLock { items.count }
    }

    var maximumPendingCount: Int {
        lock.withLock { maximumCount }
    }

    init(capacity: Int) {
        self.capacity = max(1, capacity)
        (notifications, continuation) = AsyncStream.makeStream(
            bufferingPolicy: .bufferingNewest(1)
        )
    }

    func enqueue(
        _ batch: [RecognitionHypothesis]
    ) -> RecognitionBatchEnqueueResult {
        guard !batch.isEmpty else {
            return .queued
        }
        let result = lock.withLock {
            guard terminal == nil else {
                return RecognitionBatchEnqueueResult.terminated
            }
            let containsFinal = batch.contains(where: \.engineFinal)
            if !containsFinal, items.last?.isPartialBatch == true {
                items[items.count - 1] = .batch(batch)
                return .coalescedPartial
            }
            if batchCount < capacity {
                append(.batch(batch))
                return .queued
            }
            if !containsFinal {
                return .droppedPartial
            }
            if let partialIndex = items.firstIndex(where: \.isPartialBatch) {
                items.remove(at: partialIndex)
                batchCount -= 1
                append(.batch(batch))
                return .evictedPartial
            }
            terminal = .failed(
                SidecarServiceFailure(
                    stage: .speechRecognizer,
                    code: .recognitionFailed
                )
            )
            return .finalOverflow
        }
        continuation.yield()
        if result == .finalOverflow {
            continuation.finish()
        }
        return result
    }

    /// A turn end is never dropped and does not count against the capacity,
    /// which bounds hypothesis batches: at most one is queued per turn.
    func enqueueTurnEnded(
        _ end: RecognitionTurnEnd
    ) -> RecognitionBatchEnqueueResult {
        let result = lock.withLock {
            guard terminal == nil else {
                return RecognitionBatchEnqueueResult.terminated
            }
            append(.turnEnded(end))
            return .queued
        }
        continuation.yield()
        return result
    }

    func dequeue() -> RecognitionPipelineItem? {
        lock.withLock {
            guard !items.isEmpty else {
                return nil
            }
            let item = items.removeFirst()
            if case .batch = item {
                batchCount -= 1
            }
            return item
        }
    }

    func completionIfDrained() -> RecognitionWorkerCompletion? {
        lock.withLock {
            items.isEmpty ? terminal : nil
        }
    }

    func finish(
        with completion: RecognitionWorkerCompletion = .stopped
    ) {
        lock.withLock {
            if terminal == nil {
                terminal = completion
            }
        }
        continuation.finish()
    }

    func cancel() {
        lock.withLock {
            items.removeAll(keepingCapacity: true)
            batchCount = 0
            terminal = .stopped
        }
        continuation.finish()
    }

    private func append(_ item: RecognitionPipelineItem) {
        items.append(item)
        if case .batch = item {
            batchCount += 1
        }
        maximumCount = max(maximumCount, items.count)
    }
}

/// Publishes recognition hypotheses, and the turn ends between them, in the
/// order they were enqueued.
public final class OrderedRecognitionBatchPipeline: @unchecked Sendable {
    public typealias Handler =
        @Sendable ([RecognitionHypothesis]) async throws -> Void
    public typealias TurnEndedHandler =
        @Sendable (RecognitionTurnEnd) async throws -> Void

    private let mailbox: RecognitionBatchMailbox
    private let stateLock = NSLock()
    private var consumer: Task<RecognitionWorkerCompletion, Never>?

    public var pendingCount: Int {
        mailbox.pendingCount
    }

    public var maximumPendingCount: Int {
        mailbox.maximumPendingCount
    }

    public init(capacity: Int) {
        mailbox = RecognitionBatchMailbox(capacity: capacity)
    }

    @discardableResult
    public func start(
        _ handler: @escaping Handler,
        onTurnEnded turnEndedHandler: @escaping TurnEndedHandler = { _ in }
    ) -> Task<RecognitionWorkerCompletion, Never> {
        stateLock.withLock {
            if let consumer {
                return consumer
            }
            let mailbox = mailbox
            let deliver: @Sendable (RecognitionPipelineItem) async throws -> Void = {
                switch $0 {
                case .batch(let batch):
                    try await handler(batch)
                case .turnEnded(let end):
                    try await turnEndedHandler(end)
                }
            }
            let task = Task<RecognitionWorkerCompletion, Never> {
                for await _ in mailbox.stream {
                    while let item = mailbox.dequeue() {
                        guard !Task.isCancelled else {
                            return .stopped
                        }
                        do {
                            try await deliver(item)
                        } catch {
                            let failure = SidecarServiceFailure(
                                stage: .speechRecognizer,
                                code: .recognitionFailed
                            )
                            mailbox.finish(with: .failed(failure))
                            return .failed(failure)
                        }
                    }
                    if let completion = mailbox.completionIfDrained() {
                        return completion
                    }
                }
                while let item = mailbox.dequeue() {
                    do {
                        try await deliver(item)
                    } catch {
                        let failure = SidecarServiceFailure(
                            stage: .speechRecognizer,
                            code: .recognitionFailed
                        )
                        mailbox.finish(with: .failed(failure))
                        return .failed(failure)
                    }
                }
                return mailbox.completionIfDrained() ?? .stopped
            }
            consumer = task
            return task
        }
    }

    @discardableResult
    public func enqueue(
        _ batch: [RecognitionHypothesis]
    ) -> RecognitionBatchEnqueueResult {
        mailbox.enqueue(batch)
    }

    /// Queues a turn end behind every hypothesis already enqueued, so it is
    /// published after them and before any enqueued later.
    @discardableResult
    public func enqueueTurnEnded(
        _ end: RecognitionTurnEnd
    ) -> RecognitionBatchEnqueueResult {
        mailbox.enqueueTurnEnded(end)
    }

    public func fail(_ failure: SidecarServiceFailure) {
        mailbox.finish(with: .failed(failure))
    }

    public func finish() async -> RecognitionWorkerCompletion {
        mailbox.finish()
        let task = stateLock.withLock { consumer }
        let completion = await task?.value ?? .stopped
        stateLock.withLock {
            consumer = nil
        }
        return completion
    }

    public func cancel() async {
        mailbox.cancel()
        let task = stateLock.withLock {
            let task = consumer
            consumer = nil
            return task
        }
        task?.cancel()
        _ = await task?.value
    }
}

final class RecognitionWorkerStopState: @unchecked Sendable {
    private enum State {
        case running
        case restarting
        case stopping
    }

    private let lock = NSLock()
    private var state = State.running

    var isStopping: Bool {
        lock.withLock { state == .stopping }
    }

    var isRestarting: Bool {
        lock.withLock { state == .restarting }
    }

    var isWorkerExitExpected: Bool {
        lock.withLock { state != .running }
    }

    func beginRestart() -> Bool {
        lock.withLock {
            guard state == .running else {
                return false
            }
            state = .restarting
            return true
        }
    }

    func finishRestart() {
        lock.withLock {
            if state == .restarting {
                state = .running
            }
        }
    }

    func beginStopping() {
        lock.withLock {
            state = .stopping
        }
    }
}

func runRecognitionWorker(
    stopState: RecognitionWorkerStopState,
    operation: @escaping @Sendable () async throws -> Void
) async -> RecognitionWorkerCompletion {
    do {
        try await operation()
    } catch {
        if stopState.isWorkerExitExpected || Task.isCancelled {
            return .stopped
        }
        return .failed(
            SidecarServiceFailure(
                stage: .speechRecognizer,
                code: .recognitionFailed
            )
        )
    }
    if stopState.isWorkerExitExpected || Task.isCancelled {
        return .stopped
    }
    return .failed(
        SidecarServiceFailure(
            stage: .speechRecognizer,
            code: .recognitionFailed
        )
    )
}

@discardableResult
func monitorRecognitionWorker(
    _ worker: Task<RecognitionWorkerCompletion, Never>,
    failureHandler: @escaping @Sendable (SidecarServiceFailure) async -> Void
) -> Task<Void, Never> {
    Task {
        let completion = await worker.value
        guard case .failed(let failure) = completion else {
            return
        }
        await failureHandler(failure)
    }
}

public actor SidecarFailureController {
    private let session: SidecarSession
    private let exitHandler: @Sendable () -> Void
    private var terminating = false
    private var recoveringRecognition = false

    public init(
        session: SidecarSession,
        exitHandler: @escaping @Sendable () -> Void
    ) {
        self.session = session
        self.exitHandler = exitHandler
    }

    public func perform(
        fallbackSessionID: UInt64 = 0,
        _ operation: @Sendable () async throws -> Void
    ) async {
        guard !terminating else {
            return
        }
        do {
            try await operation()
        } catch {
            await terminate(
                with: error,
                fallbackSessionID: fallbackSessionID
            )
        }
    }

    public func performBool(
        fallbackSessionID: UInt64 = 0,
        _ operation: @Sendable () async throws -> Bool
    ) async -> Bool {
        guard !terminating else {
            return false
        }
        do {
            return try await operation()
        } catch {
            await terminate(
                with: error,
                fallbackSessionID: fallbackSessionID
            )
            return false
        }
    }

    public func terminate(
        with error: any Error,
        fallbackSessionID: UInt64
    ) async {
        guard !terminating else {
            return
        }
        terminating = true
        do {
            try await session.terminateFromServiceFailure(
                error,
                fallbackSessionID: fallbackSessionID
            )
        } catch {}
        exitHandler()
    }

    public func reportRecoverableRecognitionFailure(
        _ failure: SidecarServiceFailure,
        fallbackSessionID: UInt64
    ) async {
        guard !terminating, !recoveringRecognition else {
            return
        }
        recoveringRecognition = true
        defer {
            recoveringRecognition = false
        }
        do {
            try await session.recoverFromRecognitionFailure(
                failure,
                fallbackSessionID: fallbackSessionID
            )
        } catch {
            await terminate(
                with: error,
                fallbackSessionID: fallbackSessionID
            )
        }
    }
}

public struct RecognitionSegmentSnapshot: Equatable, Sendable {
    public let id: Int
    public let text: String

    public init(id: Int, text: String) {
        self.id = id
        self.text = text
    }
}

public struct RecognitionStateSnapshot: Equatable, Sendable {
    public let currentText: String
    public let confirmedSegments: [RecognitionSegmentSnapshot]
    public let unconfirmedSegments: [RecognitionSegmentSnapshot]
    /// The size of the audio buffer the latest pass started on.
    public let lastBufferSize: Int

    public init(
        currentText: String = "",
        confirmedSegments: [RecognitionSegmentSnapshot] = [],
        unconfirmedSegments: [RecognitionSegmentSnapshot] = [],
        lastBufferSize: Int = 0
    ) {
        self.currentText = currentText
        self.confirmedSegments = confirmedSegments
        self.unconfirmedSegments = unconfirmedSegments
        self.lastBufferSize = lastBufferSize
    }
}

public struct RecognitionMapper: Sendable {
    public init() {}

    public func changes(
        from oldState: RecognitionStateSnapshot,
        to newState: RecognitionStateSnapshot
    ) -> [RecognitionHypothesis] {
        var changes: [RecognitionHypothesis] = []
        let confirmedCount = min(
            oldState.confirmedSegments.count,
            newState.confirmedSegments.count
        )
        for (offset, segment) in newState.confirmedSegments
            .dropFirst(confirmedCount)
            .enumerated()
        {
            guard
                !segment.text.trimmingCharacters(
                    in: .whitespacesAndNewlines
                ).isEmpty,
                containsRecognizableContent(segment.text)
            else {
                continue
            }
            changes.append(
                RecognitionHypothesis(
                    segmentID: UInt64(confirmedCount + offset + 1),
                    text: segment.text,
                    engineFinal: true
                )
            )
        }

        let oldPartial = partialText(oldState)
        let newPartial = partialText(newState)
        if newPartial != oldPartial,
            let newPartial,
            let segmentID = partialSegmentID(newState)
        {
            changes.append(
                RecognitionHypothesis(
                    segmentID: segmentID,
                    text: newPartial,
                    engineFinal: false
                )
            )
        }
        return changes
    }

    private func partialText(
        _ state: RecognitionStateSnapshot
    ) -> String? {
        let currentText = state.currentText
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if !currentText.isEmpty,
            currentText != "Waiting for speech...",
            containsRecognizableContent(currentText)
        {
            return state.currentText
        }
        let unconfirmed = state.unconfirmedSegments
            .map(\.text)
            .joined()
        guard
            !unconfirmed.trimmingCharacters(
                in: .whitespacesAndNewlines
            ).isEmpty,
            containsRecognizableContent(unconfirmed)
        else {
            return nil
        }
        return unconfirmed
    }

    private func partialSegmentID(
        _ state: RecognitionStateSnapshot
    ) -> UInt64? {
        UInt64(
            state.confirmedSegments.count
                + max(0, state.unconfirmedSegments.count - 1)
                + 1
        )
    }
}

/// Maps one transcriber's state changes, in order, without the progress that
/// reaches the state after its pass confirmed a segment. WhisperKit hands
/// progress on through unordered low-priority tasks; published late, it is a
/// partial of a next segment nobody spoke, and the turn waits for its final.
struct RecognitionChangeFilter: Sendable {
    private let mapper: RecognitionMapper
    /// The last confirmed segment and the pass that confirmed it, until a
    /// later pass produced text of its own.
    private var confirmed: (text: String, bufferSize: Int)?

    init(mapper: RecognitionMapper) {
        self.mapper = mapper
    }

    mutating func changes(
        from oldState: RecognitionStateSnapshot,
        to newState: RecognitionStateSnapshot
    ) -> [RecognitionHypothesis] {
        if newState.confirmedSegments.count > oldState.confirmedSegments.count,
            let last = newState.confirmedSegments.last
        {
            confirmed = (trimmed(last.text), newState.lastBufferSize)
        }
        return mapper.changes(from: oldState, to: newState).filter { hypothesis in
            guard !hypothesis.engineFinal, let confirmed else {
                return true
            }
            // No pass has started since, or the text says nothing the
            // confirmed segment did not.
            guard newState.lastBufferSize != confirmed.bufferSize,
                !confirmed.text.hasPrefix(trimmed(hypothesis.text))
            else {
                return false
            }
            self.confirmed = nil
            return true
        }
    }

    private func trimmed(_ text: String) -> String {
        text.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

func containsRecognizableContent(_ text: String) -> Bool {
    text.unicodeScalars.contains { CharacterSet.alphanumerics.contains($0) }
}

public enum WhisperKitRecognitionEvent: Sendable {
    case hypothesis(RecognitionHypothesis)
    case voiceWindow(
        isSpeech: Bool,
        frameMilliseconds: UInt64,
        atMilliseconds: UInt64
    )
    case activity(VoiceActivity)
    case captureDiscontinuity(atMilliseconds: UInt64)
    /// A final-silence reset ended the turn, or a discontinuity closed it.
    /// Published after every hypothesis of the turn; only in a session that
    /// collects turn audio.
    case turnEnded(RecognitionTurnEnd)
    case failure(
        sessionID: UInt64,
        failure: SidecarServiceFailure
    )
}

enum RecognitionSpeechTransition: Equatable, Sendable {
    case none
    case started
    case continued
    case ended
}

struct RecognitionSpeechGate: Sendable {
    private let thresholdMilliseconds: UInt64
    private var positiveMilliseconds: UInt64 = 0
    private var speaking = false

    var isSpeaking: Bool {
        speaking
    }

    init(thresholdMilliseconds: UInt64) {
        self.thresholdMilliseconds = thresholdMilliseconds
    }

    mutating func observe(
        isSpeech: Bool
    ) -> RecognitionSpeechTransition {
        if isSpeech {
            positiveMilliseconds = min(
                thresholdMilliseconds,
                positiveMilliseconds + 100
            )
            if !speaking,
                positiveMilliseconds >= thresholdMilliseconds
            {
                speaking = true
                return .started
            }
            return speaking ? .continued : .none
        }
        positiveMilliseconds = 0
        if speaking {
            speaking = false
            return .ended
        }
        return .none
    }

    mutating func resetForDiscontinuity() {
        positiveMilliseconds = 0
        speaking = false
    }
}

/// Whether a turn is waiting for its final-silence reset. Final silence is
/// measured from the last window the voice detector took for speech, so a
/// stray speech window too short to start speech puts the reset off instead
/// of cancelling it.
struct FinalSilenceWait: Sendable {
    private var waiting = false
    private var timerRunning = false
    private var refused = false

    /// Call once per voice window, after the speech gate observed it.
    /// Returns true when the final-silence timer must be started now.
    mutating func observe(
        isSpeech: Bool,
        transition: RecognitionSpeechTransition
    ) -> Bool {
        switch transition {
        case .ended:
            waiting = true
            timerRunning = true
            return true
        case .started:
            waiting = false
            refused = false
            return false
        case .none where waiting:
            if isSpeech {
                timerRunning = false
                return false
            }
            guard !timerRunning else {
                return false
            }
            timerRunning = true
            return true
        default:
            return false
        }
    }

    /// The timer ran out and the reset was requested.
    mutating func resetRequested() {
        waiting = false
    }

    /// The timer ran out while another restart was running, so the turn
    /// still waits for its reset.
    mutating func resetRefused() {
        refused = true
    }

    /// Returns true when that restart refused a reset, and the final-silence
    /// timer must be started again now. Resetting at once would stop the new
    /// transcriber before it had read the turn it was given.
    mutating func restartFinished() -> Bool {
        guard refused else {
            return false
        }
        refused = false
        timerRunning = true
        return true
    }

    /// A capture discontinuity dropped the turn.
    mutating func discontinuity() {
        waiting = false
        refused = false
    }
}

public struct SidecarRecognitionEventPublisher: Sendable {
    private let session: SidecarSession

    public init(session: SidecarSession) {
        self.session = session
    }

    @discardableResult
    public func publish(
        _ event: WhisperKitRecognitionEvent
    ) async throws -> Bool {
        switch event {
        case .hypothesis(let hypothesis):
            try await session.publishRecognitionHypothesisFromWorker(
                hypothesis
            )
            return false
        case .voiceWindow(
            let isSpeech,
            let frameMilliseconds,
            let atMilliseconds
        ):
            return try await session.observeBargeInFromRecognitionWorker(
                isSpeech: isSpeech,
                frameMilliseconds: frameMilliseconds,
                atMilliseconds: atMilliseconds
            )
        case .activity(let activity):
            try await session.publishVoiceActivityFromRecognitionWorker(
                activity
            )
            return false
        case .captureDiscontinuity(let atMilliseconds):
            try await session
                .observeCaptureDiscontinuityFromRecognitionWorker(
                    atMilliseconds: atMilliseconds
                )
            return false
        case .turnEnded(let end):
            try await session.publishTurnEndedFromRecognitionWorker(end)
            return false
        case .failure(_, let failure):
            throw failure
        }
    }
}

actor RecognitionEventRelay {
    typealias Handler =
        @Sendable (
            WhisperKitRecognitionEvent
        ) async throws -> Bool
    typealias FailureHandler =
        @Sendable (
            UInt64,
            SidecarServiceFailure
        ) async -> Void

    private var handler: Handler?
    private var failureHandler: FailureHandler?

    func setHandler(_ handler: Handler?) {
        self.handler = handler
    }

    func setFailureHandler(_ handler: FailureHandler?) {
        failureHandler = handler
    }

    func emit(_ event: WhisperKitRecognitionEvent) async throws -> Bool {
        guard let handler else {
            return false
        }
        return try await handler(event)
    }

    func reportFailure(
        sessionID: UInt64,
        failure: SidecarServiceFailure
    ) async {
        await failureHandler?(sessionID, failure)
    }
}

enum RecognitionVoiceInput: Sendable {
    /// A voice window and the turn buffer's capture position at its end.
    case window([Float], endingAt: UInt64)
    case discontinuity
}

final class RecognitionVoiceMailbox: @unchecked Sendable {
    private let capacity: Int
    private let lock = NSLock()
    private let notifications: AsyncStream<Void>
    private let continuation: AsyncStream<Void>.Continuation
    private var inputs: [RecognitionVoiceInput] = []
    private var finished = false

    var stream: AsyncStream<Void> {
        notifications
    }

    init(capacity: Int) {
        self.capacity = max(2, capacity)
        (notifications, continuation) = AsyncStream.makeStream(
            bufferingPolicy: .bufferingNewest(1)
        )
    }

    func enqueue(_ input: RecognitionVoiceInput) {
        let shouldNotify = lock.withLock {
            guard !finished else {
                return false
            }
            switch input {
            case .discontinuity:
                inputs.removeAll(keepingCapacity: true)
                inputs.append(.discontinuity)
            case .window:
                if inputs.count >= capacity {
                    inputs.removeAll(keepingCapacity: true)
                    inputs.append(.discontinuity)
                }
                inputs.append(input)
            }
            return true
        }
        if shouldNotify {
            continuation.yield()
        }
    }

    func dequeue() -> RecognitionVoiceInput? {
        lock.withLock {
            guard !inputs.isEmpty else {
                return nil
            }
            return inputs.removeFirst()
        }
    }

    func finish() {
        lock.withLock {
            finished = true
            inputs.removeAll(keepingCapacity: true)
        }
        continuation.finish()
    }
}

public actor WhisperKitRecognition: SidecarRecognitionService {
    public typealias EventHandler =
        @Sendable (
            WhisperKitRecognitionEvent
        ) async throws -> Bool
    public typealias FailureHandler =
        @Sendable (
            UInt64,
            SidecarServiceFailure
        ) async -> Void

    private let modelPath: String
    private let audioProcessor: VoiceProcessingAudioProcessor
    private let turnAudioProcessor: TurnAudioProcessor
    private let language: String?
    private let mapper = RecognitionMapper()
    private var windowSpeech = VoiceWindowSpeech()
    private let eventRelay = RecognitionEventRelay()

    private struct TranscriberComponents: @unchecked Sendable {
        let audioEncoder: any AudioEncoding
        let featureExtractor: any FeatureExtracting
        let segmentSeeker: any SegmentSeeking
        let textDecoder: any TextDecoding
        let tokenizer: any WhisperTokenizer
    }

    private enum ResetCause {
        case finalSilence
        case discontinuity
        /// The buffer outgrew its idle limit; no speech had started by the
        /// window that ended at this capture position.
        case idle(windowEndingAt: UInt64)
    }

    private var preparedConfiguration: SidecarConfiguration?
    private var transcriberComponents: TranscriberComponents?
    private var transcriber: AudioStreamTranscriber?
    private var hypothesisPipeline: OrderedRecognitionBatchPipeline?
    private var transcriptionTask: Task<RecognitionWorkerCompletion, Never>?
    private var transcriptionMonitorTask: Task<Void, Never>?
    private var recognitionResetTask: Task<Void, Never>?
    private var voiceWindowTask: Task<RecognitionWorkerCompletion, Never>?
    private var voiceMailbox: RecognitionVoiceMailbox?
    private var monitorTasks: [Task<Void, Never>] = []
    private var workerStopState = RecognitionWorkerStopState()
    private var startTimeNanoseconds: UInt64 = 0
    private var speechGate = RecognitionSpeechGate(
        thresholdMilliseconds: 200
    )
    private var finalSilenceWait = FinalSilenceWait()
    /// Speech started since the turn buffer last restarted.
    private var turnHoldsSpeech = false
    /// Capture discontinuities published to the session, which counts them
    /// too; a turn end carries the count it was taken at.
    private var discontinuityCount: UInt64 = 0

    public init(
        modelPath: String,
        audioProcessor: VoiceProcessingAudioProcessor,
        language: String? = nil
    ) {
        self.modelPath = modelPath
        self.audioProcessor = audioProcessor
        turnAudioProcessor = TurnAudioProcessor()
        self.language = language
    }

    public func setEventHandler(_ handler: EventHandler?) async {
        await eventRelay.setHandler(handler)
    }

    public func setFailureHandler(_ handler: FailureHandler?) async {
        await eventRelay.setFailureHandler(handler)
    }

    static func transcriptionDecodingOptions(language: String?) -> DecodingOptions {
        DecodingOptions(
            task: .transcribe,
            language: language,
            usePrefillPrompt: true,
            detectLanguage: language == nil,
            skipSpecialTokens: true,
            withoutTimestamps: true
        )
    }

    public func prepare(configuration: SidecarConfiguration) async throws {
        guard transcriptionTask == nil,
            preparedConfiguration == nil
        else {
            throw SidecarServiceFailure(
                stage: .speechRecognizer,
                code: .invalidState
            )
        }
        if let language, !Constants.languages.values.contains(language) {
            throw SidecarServiceFailure(
                stage: .speechRecognizer,
                code: .recognitionFailed
            )
        }
        let modelURL = URL(fileURLWithPath: modelPath, isDirectory: true)
        var modelIsDirectory = ObjCBool(false)
        let tokenizerURL = modelURL.appendingPathComponent(
            "tokenizer.json",
            isDirectory: false
        )
        guard (modelPath as NSString).isAbsolutePath,
            FileManager.default.fileExists(
                atPath: modelURL.path,
                isDirectory: &modelIsDirectory
            ),
            modelIsDirectory.boolValue,
            FileManager.default.fileExists(atPath: tokenizerURL.path)
        else {
            throw SidecarServiceFailure(
                stage: .speechRecognizer,
                code: .recognitionFailed
            )
        }

        let tokenizer: OfflineWhisperTokenizer
        let whisperKit: WhisperKit
        do {
            tokenizer = try await OfflineWhisperTokenizer.load(
                from: modelURL
            )
            whisperKit = try await WhisperKit(
                modelFolder: modelURL.path,
                audioProcessor: turnAudioProcessor,
                verbose: false,
                load: false,
                download: false
            )
            whisperKit.tokenizer = tokenizer
            try await whisperKit.loadModels()
        } catch {
            throw SidecarServiceFailure(
                stage: .speechRecognizer,
                code: .recognitionFailed
            )
        }
        let pipeline = OrderedRecognitionBatchPipeline(capacity: 8)
        turnAudioProcessor.reset()
        turnAudioProcessor.setFailureHandler {
            pipeline.fail(
                SidecarServiceFailure(
                    stage: .speechRecognizer,
                    code: .recognitionFailed
                )
            )
        }
        let components = TranscriberComponents(
            audioEncoder: whisperKit.audioEncoder,
            featureExtractor: whisperKit.featureExtractor,
            segmentSeeker: whisperKit.segmentSeeker,
            textDecoder: whisperKit.textDecoder,
            tokenizer: tokenizer
        )
        let transcriber = Self.makeTranscriber(
            components: components,
            audioProcessor: turnAudioProcessor,
            language: language,
            mapper: mapper,
            pipeline: pipeline
        )
        preparedConfiguration = configuration
        transcriberComponents = components
        hypothesisPipeline = pipeline
        self.transcriber = transcriber
    }

    public func start(configuration: SidecarConfiguration) async throws {
        guard transcriptionTask == nil,
            preparedConfiguration == configuration,
            let pipeline = hypothesisPipeline,
            let transcriber
        else {
            throw SidecarServiceFailure(
                stage: .speechRecognizer,
                code: .invalidState
            )
        }

        workerStopState = RecognitionWorkerStopState()
        speechGate = RecognitionSpeechGate(
            thresholdMilliseconds: configuration.speechStartMilliseconds
        )
        windowSpeech = VoiceWindowSpeech()
        finalSilenceWait = FinalSilenceWait()
        turnHoldsSpeech = false
        startTimeNanoseconds = DispatchTime.now().uptimeNanoseconds

        let eventRelay = eventRelay
        let sessionID = configuration.sessionID
        let hypothesisWorker = pipeline.start { hypotheses in
            for hypothesis in hypotheses {
                _ = try await eventRelay.emit(
                    .hypothesis(hypothesis)
                )
            }
        } onTurnEnded: { end in
            _ = try await eventRelay.emit(.turnEnded(end))
        }
        monitorTasks.append(
            monitorRecognitionWorker(hypothesisWorker) { failure in
                await eventRelay.reportFailure(
                    sessionID: sessionID,
                    failure: failure
                )
            }
        )
        audioProcessor.setConversionFailureHandler { failure in
            pipeline.fail(failure)
        }

        let voiceMailbox = RecognitionVoiceMailbox(capacity: 8)
        self.voiceMailbox = voiceMailbox
        audioProcessor.setStampedSamplesHandler { [turnAudioProcessor] samples, arrived in
            turnAudioProcessor.append(samples, arrivedAtNanoseconds: arrived)
        }
        audioProcessor.setVoiceWindowHandler { [turnAudioProcessor] window, samplesAfter in
            // The stamped-samples handler fed the turn buffer before the
            // window handler runs, so the window ends `samplesAfter` samples
            // before the turn buffer's latest position.
            voiceMailbox.enqueue(
                .window(
                    window,
                    endingAt: turnAudioProcessor.capturePosition
                        &- UInt64(samplesAfter)
                )
            )
        }
        audioProcessor.setDiscontinuityHandler {
            voiceMailbox.enqueue(.discontinuity)
        }
        let stopState = workerStopState
        let recognition = self
        let voiceWorker = Task {
            await runRecognitionWorker(stopState: stopState) {
                for await _ in voiceMailbox.stream {
                    while let input = voiceMailbox.dequeue() {
                        try await recognition.processVoiceInput(input)
                    }
                }
            }
        }
        voiceWindowTask = voiceWorker
        monitorTasks.append(
            monitorRecognitionWorker(voiceWorker) { failure in
                await eventRelay.reportFailure(
                    sessionID: sessionID,
                    failure: failure
                )
            }
        )

        try audioProcessor.startRecordingLive(
            inputDeviceID: nil,
            callback: nil
        )
        startTranscriptionWorker(
            transcriber: transcriber,
            stopState: stopState,
            sessionID: sessionID
        )
        await audioProcessor.waitUntilRecordingStarted()
    }

    public func stop() async {
        workerStopState.beginStopping()
        recognitionResetTask?.cancel()
        recognitionResetTask = nil
        turnAudioProcessor.cancelTransition()
        audioProcessor.setVoiceWindowHandler(nil)
        audioProcessor.setStampedSamplesHandler(nil)
        audioProcessor.setDiscontinuityHandler(nil)
        voiceMailbox?.finish()
        voiceMailbox = nil
        voiceWindowTask?.cancel()
        if let voiceWindowTask {
            _ = await voiceWindowTask.value
        }
        self.voiceWindowTask = nil

        await hypothesisPipeline?.cancel()
        hypothesisPipeline = nil
        if let transcriber {
            await transcriber.stopStreamTranscription()
        }
        transcriptionTask?.cancel()
        if let transcriptionTask {
            _ = await transcriptionTask.value
        }
        self.transcriptionTask = nil
        transcriptionMonitorTask?.cancel()
        if let transcriptionMonitorTask {
            _ = await transcriptionMonitorTask.value
        }
        self.transcriptionMonitorTask = nil
        self.transcriber = nil
        transcriberComponents = nil
        audioProcessor.stopRecording()
        turnAudioProcessor.setFailureHandler(nil)
        turnAudioProcessor.reset()
        preparedConfiguration = nil

        for task in monitorTasks {
            task.cancel()
        }
        monitorTasks = []
    }

    private static func snapshot(
        _ state: AudioStreamTranscriber.State
    ) -> RecognitionStateSnapshot {
        RecognitionStateSnapshot(
            currentText: state.currentText,
            confirmedSegments: state.confirmedSegments.map {
                RecognitionSegmentSnapshot(id: $0.id, text: $0.text)
            },
            unconfirmedSegments: state.unconfirmedSegments.map {
                RecognitionSegmentSnapshot(id: $0.id, text: $0.text)
            },
            lastBufferSize: state.lastBufferSize
        )
    }

    private static func makeTranscriber(
        components: TranscriberComponents,
        audioProcessor: TurnAudioProcessor,
        language: String?,
        mapper: RecognitionMapper,
        pipeline: OrderedRecognitionBatchPipeline
    ) -> AudioStreamTranscriber {
        let filter = OSAllocatedUnfairLock(
            initialState: RecognitionChangeFilter(mapper: mapper)
        )
        return AudioStreamTranscriber(
            audioEncoder: components.audioEncoder,
            featureExtractor: components.featureExtractor,
            segmentSeeker: components.segmentSeeker,
            textDecoder: components.textDecoder,
            tokenizer: components.tokenizer,
            audioProcessor: audioProcessor,
            decodingOptions: transcriptionDecodingOptions(language: language),
            requiredSegmentsForConfirmation: 0,
            stateChangeCallback: { oldState, newState in
                let old = snapshot(oldState)
                let new = snapshot(newState)
                let hypotheses = filter.withLock {
                    $0.changes(from: old, to: new)
                }
                guard !hypotheses.isEmpty else {
                    return
                }
                pipeline.enqueue(hypotheses)
            }
        )
    }

    private func startTranscriptionWorker(
        transcriber: AudioStreamTranscriber,
        stopState: RecognitionWorkerStopState,
        sessionID: UInt64
    ) {
        let eventRelay = eventRelay
        let worker = Task {
            await runRecognitionWorker(stopState: stopState) {
                try await transcriber.startStreamTranscription()
            }
        }
        transcriptionTask = worker
        transcriptionMonitorTask = monitorRecognitionWorker(worker) { failure in
            await eventRelay.reportFailure(
                sessionID: sessionID,
                failure: failure
            )
        }
    }

    private func scheduleRecognitionReset() {
        guard let configuration = preparedConfiguration else {
            return
        }
        recognitionResetTask?.cancel()
        recognitionResetTask = Task { [weak self] in
            do {
                try await Task.sleep(
                    nanoseconds: configuration.finalSilenceMilliseconds
                        * 1_000_000
                )
            } catch {
                return
            }
            guard !Task.isCancelled else {
                return
            }
            await self?.resetRecognition(
                configuration: configuration,
                cause: .finalSilence
            )
        }
    }

    private func resetRecognition(
        configuration: SidecarConfiguration,
        cause: ResetCause
    ) async {
        switch cause {
        case .discontinuity:
            break
        case .idle:
            guard !Task.isCancelled,
                !turnHoldsSpeech,
                turnAudioProcessor.exceedsIdleLimit
            else {
                return
            }
        case .finalSilence:
            // The final-silence timer ran out. A timer cancelled after it ran
            // out is ignored only when something newer will end the turn; one
            // cancelled by a discontinuity still closes the turn with its
            // pre-gap audio.
            guard !(Task.isCancelled && recognitionResetTask != nil) else {
                return
            }
            guard !workerStopState.isRestarting else {
                finalSilenceWait.resetRefused()
                return
            }
            finalSilenceWait.resetRequested()
        }
        guard preparedConfiguration == configuration,
            !speechGate.isSpeaking,
            !workerStopState.isStopping,
            let components = transcriberComponents,
            let pipeline = hypothesisPipeline,
            let transcriber,
            let transcriptionTask,
            workerStopState.beginRestart()
        else {
            return
        }
        recognitionResetTask = nil
        turnHoldsSpeech = false
        // Stopping the transcriber clears the turn buffer, so a turn ended by
        // final silence is snapshotted first. A discontinuity's reset closes
        // the dropped turn with an end from before the gap and no audio, so
        // the session discards that turn's last finals instead of letting a
        // later turn claim them. An idle reset ends a turn without speech,
        // which has no audio either.
        let endedTurn: RecognitionTurnEnd?
        if case .discontinuity = cause {
            turnAudioProcessor.beginDiscontinuityTransition()
            endedTurn = configuration.collectsTurnAudio
                ? RecognitionTurnEnd(
                    samples: [],
                    capture: nil,
                    discontinuities: discontinuityCount &- 1
                )
                : nil
        } else {
            if case .idle(let position) = cause {
                turnAudioProcessor.beginIdleTransition(
                    windowEndingAt: position,
                    configuration: configuration
                )
            } else {
                turnAudioProcessor.beginTransition()
            }
            endedTurn = configuration.collectsTurnAudio
                ? turnAudioProcessor.turnEnd(
                    configuration: configuration,
                    discontinuities: discontinuityCount
                )
                : nil
        }
        await transcriber.stopStreamTranscription()
        _ = await transcriptionTask.value
        self.transcriptionTask = nil
        transcriptionMonitorTask?.cancel()
        if let transcriptionMonitorTask {
            _ = await transcriptionMonitorTask.value
        }
        self.transcriptionMonitorTask = nil
        guard preparedConfiguration == configuration,
            !workerStopState.isStopping
        else {
            turnAudioProcessor.cancelTransition()
            workerStopState.finishRestart()
            return
        }
        // The old transcriber has published its last hypothesis; the turn
        // end queues behind it and ahead of the replacement's first.
        if let endedTurn {
            pipeline.enqueueTurnEnded(endedTurn)
        }
        let replacement = Self.makeTranscriber(
            components: components,
            audioProcessor: turnAudioProcessor,
            language: language,
            mapper: mapper,
            pipeline: pipeline
        )
        self.transcriber = replacement
        workerStopState.finishRestart()
        startTranscriptionWorker(
            transcriber: replacement,
            stopState: workerStopState,
            sessionID: configuration.sessionID
        )
        if finalSilenceWait.restartFinished() {
            scheduleRecognitionReset()
        }
    }

    private func processVoiceInput(
        _ input: RecognitionVoiceInput
    ) async throws {
        switch input {
        case .discontinuity:
            recognitionResetTask?.cancel()
            recognitionResetTask = nil
            _ = try await eventRelay.emit(
                .captureDiscontinuity(
                    atMilliseconds: elapsedMilliseconds()
                )
            )
            // Counted once the session has it: a reset that ran during the
            // emit took the pre-gap buffer and must carry the older count.
            discontinuityCount += 1
            speechGate.resetForDiscontinuity()
            windowSpeech.reset()
            finalSilenceWait.discontinuity()
            turnHoldsSpeech = false
            if let configuration = preparedConfiguration {
                // Discard the stitched pre-gap audio immediately, but run the
                // transcriber restart off this worker: stopping a transcriber
                // mid-pass can take as long as its current pass, and awaiting
                // it here stalls every voice window behind the mailbox,
                // leaving the session deaf until the restart completes.
                turnAudioProcessor.beginDiscontinuityTransition()
                recognitionResetTask = Task { [weak self] in
                    await self?.resetRecognition(
                        configuration: configuration,
                        cause: .discontinuity
                    )
                }
            }
        case .window(let window, let capturePosition):
            try await processVoiceWindow(window, endingAt: capturePosition)
        }
    }

    private func processVoiceWindow(
        _ window: [Float],
        endingAt capturePosition: UInt64
    ) async throws {
        // The voice-window worker is serial, so no other window or reset
        // reaches `windowSpeech` across the `voiceWindow` emit before
        // `gateObserved`; a `start` in between replaces it with a value that
        // has nothing to record.
        let decision = windowSpeech.decide(window)
        let isSpeech = decision.isSpeech
        if isSpeech {
            recognitionResetTask?.cancel()
            recognitionResetTask = nil
        }
        let atMilliseconds = elapsedMilliseconds()
        _ = try await eventRelay.emit(
            .voiceWindow(
                isSpeech: isSpeech,
                frameMilliseconds: 100,
                atMilliseconds: atMilliseconds
            )
        )

        let transition = speechGate.observe(isSpeech: isSpeech)
        windowSpeech.gateObserved(segmentOpen: speechGate.isSpeaking)
        if transition == .started {
            turnHoldsSpeech = true
        }
        VoiceWindowDiagnostic.log(
            atMilliseconds: atMilliseconds,
            decision: decision,
            transition: transition
        )
        if preparedConfiguration?.collectsTurnAudio == true {
            turnAudioProcessor.observe(
                transition,
                windowEndingAt: capturePosition
            )
        }
        switch transition {
        case .none:
            break
        case .started:
            _ = try await eventRelay.emit(
                .activity(
                    .speechStarted(
                        atMilliseconds: atMilliseconds
                    )
                )
            )
        case .continued:
            _ = try await eventRelay.emit(
                .activity(
                    .speechContinued(
                        atMilliseconds: atMilliseconds
                    )
                )
            )
        case .ended:
            _ = try await eventRelay.emit(
                .activity(
                    .speechEnded(
                        atMilliseconds: atMilliseconds
                    )
                )
            )
        }
        if finalSilenceWait.observe(isSpeech: isSpeech, transition: transition) {
            scheduleRecognitionReset()
        }
        // The transcriber remembers how much of the buffer it has read, so
        // the buffer can only be cut by replacing it. Off this worker, as
        // for a discontinuity: stopping it can take as long as its pass.
        if !isSpeech,
            !turnHoldsSpeech,
            turnAudioProcessor.exceedsIdleLimit,
            let configuration = preparedConfiguration
        {
            recognitionResetTask = Task { [weak self] in
                await self?.resetRecognition(
                    configuration: configuration,
                    cause: .idle(windowEndingAt: capturePosition)
                )
            }
        }
    }

    private func elapsedMilliseconds() -> UInt64 {
        (DispatchTime.now().uptimeNanoseconds
            &- startTimeNanoseconds) / 1_000_000
    }
}
