import Foundation

public struct SidecarConfiguration: Equatable, Sendable {
    public let sessionID: UInt64
    public let speechStartMilliseconds: UInt64
    public let finalSilenceMilliseconds: UInt64
    /// True only for a version 2 session. Without it a recognition backend
    /// neither copies nor publishes turn audio.
    public let collectsTurnAudio: Bool

    public init(
        sessionID: UInt64,
        speechStartMilliseconds: UInt64,
        finalSilenceMilliseconds: UInt64,
        collectsTurnAudio: Bool = false
    ) {
        self.sessionID = sessionID
        self.speechStartMilliseconds = speechStartMilliseconds
        self.finalSilenceMilliseconds = finalSilenceMilliseconds
        self.collectsTurnAudio = collectsTurnAudio
    }
}

/// A recognition backend's end of a voice turn, at its final-silence reset.
public struct RecognitionTurnEnd: Equatable, Sendable {
    /// The turn's speech in its 16 kHz mono buffer, as it stood before the
    /// reset cleared it: from the first speech start, moved earlier by the
    /// speech-start threshold and the pre-roll, to the last speech end, and
    /// at most 160,000 samples. Empty for a turn with no speech start, and
    /// for one whose capture times the buffer no longer holds.
    public let samples: ContiguousArray<Float>
    /// When `samples` were captured. Nil exactly when `samples` is empty.
    public let capture: TurnCapture?
    /// How many capture discontinuities the backend had published when the
    /// turn ended. A turn end the session receives after a later
    /// discontinuity sends nothing.
    public let discontinuities: UInt64

    public init(
        samples: ContiguousArray<Float>,
        capture: TurnCapture?,
        discontinuities: UInt64
    ) {
        self.samples = samples
        self.capture = capture
        self.discontinuities = discontinuities
    }
}

/// Printing a turn end never prints the voice it carries.
extension RecognitionTurnEnd: CustomStringConvertible, CustomDebugStringConvertible,
    CustomReflectable
{
    public var description: String {
        "RecognitionTurnEnd(sampleCount: \(samples.count), "
            + "capture: \(capture.map(String.init(describing:)) ?? "nil"), "
            + "discontinuities: \(discontinuities))"
    }

    public var debugDescription: String {
        description
    }

    public var customMirror: Mirror {
        Mirror(
            self,
            children: [
                "sampleCount": samples.count,
                "capture": capture as Any,
                "discontinuities": discontinuities,
            ]
        )
    }
}

public struct SidecarServiceFailure: Error, Equatable, Sendable {
    public let stage: RuntimeStage
    public let code: SidecarFailureCode

    public init(stage: RuntimeStage, code: SidecarFailureCode) {
        self.stage = stage
        self.code = code
    }
}

public enum SidecarSessionError: Error, Equatable, Sendable {
    case invalidState
    case sessionMismatch
    case invalidSpeechStartThreshold
    case invalidFinalSilenceThreshold
    case unexpectedControl
    case expectedControlFrame
    case expectedAudioFrame
}

public protocol SidecarAudioService: Sendable {
    func start(configuration: SidecarConfiguration) async throws
    func pauseCapture() async throws
    func resumeCapture() async throws
    func stop() async
}

public protocol SidecarAudioDeviceStatusProviding: Sendable {
    func activeAudioDeviceStatus() async throws -> AudioDeviceStatus
}

/// The latency the audio engine reports for the devices in use.
public struct ReportedAudioLatency: Equatable, Sendable {
    public let inputNanoseconds: UInt64
    public let outputNanoseconds: UInt64

    public init(inputNanoseconds: UInt64, outputNanoseconds: UInt64) {
        self.inputNanoseconds = inputNanoseconds
        self.outputNanoseconds = outputNanoseconds
    }
}

public protocol SidecarAudioLatencyProviding: Sendable {
    func reportedAudioLatency() async -> ReportedAudioLatency
}

/// What the session decided for one sent turn. It holds no audio.
public struct TurnPlaybackReport: Equatable, Sendable {
    public let sampleCount: Int
    public let playbackOverlap: Bool
    public let trimmedSamples: Int
    /// From the latest playback end at or before the first speech sample to
    /// that sample; nil when no playback ended before it.
    public let sinceLastPlaybackEndNanoseconds: UInt64?
    public let marginNanoseconds: UInt64
    public let latency: ReportedAudioLatency

    public init(
        sampleCount: Int,
        playbackOverlap: Bool,
        trimmedSamples: Int,
        sinceLastPlaybackEndNanoseconds: UInt64?,
        marginNanoseconds: UInt64,
        latency: ReportedAudioLatency
    ) {
        self.sampleCount = sampleCount
        self.playbackOverlap = playbackOverlap
        self.trimmedSamples = trimmedSamples
        self.sinceLastPlaybackEndNanoseconds = sinceLastPlaybackEndNanoseconds
        self.marginNanoseconds = marginNanoseconds
        self.latency = latency
    }
}

