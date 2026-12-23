import Foundation
import Testing

@testable import VoiceSidecarCore
@testable import VoiceSidecarMacOS

// A version 2 session fed the way a recognition backend feeds it: every
// 100 ms window goes into the turn buffer, through the speech gate and to the
// session, and the turn ends with the buffer's own turn end. Only the
// backend's model and the uptime clock are replaced; the session and the
// buffer's stamps read the same clock.

private actor FrameSink: SidecarEventSink {
    private(set) var frames: [ChildFrame] = []

    func send(_ frame: ChildFrame) async throws {
        frames.append(frame)
    }
}

private struct QuietAudio: SidecarAudioService {
    func start(configuration _: SidecarConfiguration) async throws {}
    func pauseCapture() async throws {}
    func resumeCapture() async throws {}
    func stop() async {}
}

private struct QuietRecognition: SidecarRecognitionService {
    func prepare(configuration _: SidecarConfiguration) async throws {}
    func start(configuration _: SidecarConfiguration) async throws {}
    func stop() async {}
}

private struct QuietPlayback: SidecarPlaybackService {
    func enqueue(_: PCMFrame) async throws {}
    func flush(throughGenerationID _: UInt64) async throws {}
    func stop() async {}
}

private let configuration = SidecarConfiguration(
    sessionID: 7,
    speechStartMilliseconds: 200,
    finalSilenceMilliseconds: 600,
    collectsTurnAudio: true
)

/// The speech start is published two windows (the 200 ms threshold) after
/// the speech began, and the sent audio starts the 300 ms pre-roll before it.
private let preRollSamples = 4_800

private func s(_ seconds: Double) -> UInt64 {
    UInt64((seconds * 1_000_000_000).rounded())
}

private final class ManualClock: @unchecked Sendable {
    private let lock = NSLock()
    private var nanoseconds: UInt64 = 0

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

private final class BackendDriver {
    let session: SidecarSession
    let sink = FrameSink()
    let turn = TurnAudioProcessor()
    let clock = ManualClock()
    var gate = RecognitionSpeechGate(thresholdMilliseconds: 200)
    /// When the latest window's buffer arrived, on the uptime clock.
    var windowEnd = s(1)
    var segmentID: UInt64 = 0

    init() async throws {
        clock.set(windowEnd)
        session = SidecarSession(
            audioService: QuietAudio(),
            recognitionService: QuietRecognition(),
            playbackService: QuietPlayback(),
            eventSink: sink,
            clock: clock.read
        )
        try await session.handleControl(
            ChildFrame(
                control: .startSession(
                    sessionID: 7,
                    speechStartMilliseconds: 200,
                    finalSilenceMilliseconds: 600
                )
            ).atVersion(2)
        )
        try await session.handleControl(
            ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
                .atVersion(2)
        )
        try turn.startRecordingLive(inputDeviceID: nil, callback: nil)
    }

    func windows(_ count: Int, speech: Bool) async throws {
        for _ in 0..<count {
            windowEnd += 100_000_000
            clock.set(windowEnd)
            let milliseconds = windowEnd / 1_000_000
            turn.append(
                [Float](repeating: speech ? 0.25 : 0, count: 1_600),
                arrivedAtNanoseconds: windowEnd
            )
            try await session.observeBargeInFromRecognitionWorker(
                isSpeech: speech,
                frameMilliseconds: 100,
                atMilliseconds: milliseconds
            )
            let transition = gate.observe(isSpeech: speech)
            turn.observe(transition, windowEndingAt: turn.capturePosition)
            switch transition {
            case .started:
                try await session.publishVoiceActivityFromRecognitionWorker(
                    .speechStarted(atMilliseconds: milliseconds)
                )
            case .ended:
                try await session.publishVoiceActivityFromRecognitionWorker(
                    .speechEnded(atMilliseconds: milliseconds)
                )
            case .continued, .none:
                break
            }
        }
    }

    func final() async throws {
        segmentID += 1
        try await session.publishRecognitionHypothesisFromWorker(
            RecognitionHypothesis(segmentID: segmentID, text: "final", engineFinal: true)
        )
    }

    /// The final-silence reset, as SenseVoice runs it.
    @discardableResult
    func endTurn() async throws -> RecognitionTurnEnd {
        let end = turn.turnEnd(configuration: configuration, discontinuities: 0)
        try await session.publishTurnEndedFromRecognitionWorker(end)
        turn.beginTransition()
        try turn.startRecordingLive(inputDeviceID: nil, callback: nil)
        segmentID = 0
        return end
    }

    func startPlayback(generationID: UInt64) async throws -> PCMFrame {
        let frame = try PCMFrame(
            turnID: generationID,
            generationID: generationID,
            utteranceID: 1,
            sequence: 0,
            format: PCMFormat(
                sampleRateHz: 24_000,
                channels: 1,
                sampleFormat: .signed16LittleEndian
            ),
            bytes: Data(repeating: 0, count: 960)
        )
        try await session.handleMedia(
            ChildFrame(audioSessionID: 7, frame: frame).atVersion(2)
        )
        return frame
    }

    /// The reply's last frame is rendered `after` nanoseconds past the latest
    /// window's arrival.
    func render(_ frame: PCMFrame, after: UInt64 = 0) async throws {
        clock.set(windowEnd + after)
        try await session.playbackRendered(frame.identity)
    }

    func turnAudio() async -> [TurnAudioFrame] {
        await sink.frames.compactMap(\.turnAudio)
    }
}

@Test
func aShortTurnAfterALongSilenceSendsOnlyTheSpeechInTheBuffer() async throws {
    let driver = try await BackendDriver()
    try await driver.windows(150, speech: false)
    try await driver.windows(15, speech: true)
    try await driver.final()
    try await driver.windows(6, speech: false)
    try await driver.endTurn()

    let audio = try #require(await driver.turnAudio().first)
    // The pre-roll, 1.5 s of speech and the window that ended it; not the
    // 15 s of silence before it.
    #expect(audio.samples.count == preRollSamples + 24_000 + 1_600)
    #expect(audio.samples.suffix(1_600 + 24_000).prefix(24_000).allSatisfy { $0 == 8_192 })
    #expect(!audio.playbackOverlap)
}

@Test
func playbackInTheGapThatEndedBeforeThePersonSpeaksLeavesTheTurnUnmarked() async throws {
    let driver = try await BackendDriver()
    // A first turn, then the companion's reply in the gap.
    try await driver.windows(10, speech: true)
    try await driver.final()
    try await driver.windows(6, speech: false)
    try await driver.endTurn()
    let reply = try await driver.startPlayback(generationID: 5)
    try await driver.windows(60, speech: false)
    try await driver.render(reply)
    try await driver.windows(20, speech: false)

    try await driver.windows(15, speech: true)
    try await driver.final()
    try await driver.windows(6, speech: false)
    try await driver.endTurn()

    let audio = await driver.turnAudio()
    #expect(audio.count == 2)
    #expect(audio.last?.samples.count == preRollSamples + 24_000 + 1_600)
    #expect(audio.last?.playbackOverlap == false)
}

@Test
func playbackInAPauseInsideTheTurnMarksIt() async throws {
    let driver = try await BackendDriver()
    try await driver.windows(10, speech: false)
    try await driver.windows(10, speech: true)
    try await driver.windows(1, speech: false)
    let reply = try await driver.startPlayback(generationID: 5)
    try await driver.windows(2, speech: false)
    try await driver.render(reply)
    try await driver.windows(1, speech: false)
    try await driver.windows(10, speech: true)
    try await driver.final()
    try await driver.windows(6, speech: false)
    try await driver.endTurn()

    let audio = try #require(await driver.turnAudio().first)
    // Both stretches and the pause between them.
    #expect(audio.samples.count == preRollSamples + (10 + 4 + 10 + 1) * 1_600)
    #expect(audio.playbackOverlap)
}

@Test
func aTurnWithAFinalButNoSpeechStartSendsNothing() async throws {
    let driver = try await BackendDriver()
    // Speech shorter than the threshold never starts the gate.
    try await driver.windows(30, speech: false)
    try await driver.windows(1, speech: true)
    try await driver.final()
    try await driver.windows(6, speech: false)
    try await driver.endTurn()

    #expect(await driver.turnAudio().isEmpty)
}

@Test
func thePreRollCountIsTheSamplesBeforeTheFirstSpeechWindow() async throws {
    let driver = try await BackendDriver()
    try await driver.windows(150, speech: false)
    try await driver.windows(15, speech: true)
    try await driver.final()
    try await driver.windows(6, speech: false)
    let end = try await driver.endTurn()

    // Speech began in the window that arrived at 16.1 s; the sent samples
    // start 300 ms before it and end with the window that ended the speech.
    let capture = try #require(end.capture)
    #expect(capture.preRollSamples == 4_800)
    #expect(capture.firstSampleNanoseconds == s(15.7))
    #expect(capture.lastSampleNanoseconds == s(17.6) - turnAudioSampleNanoseconds)
    // The pre-roll the next turn starts from: the last 300 ms before the reset.
    #expect(capture.nextTurnEarliestNanoseconds == s(17.8))
}

@Test
func playbackOverOnlyTheUnsentStartOfALongTurnLeavesItUnmarked() async throws {
    let driver = try await BackendDriver()
    try await driver.windows(30, speech: false)
    // The person speaks over a reply, which the barge-in stops within the
    // turn's first second; only the last 160,000 samples are sent.
    _ = try await driver.startPlayback(generationID: 5)
    try await driver.windows(120, speech: true)
    try await driver.final()
    try await driver.windows(6, speech: false)
    let end = try await driver.endTurn()

    let audio = try #require(await driver.turnAudio().first)
    #expect(audio.samples.count == 160_000)
    #expect(!audio.playbackOverlap)
    #expect(end.capture?.preRollSamples == 0)
}

@Test
func anAnswerStraightAfterTheReplyIsTrimmedAndUnmarked() async throws {
    let driver = try await BackendDriver()
    try await driver.windows(30, speech: false)
    let reply = try await driver.startPlayback(generationID: 5)
    try await driver.windows(20, speech: false)
    try await driver.render(reply, after: 50_000_000)
    // The first speech window begins 150 ms after the reply was rendered.
    try await driver.windows(2, speech: false)
    try await driver.windows(15, speech: true)
    try await driver.final()
    try await driver.windows(6, speech: false)
    let end = try await driver.endTurn()

    // The reply's end plus the 100 ms margin falls 250 ms into the turn's
    // samples, inside the 300 ms pre-roll.
    let trimmed = 4_000
    let audio = try #require(await driver.turnAudio().first)
    #expect(end.samples.count == preRollSamples + 24_000 + 1_600)
    #expect(audio.samples.count == end.samples.count - trimmed)
    #expect(audio.samples == TurnAudioSnapshot.pcm16(ContiguousArray(end.samples.dropFirst(trimmed))))
    #expect(!audio.playbackOverlap)
}

@Test
func aTurnEndAfterTheTransitionOpenedNamesTheTransitionSamplesFirstSample() async throws {
    let driver = try await BackendDriver()
    try await driver.windows(30, speech: false)
    try await driver.windows(15, speech: true)
    try await driver.final()
    try await driver.windows(6, speech: false)
    // WhisperKit opens the transition before it cuts the turn, and a capture
    // buffer can arrive in between: the next turn still starts with the
    // pre-roll the transition took, 300 ms before the reset at 6.1 s.
    driver.turn.beginTransition()
    driver.windowEnd += 100_000_000
    driver.turn.append([Float](repeating: 0, count: 1_600), arrivedAtNanoseconds: driver.windowEnd)
    let end = driver.turn.turnEnd(configuration: configuration, discontinuities: 0)

    #expect(end.capture?.nextTurnEarliestNanoseconds == s(5.8))
}

private enum IdleCut {
    case never
    /// As SenseVoice cuts it, within one voice window.
    case atOnce
    /// As WhisperKit cuts it: capture goes on while the transcriber stops.
    case overTwoWindows
}

/// One turn after `idleWindows` windows of silence, with capture running
/// `lag` windows ahead of the voice windows, as a backend feeds it. Every
/// sample has its own value. Returns the turn's end and what a decoder is
/// given just before it.
private func turnAfterIdle(
    windows idleWindows: Int,
    lag: Int,
    configuration: SidecarConfiguration,
    cut: IdleCut
) throws -> (end: RecognitionTurnEnd, decoded: [Float], largest: Int) {
    let turn = TurnAudioProcessor()
    try turn.startRecordingLive(inputDeviceID: nil, callback: nil)
    var gate = RecognitionSpeechGate(
        thresholdMilliseconds: configuration.speechStartMilliseconds
    )
    var turnHoldsSpeech = false
    var restartsAt: Int?
    var largest = 0
    let speech = idleWindows..<(idleWindows + 15)
    let count = speech.upperBound + 6
    for captured in 0..<(count + lag) {
        turn.append(
            (0..<1_600).map { Float(captured * 1_600 + $0) },
            arrivedAtNanoseconds: s(1) + UInt64(captured + 1) * 100_000_000
        )
        largest = max(largest, turn.audioSamples.count)
        if captured == restartsAt {
            try turn.startRecordingLive(inputDeviceID: nil, callback: nil)
            restartsAt = nil
        }
        let window = captured - lag
        guard window >= 0 else {
            continue
        }
        let position = UInt64(window + 1) * 1_600
        let isSpeech = speech.contains(window)
        let transition = gate.observe(isSpeech: isSpeech)
        turn.observe(transition, windowEndingAt: position)
        turnHoldsSpeech = turnHoldsSpeech || transition == .started
        guard cut != .never, !isSpeech, !turnHoldsSpeech, turn.exceedsIdleLimit else {
            continue
        }
        turn.beginIdleTransition(windowEndingAt: position, configuration: configuration)
        if cut == .overTwoWindows {
            turn.stopRecording()
            restartsAt = captured + 2
        } else {
            try turn.startRecordingLive(inputDeviceID: nil, callback: nil)
        }
    }
    let decoded = turn.samples(from: 0).samples
    return (turn.turnEnd(configuration: configuration, discontinuities: 0), decoded, largest)
}

@Test(arguments: [UInt64(100), 250, 1_000], [IdleCut.atOnce, .overTwoWindows])
private func cuttingIdleAudioChangesNoTurn(
    speechStartMilliseconds: UInt64,
    cut: IdleCut
) throws {
    let configuration = SidecarConfiguration(
        sessionID: 7,
        speechStartMilliseconds: speechStartMilliseconds,
        finalSilenceMilliseconds: 600,
        collectsTurnAudio: true
    )
    // Speech starting on, and around, the window that cuts the buffer.
    for idleWindows in [0, 30, 99, 100, 101, 102, 103, 150] {
        for lag in [0, 7] {
            let whole = try turnAfterIdle(
                windows: idleWindows, lag: lag, configuration: configuration, cut: .never
            )
            let bounded = try turnAfterIdle(
                windows: idleWindows, lag: lag, configuration: configuration, cut: cut
            )
            #expect(!whole.end.samples.isEmpty)
            #expect(bounded.end == whole.end)
            // The decoder's audio is the same up to where it was cut.
            #expect(whole.decoded.suffix(bounded.decoded.count) == bounded.decoded[...])
            if idleWindows + lag < 100 {
                #expect(bounded.decoded == whole.decoded)
            }
        }
    }
}

@Test
func idleAudioIsCutToTheLeadASpeechStartCanTake() throws {
    let turn = TurnAudioProcessor()
    try turn.startRecordingLive(inputDeviceID: nil, callback: nil)
    for window in 1...101 {
        turn.append(
            [Float](repeating: 0, count: 1_600),
            arrivedAtNanoseconds: s(1) + UInt64(window) * 100_000_000
        )
    }
    #expect(turn.exceedsIdleLimit)

    turn.beginIdleTransition(
        windowEndingAt: turn.capturePosition,
        configuration: configuration
    )
    try turn.startRecordingLive(inputDeviceID: nil, callback: nil)

    // The 200 ms speech-start threshold and the 300 ms pre-roll.
    #expect(turn.audioSamples.count == 8_000)
    #expect(turn.samples(from: 0).endPosition == turn.capturePosition)
}