public protocol SidecarRecognitionService: Sendable {
    func prepare(configuration: SidecarConfiguration) async throws
    func start(configuration: SidecarConfiguration) async throws
    func stop() async
}

public protocol SidecarPlaybackService: Sendable {
    func enqueue(_ frame: PCMFrame) async throws
    func flush(throughGenerationID generationID: UInt64) async throws
    func stop() async
}

public actor SidecarSession {
    private static let speechStartRange: ClosedRange<UInt64> = 100...1_000
    private static let finalSilenceRange: ClosedRange<UInt64> = 200...3_000

    private enum StablePhase: Equatable, Sendable {
        case ready
        case capturing
        case paused
    }

    private enum Phase: Equatable, Sendable {
        case awaitingSession
        case configuring
        case ready
        case starting
        case pausing
        case capturing
        case paused
        case resuming
        case flushing(StablePhase)
        case terminating
        case failing
        case terminated
    }

    private enum ServiceState: Sendable {
        case notAttempted
        case attempted
        case started
        case stopped
    }

    private enum RecognitionServiceState: Sendable {
        case notAttempted
        case prepareAttempted
        case prepared
        case startAttempted
        case started
        case stopped
    }

    private let audioService: any SidecarAudioService
    private let recognitionService: any SidecarRecognitionService
    private let playbackService: any SidecarPlaybackService
    private let eventSink: any SidecarEventSink
    /// The uptime clock capture is stamped on, in nanoseconds.
    private let clock: @Sendable () -> UInt64

    private static let deferredMediaLimit = 32

    private var configuration: SidecarConfiguration?
    private var phase = Phase.awaitingSession
    private var audioState = ServiceState.notAttempted
    private var recognitionState = RecognitionServiceState.notAttempted
    private var playbackStopped = false
    private var cleanupStarted = false
    private var playbackBuffer = PlaybackBuffer()
    private var bargeInGate: BargeInGate?
    private var voiceActivityActive = false
    private var lastVoiceActivityMilliseconds: UInt64 = 0
    private var deferredMedia: [ChildFrame] = []
    private var stablePhaseWaiters: [CheckedContinuation<Void, Never>] = []
    private var isRecoveringRecognition = false
    private var recoveryWaiters: [CheckedContinuation<Void, Never>] = []
    /// The version of the session's `StartSession`; every frame sent and
    /// received after it carries this version.
    private var protocolVersion: UInt16?
    private var turn = VoiceTurn()
    /// When the companion's playback was audible, on `clock`.
    private var playbackIntervals = PlaybackIntervals()
    /// How far each playback interval is widened on both sides.
    private var playbackMarginNanoseconds = playbackMarginBaseNanoseconds
    /// The latency the margin was widened by.
    private var reportedLatency = ReportedAudioLatency(inputNanoseconds: 0, outputNanoseconds: 0)
    private var turnPlaybackReportHandler: (@Sendable (TurnPlaybackReport) -> Void)?
    private var captureDiscontinuities: UInt64 = 0

    public var isTerminated: Bool {
        phase == .terminated
    }

    public init(
        audioService: any SidecarAudioService,
        recognitionService: any SidecarRecognitionService,
        playbackService: any SidecarPlaybackService,
        eventSink: any SidecarEventSink,
        clock: @escaping @Sendable () -> UInt64 = { DispatchTime.now().uptimeNanoseconds }
    ) {
        self.audioService = audioService
        self.recognitionService = recognitionService
        self.playbackService = playbackService
        self.eventSink = eventSink
        self.clock = clock
    }

    /// Called once for every turn-audio frame the session sends, after it is
    /// sent.
    public func setTurnPlaybackReportHandler(
        _ handler: (@Sendable (TurnPlaybackReport) -> Void)?
    ) {
        turnPlaybackReportHandler = handler
    }

    public func handleControl(_ frame: ChildFrame) async throws {
        await awaitStablePhase()
        try requireAvailableOperation()
        guard let control = frame.control else {
            try await fail(
                SidecarSessionError.expectedControlFrame,
                fallbackSessionID: configuration?.sessionID ?? 0
            )
        }
        if protocolVersion == nil, phase == .awaitingSession,
            case .startSession = control
        {
            protocolVersion = frame.version
        }
        try await requireSessionVersion(frame, fallbackSessionID: control.sessionID)

        do {
            try await process(control)
        } catch {
            try await fail(error, fallbackSessionID: control.sessionID)
        }
    }

    public func handleMedia(_ frame: ChildFrame) async throws {
        try await requireSessionVersion(
            frame,
            fallbackSessionID: configuration?.sessionID ?? 0
        )
        // The media channel is independent of the control channel, so a
        // frame of an already-flushed generation can land while a flush or
        // barge-in still holds the session in a transient phase. Such a
        // frame is dead on arrival in every phase — drop it before phase
        // validation can escalate it into a session failure.
        if let audio = frame.audio,
            let configuration,
            audio.sessionID == configuration.sessionID,
            playbackBuffer.isExplicitlyStale(audio.frame.identity)
        {
            return
        }
        // A frame for a live generation can race the flush of an older one
        // (the next turn's audio starts before the flush acknowledgement
        // finishes). Park it until the flush restores a stable phase.
        if case .flushing = phase,
            let audio = frame.audio,
            let configuration,
            audio.sessionID == configuration.sessionID
        {
            guard deferredMedia.count < Self.deferredMediaLimit else {
                try await fail(
                    SidecarSessionError.invalidState,
                    fallbackSessionID: configuration.sessionID
                )
            }
            deferredMedia.append(frame)
            return
        }
        try requireAvailablePlaybackOperation()
        guard let audio = frame.audio else {
            try await fail(
                SidecarSessionError.expectedAudioFrame,
                fallbackSessionID: configuration?.sessionID ?? 0
            )
        }

        do {
            let configuration = try requirePlaybackAvailable()
            guard audio.sessionID == configuration.sessionID else {
                throw SidecarSessionError.sessionMismatch
            }
            // Frames travel on the media channel and flushes on the control
            // channel, so a frame for an already-flushed generation is an
            // expected race, not a protocol violation.
            if playbackBuffer.isExplicitlyStale(audio.frame.identity) {
                return
            }

            let startsPlayback = !playbackBuffer.isPlaybackActive
            var nextBuffer = playbackBuffer
            try nextBuffer.enqueue(audio.frame)
            playbackBuffer = nextBuffer
            if startsPlayback {
                playbackIntervals.open(atNanoseconds: clock())
            }
            try await playbackService.enqueue(audio.frame)
            // The phase can change while the player takes the frame. The
            // gateway waits for this acknowledgement unless the frame was
            // flushed or the session is ending.
            guard !isEnding,
                  playbackBuffer.contains(audio.frame.identity)
            else {
                return
            }
            try await send(
                ChildFrame(
                    control: .playbackAccepted(
                        sessionID: configuration.sessionID,
                        turnID: audio.frame.turnID,
                        generationID: audio.frame.generationID,
                        utteranceID: audio.frame.utteranceID,
                        sequence: audio.frame.sequence
                    )
                )
            )
        } catch {
            try await fail(error, fallbackSessionID: audio.sessionID)
        }
    }

    public func playbackRendered(_ identity: PlaybackFrameIdentity) async throws {
        if playbackBuffer.isExplicitlyStale(identity) {
            return
        }
        do {
            await awaitStablePhase()
            try requireAvailablePlaybackOperation()
            let configuration = try requirePlaybackAvailable()
            // Rendered acknowledgements cross several actors on their way
            // from the playback engine, so they can arrive out of order or
            // repeat after their frame already left the buffer. Playback is
            // strictly ordered, so resolve the prefix through the completed
            // frame and report each acknowledgement in order.
            let renderedFrames = playbackBuffer.markRenderedThrough(identity)
            if !renderedFrames.isEmpty, !playbackBuffer.isPlaybackActive {
                playbackIntervals.close(atNanoseconds: clock())
            }
            for rendered in renderedFrames {
                try await send(
                    ChildFrame(
                        control: .playbackRendered(
                            sessionID: configuration.sessionID,
                            turnID: rendered.turnID,
                            generationID: rendered.generationID,
                            utteranceID: rendered.utteranceID,
                            sequence: rendered.sequence
                        )
                    )
                )
            }
        } catch {
            try await fail(error, fallbackSessionID: configuration?.sessionID ?? 0)
        }
    }

    public func terminateFromServiceFailure(
        _ error: any Error,
        fallbackSessionID: UInt64
    ) async throws -> Never {
        try await fail(
            error,
            fallbackSessionID: fallbackSessionID
        )
    }

    public func recoverFromRecognitionFailure(
        _ failure: SidecarServiceFailure,
        fallbackSessionID: UInt64
    ) async throws {
        await awaitStablePhase()
        guard !isRecognitionStopped else {
            return
        }
        guard failure.stage == .speechRecognizer,
              failure.code == .recognitionFailed,
              phase == .capturing,
              let configuration
        else {
            throw SidecarSessionError.invalidState
        }
        isRecoveringRecognition = true
        defer {
            isRecoveringRecognition = false
            let waiters = recoveryWaiters
            recoveryWaiters.removeAll()
            for waiter in waiters {
                waiter.resume()
            }
        }
        recognitionState = .stopped
        await recognitionService.stop()
        // A flush that lands during the restart gives capture back when it
        // settles; returning on it would leave recognition stopped.
        await awaitStablePhase()
        guard phase == .capturing else {
            return
        }
        recognitionState = .prepareAttempted
        try await recognitionService.prepare(configuration: configuration)
        await awaitStablePhase()
        if phase == .capturing {
            // Only now, so that the failure sent below follows at once: with
            // the reload in between, the gateway would take the silence for
            // the end of the turn and answer half a sentence.
            try await dropTurnForRecognitionRestart(sessionID: configuration.sessionID)
            await awaitStablePhase()
        }
        guard phase == .capturing else {
            // A backend left prepared refuses the prepare of a resume.
            await recognitionService.stop()
            return
        }
        recognitionState = .prepared
        recognitionState = .startAttempted
        try await recognitionService.start(configuration: configuration)
        await awaitStablePhase()
        guard phase == .capturing else {
            await recognitionService.stop()
            return
        }
        recognitionState = .started
        let sessionID = self.configuration?.sessionID ?? fallbackSessionID
        try await send(
            ChildFrame(
                control: .failure(
                    sessionID: sessionID,
                    stage: failure.stage,
                    code: failure.code
                )
            )
        )
    }

    public func publishVoiceActivity(_ activity: VoiceActivity) async throws {
        await awaitStablePhase()
        try requireAvailableOperation()
        do {
            try await sendVoiceActivity(activity)
        } catch {
            try await fail(error, fallbackSessionID: configuration?.sessionID ?? 0)
        }
    }

    public func publishVoiceActivityFromRecognitionWorker(
        _ activity: VoiceActivity
    ) async throws {
        await awaitStablePhase()
        try requireAvailableOperation()
        try await sendVoiceActivity(activity)
    }

    public func publishRecognitionHypothesis(
        _ hypothesis: RecognitionHypothesis
    ) async throws {
        await awaitStablePhase()
        try requireAvailableOperation()
        do {
            try await sendRecognitionHypothesis(hypothesis)
        } catch {
            try await fail(error, fallbackSessionID: configuration?.sessionID ?? 0)
        }
    }

    public func publishRecognitionHypothesisFromWorker(
        _ hypothesis: RecognitionHypothesis
    ) async throws {
        await awaitStablePhase()
        try requireAvailableOperation()
        try await sendRecognitionHypothesis(hypothesis)
    }

    /// A recognition backend ended a turn at its final-silence reset, after
    /// publishing every hypothesis of the turn. `samples` is the turn's
    /// speech, as `RecognitionTurnEnd` describes.
    public func publishTurnEndedFromRecognitionWorker(
        _ end: RecognitionTurnEnd
    ) async throws {
        await awaitStablePhase()
        try requireAvailableOperation()
        let configuration = try requireCapturing()
        guard end.discontinuities == captureDiscontinuities else {
            // The turn ended before a discontinuity the session has already
            // dropped it for. What reached the session since then is the
            // old turn's last finals, which no later turn may claim.
            turn.dropFinals()
            return
        }
        let ended = turn
        turn = VoiceTurn()
        guard let capture = end.capture, !end.samples.isEmpty else {
            return
        }
        // The verdict reads only capture and playback times, so when the
        // session hears of the turn does not change it.
        let verdict = playbackIntervals.verdict(
            for: capture,
            marginNanoseconds: playbackMarginNanoseconds
        )
        // Read before `forget` drops the playback it measures from.
        let sincePlaybackEnd = turnPlaybackReportHandler == nil
            ? nil
            : sinceLastPlaybackEnd(toSpeechOf: capture)
        playbackIntervals.forget(
            endedBefore: capture.nextTurnEarliestNanoseconds,
            marginNanoseconds: playbackMarginNanoseconds
        )
        guard protocolVersion == ChildProtocol.turnAudioVersion,
            let segmentID = ended.lastFinalSegmentID
        else {
            return
        }
        var samples = end.samples
        var playbackOverlap = false
        var trimmedSamples = 0
        switch verdict {
        case .clear:
            break
        case .trimmed(let leadingSamples):
            samples = ContiguousArray(samples.dropFirst(leadingSamples))
            trimmedSamples = leadingSamples
        case .flagged:
            playbackOverlap = true
        }
        let pcm = TurnAudioSnapshot.pcm16(samples)
        guard !pcm.isEmpty else {
            return
        }
        try await send(
            ChildFrame(
                turnAudio: TurnAudioFrame(
                    sessionID: configuration.sessionID,
                    segmentID: segmentID,
                    finalSegments: UInt16(clamping: ended.finalSegmentIDs.count),
                    playbackOverlap: playbackOverlap,
                    samples: pcm
                )
            )
        )
        turnPlaybackReportHandler?(
            TurnPlaybackReport(
                sampleCount: pcm.count,
                playbackOverlap: playbackOverlap,
                trimmedSamples: trimmedSamples,
                sinceLastPlaybackEndNanoseconds: sincePlaybackEnd,
                marginNanoseconds: playbackMarginNanoseconds,
                latency: reportedLatency
            )
        )
    }

    /// From the latest playback end at or before the turn's first speech
    /// sample, the first one after its pre-roll, to that sample.
    private func sinceLastPlaybackEnd(toSpeechOf capture: TurnCapture) -> UInt64? {
        let preRoll = UInt64(max(capture.preRollSamples, 0))
        let (preRollNanoseconds, productOverflow) = preRoll
            .multipliedReportingOverflow(by: turnAudioSampleNanoseconds)
        let (sum, sumOverflow) = capture.firstSampleNanoseconds
            .addingReportingOverflow(preRollNanoseconds)
        let speechStart = productOverflow || sumOverflow ? UInt64.max : sum
        return playbackIntervals.latestEnd(atOrBefore: speechStart).map { speechStart - $0 }
    }

    @discardableResult
    public func observeBargeIn(
        isSpeech: Bool,
        frameMilliseconds: UInt64,
        atMilliseconds: UInt64
    ) async throws -> Bool {
        await awaitStablePhase()
        try requireAvailableOperation()
        do {
            return try await processBargeIn(
                isSpeech: isSpeech,
                frameMilliseconds: frameMilliseconds,
                atMilliseconds: atMilliseconds
            )
        } catch {
            try await fail(error, fallbackSessionID: configuration?.sessionID ?? 0)
        }
    }

    @discardableResult
    public func observeBargeInFromRecognitionWorker(
        isSpeech: Bool,
        frameMilliseconds: UInt64,
        atMilliseconds: UInt64
    ) async throws -> Bool {
        await awaitStablePhase()
        try requireAvailableOperation()
        return try await processBargeIn(
            isSpeech: isSpeech,
            frameMilliseconds: frameMilliseconds,
            atMilliseconds: atMilliseconds
        )
    }

    public func observeCaptureDiscontinuityFromRecognitionWorker(
        atMilliseconds: UInt64
    ) async throws {
        await awaitStablePhase()
        try requireAvailableOperation()
        _ = try requireCapturing()
        if voiceActivityActive {
            try await sendVoiceActivity(
                .speechEnded(atMilliseconds: atMilliseconds)
            )
        }
        try await sendVoiceActivity(
            .captureDiscontinuity(atMilliseconds: atMilliseconds)
        )
        bargeInGate?.reset()
    }

    private func sendVoiceActivity(_ activity: VoiceActivity) async throws {
        let configuration = try requireCapturing()
        try await sendVoiceActivity(
            activity,
            sessionID: configuration.sessionID
        )
    }

    private func sendVoiceActivity(
        _ activity: VoiceActivity,
        sessionID: UInt64
    ) async throws {
        if case .speechStarted = activity, voiceActivityActive {
            return
        }
        try await send(
            ChildFrame(
                control: .voiceActivity(
                    sessionID: sessionID,
                    activity: activity
                )
            )
        )
        switch activity {
        case .speechStarted(let atMilliseconds), .speechContinued(let atMilliseconds):
            voiceActivityActive = true
            lastVoiceActivityMilliseconds = atMilliseconds
        case .speechEnded:
            voiceActivityActive = false
        case .captureDiscontinuity:
            // A discontinuity drops the turn in progress.
            captureDiscontinuities += 1
            turn = VoiceTurn()
        }
    }

    private func sendRecognitionHypothesis(
        _ hypothesis: RecognitionHypothesis
    ) async throws {
        let configuration = try requireCapturing()
        if hypothesis.engineFinal {
            turn.recordFinal(segmentID: hypothesis.segmentID)
        }
        try await send(
            ChildFrame(
                control: .transcriptHypothesis(
                    sessionID: configuration.sessionID,
                    hypothesis: hypothesis
                )
            )
        )
    }

    private func processBargeIn(
        isSpeech: Bool,
        frameMilliseconds: UInt64,
        atMilliseconds: UInt64
    ) async throws -> Bool {
        let configuration = try requireCapturing()
        guard playbackBuffer.isPlaybackActive,
            let generationID = playbackBuffer.activeGenerationID
        else {
            bargeInGate?.reset()
            return false
        }
        guard
            bargeInGate?.observe(
                isSpeech: isSpeech,
                frameMilliseconds: frameMilliseconds
            ) == true
        else {
            return false
        }

        let resumePhase = try reserveFlush(
            throughGenerationID: generationID
        )
        do {
            try await playbackService.flush(
                throughGenerationID: generationID
            )
            closePlaybackIntervalAfterFlush()
            bargeInGate?.reset()
            try await sendVoiceActivity(
                .speechStarted(atMilliseconds: atMilliseconds),
                sessionID: configuration.sessionID
            )
        } catch {
            // The transient flush phase must settle before the error leaves
            // this actor, or inputs waiting on a stable phase hang forever.
            try await fail(error, fallbackSessionID: configuration.sessionID)
        }
        restoreAfterFlush(resumePhase)
        try await drainDeferredMedia()
        return true
    }

    private func drainDeferredMedia() async throws {
        while !deferredMedia.isEmpty {
            // A flush that starts mid-drain owns the remaining frames: its
            // completion drains again. Processing them here would just park
            // them again in a loop that never suspends.
            if case .flushing = phase {
                return
            }
            let frame = deferredMedia.removeFirst()
            try await handleMedia(frame)
        }
    }

    private func process(_ control: ChildControl) async throws {
        switch control {
        case let .startSession(
            sessionID,
            speechStartMilliseconds,
            finalSilenceMilliseconds
        ):
            guard phase == .awaitingSession, configuration == nil else {
                throw SidecarSessionError.invalidState
            }
            guard Self.speechStartRange.contains(speechStartMilliseconds) else {
                throw SidecarSessionError.invalidSpeechStartThreshold
            }
            guard Self.finalSilenceRange.contains(finalSilenceMilliseconds) else {
                throw SidecarSessionError.invalidFinalSilenceThreshold
            }
            let configuration = SidecarConfiguration(
                sessionID: sessionID,
                speechStartMilliseconds: speechStartMilliseconds,
                finalSilenceMilliseconds: finalSilenceMilliseconds,
                collectsTurnAudio: protocolVersion == ChildProtocol.turnAudioVersion
            )
            self.configuration = configuration
            bargeInGate = BargeInGate(
                speechStartMilliseconds: speechStartMilliseconds
            )
            phase = .configuring
            try await send(ChildFrame(control: .ready(sessionID: sessionID)))
            phase = .ready

        case let .startCapture(sessionID, operationID):
            let configuration = try requireReady(sessionID: sessionID)
            phase = .starting
            recognitionState = .prepareAttempted
            try await recognitionService.prepare(configuration: configuration)
            recognitionState = .prepared
            audioState = .attempted
            try await audioService.start(configuration: configuration)
            audioState = .started
            await adoptReportedAudioLatency()
            recognitionState = .startAttempted
            try await recognitionService.start(configuration: configuration)
            recognitionState = .started
            try await emitAudioDeviceStatus(configuration)
            phase = .capturing
            try await send(
                ChildFrame(
                    control: .captureStarted(
                        sessionID: configuration.sessionID,
                        operationID: operationID
                    )
                )
            )

        case let .pauseCapture(sessionID, operationID):
            let configuration = try requireConfigured(sessionID: sessionID)
            guard phase == .capturing else {
                throw SidecarSessionError.invalidState
            }
            phase = .pausing
            recognitionState = .stopped
            await recognitionService.stop()
            try await dropTurnForRecognitionRestart(sessionID: configuration.sessionID)
            try await audioService.pauseCapture()
            try await send(
                ChildFrame(
                    control: .capturePaused(
                        sessionID: configuration.sessionID,
                        operationID: operationID
                    )
                )
            )
            phase = .paused

        case let .resumeCapture(sessionID, operationID):
            let configuration = try requireConfigured(sessionID: sessionID)
            guard phase == .paused else {
                throw SidecarSessionError.invalidState
            }
            phase = .resuming
            recognitionState = .prepareAttempted
            // A recovery that the pause overtook still holds the recognizer.
            while isRecoveringRecognition {
                await withCheckedContinuation { continuation in
                    recoveryWaiters.append(continuation)
                }
            }
            try await recognitionService.prepare(configuration: configuration)
            recognitionState = .prepared
            try await audioService.resumeCapture()
            recognitionState = .startAttempted
            try await recognitionService.start(configuration: configuration)
            recognitionState = .started
            // A device change while capture is paused ends the session, so
            // the resumed session re-reports the devices it resumed on.
            try await emitAudioDeviceStatus(configuration)
            try await send(
                ChildFrame(
                    control: .captureResumed(
                        sessionID: configuration.sessionID,
                        operationID: operationID
                    )
                )
            )
            phase = .capturing

        case let .flushGeneration(sessionID, generationID, operationID):
            let configuration = try requireConfigured(sessionID: sessionID)
            // A parent flush can lose the race against a local barge-in flush
            // that already advanced the buffer to a newer generation. The
            // requested generation is gone either way, so acknowledge without
            // touching the newer generation's playback.
            let resumePhase: StablePhase?
            do {
                resumePhase = try reserveFlush(
                    throughGenerationID: generationID
                )
            } catch PlaybackBufferError.staleGeneration {
                resumePhase = nil
            }
            if resumePhase != nil {
                try await playbackService.flush(
                    throughGenerationID: generationID
                )
                closePlaybackIntervalAfterFlush()
                bargeInGate?.reset()
            }
            try await send(
                ChildFrame(
                    control: .playbackFlushed(
                        sessionID: configuration.sessionID,
                        generationID: generationID,
                        operationID: operationID
                    )
                )
            )
            if let resumePhase {
                restoreAfterFlush(resumePhase)
            }
            try await drainDeferredMedia()

        case let .shutdown(sessionID):
            let configuration = try requireConfigured(sessionID: sessionID)
            guard phase == .ready || phase == .capturing || phase == .paused else {
                throw SidecarSessionError.invalidState
            }
            phase = .terminating
            await cleanupServices()
            try await send(
                ChildFrame(control: .shutdownComplete(sessionID: configuration.sessionID))
            )
            phase = .terminated

        case .ready,
             .audioDeviceStatus,
             .captureStarted,
             .capturePaused,
             .captureResumed,
             .voiceActivity,
             .transcriptHypothesis,
             .playbackAccepted,
             .playbackRendered,
             .playbackFlushed,
             .failure,
             .shutdownComplete:
            throw SidecarSessionError.unexpectedControl
        }
    }

    /// Widens the playback margin by the latency the audio service reports.
    /// A device change ends the session, so the figures read once at start
    /// stay true; a service that reports none leaves the base margin.
    private func adoptReportedAudioLatency() async {
        guard let latencyProvider = audioService as? any SidecarAudioLatencyProviding else {
            return
        }
        let latency = await latencyProvider.reportedAudioLatency()
        reportedLatency = latency
        playbackMarginNanoseconds = [latency.inputNanoseconds, latency.outputNanoseconds]
            .reduce(playbackMarginBaseNanoseconds) { sum, addend in
                let (total, overflow) = sum.addingReportingOverflow(addend)
                return overflow ? .max : total
            }
    }

    // Device labels are informational. A device that cannot name itself
    // (aggregate and virtual devices often cannot) must never fail a capture
    // that is otherwise running, so the status frame is simply skipped.
    private func emitAudioDeviceStatus(
        _ configuration: SidecarConfiguration
    ) async throws {
        guard let statusProvider = audioService as? any SidecarAudioDeviceStatusProviding,
              let devices = try? await statusProvider.activeAudioDeviceStatus(),
              !devices.inputLabel.isEmpty,
              !devices.outputLabel.isEmpty
        else {
            return
        }
        try await send(
            ChildFrame(
                control: .audioDeviceStatus(
                    sessionID: configuration.sessionID,
                    inputLabel: devices.inputLabel,
                    outputLabel: devices.outputLabel
                )
            )
        )
    }

    /// The session empties its buffer before the player is stopped, so
    /// playback is audible until the playback service's flush returns. Frames
    /// of a later generation can remain, and keep the interval open.
    private func closePlaybackIntervalAfterFlush() {
        if !playbackBuffer.isPlaybackActive {
            playbackIntervals.close(atNanoseconds: clock())
        }
    }

    /// Stopping recognition discards the turn in progress. The recognizer
    /// that would have ended open speech is gone, so the session ends it at
    /// the last activity it sent. Call once recognition has stopped, when no
    /// activity of it can still be on its way.
    private func dropTurnForRecognitionRestart(sessionID: UInt64) async throws {
        turn = VoiceTurn()
        if voiceActivityActive {
            try await sendVoiceActivity(
                .speechEnded(atMilliseconds: lastVoiceActivityMilliseconds),
                sessionID: sessionID
            )
        }
    }

    /// Every frame the session sends leaves through here, in the session's
    /// version. A frame sent before any `StartSession` is at version 1.
    private func send(_ frame: ChildFrame) async throws {
        try await eventSink.send(
            frame.atVersion(protocolVersion ?? ChildProtocol.version)
        )
    }

    /// A frame in another version than the session's `StartSession` fails the
    /// session as a malformed frame, as an unknown version does.
    private func requireSessionVersion(
        _ frame: ChildFrame,
        fallbackSessionID: UInt64
    ) async throws {
        guard let protocolVersion, frame.version != protocolVersion else {
            return
        }
        try await fail(
            ChildProtocolError.unknownVersion(frame.version),
            fallbackSessionID: fallbackSessionID
        )
    }

    private func reserveFlush(
        throughGenerationID generationID: UInt64
    ) throws -> StablePhase {
        let resumePhase: StablePhase
        switch phase {
        case .ready:
            resumePhase = .ready
        case .capturing:
            resumePhase = .capturing
        case .paused:
            resumePhase = .paused
        default:
            throw SidecarSessionError.invalidState
        }
        var nextBuffer = playbackBuffer
        _ = try nextBuffer.flush(throughGenerationID: generationID)
        playbackBuffer = nextBuffer
        phase = .flushing(resumePhase)
        return resumePhase
    }

    private func restoreAfterFlush(_ resumePhase: StablePhase) {
        guard phase == .flushing(resumePhase) else {
            return
        }
        switch resumePhase {
        case .ready:
            phase = .ready
        case .capturing:
            phase = .capturing
        case .paused:
            phase = .paused
        }
        resumeStablePhaseWaiters()
    }

    // A flush holds the session in a transient phase across suspension
    // points, and asynchronous inputs — controls, rendered acknowledgements,
    // recognition events — regularly race it. They wait the flush out here
    // instead of tripping phase validation into a session failure.
    private func awaitStablePhase() async {
        while case .flushing = phase {
            await withCheckedContinuation { continuation in
                stablePhaseWaiters.append(continuation)
            }
        }
    }

    private func resumeStablePhaseWaiters() {
        let waiters = stablePhaseWaiters
        stablePhaseWaiters.removeAll()
        for waiter in waiters {
            waiter.resume()
        }
    }

    private func requireConfigured(
        sessionID: UInt64
    ) throws -> SidecarConfiguration {
        guard let configuration else {
            throw SidecarSessionError.invalidState
        }
        guard configuration.sessionID == sessionID else {
            throw SidecarSessionError.sessionMismatch
        }
        return configuration
    }

    private func requireReady(
        sessionID: UInt64
    ) throws -> SidecarConfiguration {
        let configuration = try requireConfigured(sessionID: sessionID)
        guard phase == .ready else {
            throw SidecarSessionError.invalidState
        }
        return configuration
    }

    private func requireCapturing() throws -> SidecarConfiguration {
        guard phase == .capturing, let configuration else {
            throw SidecarSessionError.invalidState
        }
        return configuration
    }

    /// Pausing and resuming change capture only, so a reply plays through
    /// both.
    private func requirePlaybackAvailable() throws -> SidecarConfiguration {
        guard let configuration else {
            throw SidecarSessionError.invalidState
        }
        switch phase {
        case .capturing, .pausing, .paused, .resuming:
            return configuration
        default:
            throw SidecarSessionError.invalidState
        }
    }

    private func requireAvailablePlaybackOperation() throws {
        if phase == .pausing || phase == .resuming {
            return
        }
        try requireAvailableOperation()
    }

    /// Whether the session is stopping recognition, or has stopped it and not
    /// started it again. A failure reported now is of the stopped recognizer,
    /// so there is nothing to recover. A failing session is left out: its
    /// failure must still reach the caller that exits the process.
    private var isRecognitionStopped: Bool {
        switch phase {
        case .pausing, .paused, .terminating, .terminated:
            return true
        case .resuming:
            switch recognitionState {
            case .prepareAttempted, .prepared:
                return true
            default:
                return false
            }
        default:
            return false
        }
    }

    private var isEnding: Bool {
        phase == .terminating || phase == .failing || phase == .terminated
    }

    private func requireAvailableOperation() throws {
        switch phase {
        case .awaitingSession, .ready, .capturing, .paused:
            return
        case .configuring,
             .starting,
             .pausing,
             .flushing,
             .resuming,
             .terminating,
             .failing,
             .terminated:
            throw SidecarSessionError.invalidState
        }
    }

    private func fail(
        _ error: any Error,
        fallbackSessionID: UInt64
    ) async throws -> Never {
        guard phase != .failing,
              phase != .terminating,
              phase != .terminated
        else {
            throw error
        }
        let sessionID = configuration?.sessionID ?? fallbackSessionID
        let failure: SidecarServiceFailure
        if let serviceFailure = error as? SidecarServiceFailure {
            failure = serviceFailure
        } else if error is PlaybackBufferError || error is ChildProtocolError {
            failure = SidecarServiceFailure(
                stage: .voiceSidecar,
                code: .malformedFrame
            )
        } else if error is SidecarSessionError {
            failure = SidecarServiceFailure(stage: .voiceSidecar, code: .invalidState)
        } else {
            failure = SidecarServiceFailure(stage: .voiceSidecar, code: .internal)
        }
        // Temporary diagnostic for failure triage; active only when
        // VOICE_SIDECAR_DIAG_PATH points at an existing file. The underlying
        // error never leaves the process through the protocol, which reports
        // only the typed stage and code.
        if let path = ProcessInfo.processInfo.environment["VOICE_SIDECAR_DIAG_PATH"],
            let handle = FileHandle(forWritingAtPath: path)
        {
            let line = "fail phase=\(phase) stage=\(failure.stage) code=\(failure.code) error=\(error)\n"
            if let data = line.data(using: .utf8) {
                handle.seekToEndOfFile()
                handle.write(data)
            }
            try? handle.close()
        }

        phase = .failing
        resumeStablePhaseWaiters()
        await cleanupServices()
        try await send(
            ChildFrame(
                control: .failure(
                    sessionID: sessionID,
                    stage: failure.stage,
                    code: failure.code
                )
            )
        )
        throw error
    }

    private func cleanupServices() async {
        guard !cleanupStarted else {
            return
        }
        cleanupStarted = true
        deferredMedia.removeAll()

        if recognitionState == .startAttempted || recognitionState == .started {
            recognitionState = .stopped
            await recognitionService.stop()
        }
        if audioState == .attempted || audioState == .started {
            audioState = .stopped
            await audioService.stop()
        }
        if recognitionState == .prepareAttempted || recognitionState == .prepared {
            recognitionState = .stopped
            await recognitionService.stop()
        }
        if !playbackStopped {
            playbackStopped = true
            await playbackService.stop()
        }
    }
}

/// What the session knows about the voice turn in progress.
private struct VoiceTurn {
    private(set) var finalSegmentIDs: Set<UInt64> = []
    private(set) var lastFinalSegmentID: UInt64?

    mutating func recordFinal(segmentID: UInt64) {
        finalSegmentIDs.insert(segmentID)
        lastFinalSegmentID = segmentID
    }

    mutating func dropFinals() {
        finalSegmentIDs = []
        lastFinalSegmentID = nil
    }
}
