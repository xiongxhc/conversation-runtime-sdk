import AVFoundation
import Foundation
import Testing

@testable import VoiceSidecarCore
@testable import VoiceSidecarMacOS

private let senseVoiceModelDirectory = FileManager.default
    .homeDirectoryForCurrentUser
    .appendingPathComponent(
        ".local/share/conversation-runtime/models/sensevoice/"
            + "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17",
        isDirectory: true
    )

private func senseVoiceModelAvailable() -> Bool {
    FileManager.default.fileExists(
        atPath: senseVoiceModelDirectory
            .appendingPathComponent("model.int8.onnx").path
    )
        && FileManager.default.fileExists(
            atPath: senseVoiceModelDirectory
                .appendingPathComponent("tokens.txt").path
        )
}

private func loadTestWavSamples(_ name: String) throws -> [Float] {
    let url = senseVoiceModelDirectory
        .appendingPathComponent("test_wavs", isDirectory: true)
        .appendingPathComponent(name, isDirectory: false)
    let file = try AVAudioFile(forReading: url)
    let format = file.processingFormat
    try #require(format.sampleRate == 16_000)
    try #require(format.channelCount == 1)
    let buffer = try #require(
        AVAudioPCMBuffer(
            pcmFormat: format,
            frameCapacity: AVAudioFrameCount(file.length)
        )
    )
    try file.read(into: buffer)
    let channel = try #require(buffer.floatChannelData?[0])
    return Array(
        UnsafeBufferPointer(
            start: channel,
            count: Int(buffer.frameLength)
        )
    )
}

@Test
func senseVoicePrepareRejectsMissingModelDirectory() async {
    let recognition = SenseVoiceRecognition(
        modelPath: "/definitely/missing/sensevoice-model",
        audioProcessor: VoiceProcessingAudioProcessor(
            engine: VoiceProcessingEngine()
        )
    )
    await #expect(
        throws: SidecarServiceFailure(
            stage: .speechRecognizer,
            code: .recognitionFailed
        )
    ) {
        try await recognition.prepare(
            configuration: SidecarConfiguration(
                sessionID: 1,
                speechStartMilliseconds: 200,
                finalSilenceMilliseconds: 600
            )
        )
    }
}

@Test
func senseVoicePrepareRejectsUnsupportedLanguage() async {
    let recognition = SenseVoiceRecognition(
        modelPath: "/definitely/missing/sensevoice-model",
        audioProcessor: VoiceProcessingAudioProcessor(
            engine: VoiceProcessingEngine()
        ),
        language: "de"
    )
    await #expect(
        throws: SidecarServiceFailure(
            stage: .speechRecognizer,
            code: .recognitionFailed
        )
    ) {
        try await recognition.prepare(
            configuration: SidecarConfiguration(
                sessionID: 1,
                speechStartMilliseconds: 200,
                finalSilenceMilliseconds: 600
            )
        )
    }
}

@Test
func senseVoiceSegmentTrackerNumbersPartialsAndFinals() {
    var tracker = SenseVoiceSegmentTracker()

    let firstPartial = tracker.partialHypothesis(text: "你好")
    #expect(
        firstPartial
            == RecognitionHypothesis(
                segmentID: 1,
                text: "你好",
                engineFinal: false
            )
    )
    #expect(tracker.partialHypothesis(text: "你好") == nil)

    let final = tracker.finalHypothesis(
        text: "你好世界",
        decodedThrough: 32_000
    )
    #expect(
        final
            == RecognitionHypothesis(
                segmentID: 1,
                text: "你好世界",
                engineFinal: true
            )
    )
    #expect(tracker.finalizedPosition == 32_000)

    let nextPartial = tracker.partialHypothesis(text: "hello")
    #expect(
        nextPartial
            == RecognitionHypothesis(
                segmentID: 2,
                text: "hello",
                engineFinal: false
            )
    )
}

@Test
func senseVoiceSegmentTrackerSkipsUnrecognizableText() {
    var tracker = SenseVoiceSegmentTracker()

    #expect(tracker.partialHypothesis(text: "  ") == nil)
    #expect(tracker.partialHypothesis(text: "…") == nil)
    #expect(tracker.finalHypothesis(text: "", decodedThrough: 8_000) == nil)
    #expect(tracker.finalizedPosition == 8_000)
    #expect(
        tracker.finalHypothesis(text: "ok", decodedThrough: 16_000)?
            .segmentID == 1
    )
}

@Test
func senseVoiceSegmentTrackerResetsForNewTurn() {
    var tracker = SenseVoiceSegmentTracker()
    _ = tracker.finalHypothesis(text: "first", decodedThrough: 16_000)
    #expect(tracker.segmentID == 2)

    tracker.resetForNewTurn()

    #expect(tracker.segmentID == 1)
    #expect(tracker.finalizedPosition == 0)
    #expect(
        tracker.partialHypothesis(text: "first") != nil,
        "reset must clear partial de-duplication state"
    )
}

@Test
func senseVoiceDecodesBundledChineseAndEnglishClips() throws {
    guard senseVoiceModelAvailable() else {
        return
    }
    let engine = SenseVoiceEngine(
        modelFilePath: senseVoiceModelDirectory
            .appendingPathComponent("model.int8.onnx").path,
        tokensFilePath: senseVoiceModelDirectory
            .appendingPathComponent("tokens.txt").path,
        language: "auto"
    )

    let chinese = engine.transcribe(try loadTestWavSamples("zh.wav"))
    #expect(!chinese.isEmpty)
    #expect(
        chinese.unicodeScalars.contains {
            (0x4E00...0x9FFF).contains($0.value)
        },
        "expected CJK content, got: \(chinese)"
    )

    let english = engine.transcribe(try loadTestWavSamples("en.wav"))
    #expect(!english.isEmpty)
    #expect(
        english.range(
            of: "[A-Za-z]{2,}",
            options: .regularExpression
        ) != nil,
        "expected latin words, got: \(english)"
    )
}

private actor TurnAudioTestSink: SidecarEventSink {
    private(set) var frames: [ChildFrame] = []

    var hasTurnAudio: Bool {
        frames.contains { $0.turnAudio != nil }
    }

    func send(_ frame: ChildFrame) async throws {
        frames.append(frame)
    }
}

private actor TurnEndRecorder {
    private(set) var sampleCounts: [Int] = []

    func record(_ event: WhisperKitRecognitionEvent) {
        if case .turnEnded(let end) = event {
            sampleCounts.append(end.samples.count)
        }
    }
}

/// The order of speech windows, speech starts, speech ends and turn ends a
/// backend published. Holds window times, never audio or text.
private actor SpeechEventLog {
    private enum Mark {
        case speechWindow(atMilliseconds: UInt64)
        case speechStarted
        case speechEnded(atMilliseconds: UInt64)
        case turnEnded
    }

    private var marks: [Mark] = []

    func record(_ event: WhisperKitRecognitionEvent) {
        switch event {
        case .voiceWindow(isSpeech: true, frameMilliseconds: _, let atMilliseconds):
            marks.append(.speechWindow(atMilliseconds: atMilliseconds))
        case .activity(.speechStarted):
            marks.append(.speechStarted)
        case .activity(.speechEnded(let atMilliseconds)):
            marks.append(.speechEnded(atMilliseconds: atMilliseconds))
        case .turnEnded:
            marks.append(.turnEnded)
        default:
            break
        }
    }

    /// Whether, before the first turn end, a window the detector took for
    /// speech came while the gate was not speaking, after the last speech
    /// end and before that end's final silence ran out, with no speech start
    /// after it: the window that put the first final-silence timer off.
    func strayWindowPutTheFirstResetOff(
        finalSilenceMilliseconds: UInt64
    ) -> Bool {
        var lastEnd: UInt64?
        var stray = false
        for mark in marks {
            switch mark {
            case .speechWindow(let atMilliseconds):
                if let lastEnd,
                    atMilliseconds < lastEnd + finalSilenceMilliseconds
                {
                    stray = true
                }
            case .speechStarted:
                lastEnd = nil
                stray = false
            case .speechEnded(let atMilliseconds):
                lastEnd = atMilliseconds
                stray = false
            case .turnEnded:
                return stray
            }
        }
        return stray
    }
}

private struct IdleAudioService: SidecarAudioService {
    func start(configuration _: SidecarConfiguration) async throws {}
    func pauseCapture() async throws {}
    func resumeCapture() async throws {}
    func stop() async {}
}

private struct IdlePlaybackService: SidecarPlaybackService {
    func enqueue(_: PCMFrame) async throws {}
    func flush(throughGenerationID _: UInt64) async throws {}
    func stop() async {}
}

private func captureBuffer(_ samples: ArraySlice<Float>) throws -> AVAudioPCMBuffer {
    let format = try #require(
        AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: 16_000,
            channels: 1,
            interleaved: false
        )
    )
    let buffer = try #require(
        AVAudioPCMBuffer(
            pcmFormat: format,
            frameCapacity: AVAudioFrameCount(samples.count)
        )
    )
    buffer.frameLength = AVAudioFrameCount(samples.count)
    let channel = try #require(buffer.floatChannelData?[0])
    for (offset, sample) in samples.enumerated() {
        channel[offset] = sample
    }
    return buffer
}

@Test(.enabled(if: senseVoiceModelAvailable()), arguments: [UInt16(1), UInt16(2)])
func finalSilencePublishesTheTurnBeforeItsBufferIsCleared(version: UInt16) async throws {
    let audioProcessor = VoiceProcessingAudioProcessor(
        engine: VoiceProcessingEngine()
    )
    let recognition = SenseVoiceRecognition(
        modelPath: senseVoiceModelDirectory.path,
        audioProcessor: audioProcessor
    )
    let sink = TurnAudioTestSink()
    let session = SidecarSession(
        audioService: IdleAudioService(),
        recognitionService: recognition,
        playbackService: IdlePlaybackService(),
        eventSink: sink
    )
    let publisher = SidecarRecognitionEventPublisher(session: session)
    let turnEnds = TurnEndRecorder()
    await recognition.setEventHandler { event in
        await turnEnds.record(event)
        return try await publisher.publish(event)
    }
    try await session.handleControl(
        ChildFrame(
            control: .startSession(
                sessionID: 7,
                speechStartMilliseconds: 200,
                finalSilenceMilliseconds: 1_000
            )
        ).atVersion(version)
    )
    try await session.handleControl(
        ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
            .atVersion(version)
    )

    // The clip goes in five times faster than real time, so pauses inside
    // it stay far shorter than the final silence and the clip is one turn.
    // It stops after its first 4.4 s, which end in speech, so the turn ends
    // on its last speech end with no lone speech window after it; the whole
    // clip, which has one, is the stray-window test's case below.
    // Three times over, 13.2 s, is longer than the 10 s a turn keeps.
    let clip = Array(try loadTestWavSamples("zh.wav").prefix(70_400))
    let speech = clip + clip + clip
    for start in stride(from: 0, to: speech.count, by: 1_600) {
        audioProcessor.consumeCaptureEvent(
            .buffer(
                try captureBuffer(speech[start..<min(start + 1_600, speech.count)]),
                arrivedAtNanoseconds: DispatchTime.now().uptimeNanoseconds
            )
        )
        try await Task.sleep(for: .milliseconds(20))
    }
    // Silence twice as fast as real time, until the turn ends. A version 1
    // session never sends turn audio, so it gets 3 s: three final silences.
    let silence = [Float](repeating: 0, count: 1_600)
    let deadline = ContinuousClock.now.advanced(
        by: version == 2 ? .seconds(30) : .seconds(3)
    )
    while await !sink.hasTurnAudio, ContinuousClock.now < deadline {
        audioProcessor.consumeCaptureEvent(
            .buffer(
                try captureBuffer(silence[...]),
                arrivedAtNanoseconds: DispatchTime.now().uptimeNanoseconds
            )
        )
        try await Task.sleep(for: .milliseconds(50))
    }
    try await session.handleControl(
        ChildFrame(control: .shutdown(sessionID: 7)).atVersion(version)
    )

    let frames = await sink.frames
    guard version == 2 else {
        // A version 1 session's backend copies and publishes no turn audio.
        #expect(await turnEnds.sampleCounts.isEmpty)
        #expect(!frames.contains { $0.turnAudio != nil })
        #expect(frames.contains {
            guard case .transcriptHypothesis(_, let hypothesis) = $0.control else {
                return false
            }
            return hypothesis.engineFinal
        })
        #expect(frames.allSatisfy { $0.version == 1 })
        return
    }
    let turnAudioIndex = try #require(frames.firstIndex { $0.turnAudio != nil })
    let turnAudio = try #require(frames[turnAudioIndex].turnAudio)
    let finals = frames[..<turnAudioIndex].compactMap { frame -> UInt64? in
        guard case .transcriptHypothesis(_, let hypothesis) = frame.control,
            hypothesis.engineFinal
        else {
            return nil
        }
        return hypothesis.segmentID
    }
    // Every final of the turn was written before its audio.
    #expect(!finals.isEmpty)
    #expect(turnAudio.segmentID == finals.last)
    #expect(turnAudio.finalSegments == UInt16(Set(finals).count))
    #expect(!turnAudio.playbackOverlap)
    // The audio is the turn's last 10 s, not the pre-roll left after the
    // reset.
    #expect(turnAudio.samples.count == 160_000)
    #expect(turnAudio.samples.contains { abs(Int($0)) > 1_000 })
    #expect(frames.filter { $0.turnAudio != nil }.count == 1)
    #expect(frames.allSatisfy { $0.version == 2 })
    // The backend handed over only the turn's speech, already cut to 10 s.
    #expect(await turnEnds.sampleCounts == [160_000])
}

@Test(.enabled(if: senseVoiceModelAvailable()))
func senseVoiceSendsOnlyTheSpeechOfAShortTurnAfterALongSilence() async throws {
    let audioProcessor = VoiceProcessingAudioProcessor(
        engine: VoiceProcessingEngine()
    )
    let recognition = SenseVoiceRecognition(
        modelPath: senseVoiceModelDirectory.path,
        audioProcessor: audioProcessor
    )
    let sink = TurnAudioTestSink()
    let session = SidecarSession(
        audioService: IdleAudioService(),
        recognitionService: recognition,
        playbackService: IdlePlaybackService(),
        eventSink: sink
    )
    let publisher = SidecarRecognitionEventPublisher(session: session)
    await recognition.setEventHandler { event in
        try await publisher.publish(event)
    }
    try await session.handleControl(
        ChildFrame(
            control: .startSession(
                sessionID: 7,
                speechStartMilliseconds: 200,
                finalSilenceMilliseconds: 1_000
            )
        ).atVersion(2)
    )
    try await session.handleControl(
        ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
            .atVersion(2)
    )

    // 12 s of silence, five times faster than real time: no speech, so no
    // reset, and the turn buffer is cut once it holds more than 10 s.
    let silence = [Float](repeating: 0, count: 1_600)
    for _ in 0..<120 {
        audioProcessor.consumeCaptureEvent(
            .buffer(
                try captureBuffer(silence[...]),
                arrivedAtNanoseconds: DispatchTime.now().uptimeNanoseconds
            )
        )
        try await Task.sleep(for: .milliseconds(20))
    }
    // Then 4.4 s of speech, as in the test above.
    let speech = Array(try loadTestWavSamples("zh.wav").prefix(70_400))
    for start in stride(from: 0, to: speech.count, by: 1_600) {
        audioProcessor.consumeCaptureEvent(
            .buffer(
                try captureBuffer(speech[start..<min(start + 1_600, speech.count)]),
                arrivedAtNanoseconds: DispatchTime.now().uptimeNanoseconds
            )
        )
        try await Task.sleep(for: .milliseconds(20))
    }
    let deadline = ContinuousClock.now.advanced(by: .seconds(30))
    while await !sink.hasTurnAudio, ContinuousClock.now < deadline {
        audioProcessor.consumeCaptureEvent(
            .buffer(
                try captureBuffer(silence[...]),
                arrivedAtNanoseconds: DispatchTime.now().uptimeNanoseconds
            )
        )
        try await Task.sleep(for: .milliseconds(50))
    }
    try await session.handleControl(
        ChildFrame(control: .shutdown(sessionID: 7)).atVersion(2)
    )

    let turnAudio = try #require(await sink.frames.compactMap(\.turnAudio).first)
    // The speech and its lead (the 200 ms speech-start threshold and the
    // 300 ms pre-roll), not the silence before it: well under 10 s.
    #expect(turnAudio.samples.count > 32_000)
    #expect(turnAudio.samples.count <= 70_400 + 8_000 + 16_000)
    #expect(turnAudio.samples.contains { abs(Int($0)) > 1_000 })
    #expect(!turnAudio.playbackOverlap)
}

@Test(.enabled(if: senseVoiceModelAvailable()))
func aStraySpeechWindowAfterTheSpeechEndStillLetsTheTurnEnd() async throws {
    let audioProcessor = VoiceProcessingAudioProcessor(
        engine: VoiceProcessingEngine()
    )
    let recognition = SenseVoiceRecognition(
        modelPath: senseVoiceModelDirectory.path,
        audioProcessor: audioProcessor
    )
    let sink = TurnAudioTestSink()
    let session = SidecarSession(
        audioService: IdleAudioService(),
        recognitionService: recognition,
        playbackService: IdlePlaybackService(),
        eventSink: sink
    )
    let publisher = SidecarRecognitionEventPublisher(session: session)
    let log = SpeechEventLog()
    await recognition.setEventHandler { event in
        await log.record(event)
        return try await publisher.publish(event)
    }
    try await session.handleControl(
        ChildFrame(
            control: .startSession(
                sessionID: 7,
                speechStartMilliseconds: 200,
                finalSilenceMilliseconds: 1_000
            )
        ).atVersion(2)
    )
    try await session.handleControl(
        ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
            .atVersion(2)
    )

    // The whole clip, five times faster than real time. Past its first
    // 4.4 s, a lone window the VAD takes for speech follows the speech end.
    let speech = try loadTestWavSamples("zh.wav")
    for start in stride(from: 0, to: speech.count, by: 1_600) {
        audioProcessor.consumeCaptureEvent(
            .buffer(
                try captureBuffer(speech[start..<min(start + 1_600, speech.count)]),
                arrivedAtNanoseconds: DispatchTime.now().uptimeNanoseconds
            )
        )
        try await Task.sleep(for: .milliseconds(20))
    }
    let silence = [Float](repeating: 0, count: 1_600)
    let deadline = ContinuousClock.now.advanced(by: .seconds(30))
    while await !sink.hasTurnAudio, ContinuousClock.now < deadline {
        audioProcessor.consumeCaptureEvent(
            .buffer(
                try captureBuffer(silence[...]),
                arrivedAtNanoseconds: DispatchTime.now().uptimeNanoseconds
            )
        )
        try await Task.sleep(for: .milliseconds(50))
    }
    try await session.handleControl(
        ChildFrame(control: .shutdown(sessionID: 7)).atVersion(2)
    )

    #expect(
        await log.strayWindowPutTheFirstResetOff(finalSilenceMilliseconds: 1_000),
        "premise did not hold: no lone speech window came after the speech end and before its final silence ran out, so this run did not test the stray-window path"
    )
    // The silence after the stray window ends the turn.
    let turnAudio = try #require(await sink.frames.compactMap(\.turnAudio).first)
    #expect(turnAudio.samples.contains { abs(Int($0)) > 1_000 })
    #expect(!turnAudio.playbackOverlap)
}

/// Speech starts and voice windows a backend published, split at its first
/// capture discontinuity. Counts only, never audio or text.
private actor DiscontinuityLog {
    private(set) var windowsBefore = 0
    private(set) var windowsAfter = 0
    private(set) var startsBefore = 0
    private(set) var startsAfter = 0
    private var sawDiscontinuity = false

    func record(_ event: WhisperKitRecognitionEvent) {
        switch event {
        case .captureDiscontinuity:
            sawDiscontinuity = true
        case .voiceWindow:
            if sawDiscontinuity { windowsAfter += 1 } else { windowsBefore += 1 }
        case .activity(.speechStarted):
            if sawDiscontinuity { startsAfter += 1 } else { startsBefore += 1 }
        default:
            break
        }
    }
}

@Test(.enabled(if: senseVoiceModelAvailable()))
func aQuietClipStartsSpeechAfterSilenceButNotStraightAfterADiscontinuity() async throws {
    let audioProcessor = VoiceProcessingAudioProcessor(
        engine: VoiceProcessingEngine()
    )
    let recognition = SenseVoiceRecognition(
        modelPath: senseVoiceModelDirectory.path,
        audioProcessor: audioProcessor
    )
    let session = SidecarSession(
        audioService: IdleAudioService(),
        recognitionService: recognition,
        playbackService: IdlePlaybackService(),
        eventSink: TurnAudioTestSink()
    )
    let publisher = SidecarRecognitionEventPublisher(session: session)
    let log = DiscontinuityLog()
    await recognition.setEventHandler { event in
        await log.record(event)
        return try await publisher.publish(event)
    }
    try await session.handleControl(
        ChildFrame(
            control: .startSession(
                sessionID: 7,
                speechStartMilliseconds: 200,
                finalSilenceMilliseconds: 1_000
            )
        )
    )
    try await session.handleControl(
        ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
    )

    // The clip scaled so its speech sits between 0.01 and 0.04: under the
    // highest level, above the lowest.
    let clip = try loadTestWavSamples("zh.wav").map { $0 * 0.12 }
    let windowLevels = stride(from: 0, to: clip.count, by: 1_600).map { start in
        let window = clip[start..<min(start + 1_600, clip.count)]
        return (window.reduce(0) { $0 + $1 * $1 } / Float(window.count)).squareRoot()
    }
    try #require(windowLevels.allSatisfy { $0 < 0.04 })
    try #require(windowLevels.filter { $0 > 0.01 }.count >= 20)

    func feed(_ samples: ArraySlice<Float>) async throws {
        for start in stride(from: samples.startIndex, to: samples.endIndex, by: 1_600) {
            audioProcessor.consumeCaptureEvent(
                .buffer(
                    try captureBuffer(samples[start..<min(start + 1_600, samples.endIndex)]),
                    arrivedAtNanoseconds: DispatchTime.now().uptimeNanoseconds
                )
            )
            try await Task.sleep(for: .milliseconds(20))
        }
    }
    func waitFor(_ condition: () async -> Bool) async throws {
        let deadline = ContinuousClock.now.advanced(by: .seconds(10))
        while await !condition(), ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(20))
        }
    }

    // 2 s of silence: 20 closed tenths of zeros, so the level is 0.01.
    try await feed([Float](repeating: 0, count: 32_000)[...])
    try await feed(clip[...])
    let windowsBefore = (32_000 + clip.count) / 1_600
    try await waitFor { await log.windowsBefore == windowsBefore }

    // A discontinuity clears the history, so the level is 0.04 again until
    // 20 closed tenths are seen: the clip's first 2 s start nothing.
    audioProcessor.consumeCaptureEvent(.discontinuity)
    try await feed(clip.prefix(32_000))
    try await waitFor { await log.windowsAfter == 20 }

    try await session.handleControl(
        ChildFrame(control: .shutdown(sessionID: 7))
    )

    #expect(await log.windowsBefore == windowsBefore)
    #expect(await log.startsBefore >= 1)
    #expect(await log.windowsAfter == 20)
    #expect(await log.startsAfter == 0)
}

private actor IdleListeningLog {
    private(set) var windows = 0
    private(set) var failures = 0

    func record(_ event: WhisperKitRecognitionEvent) {
        if case .voiceWindow = event {
            windows += 1
        }
    }

    func recordFailure() {
        failures += 1
    }
}

@Test(.enabled(if: senseVoiceModelAvailable()))
func elevenSilentMinutesKeepOnlyTheLastFewSeconds() async throws {
    let audioProcessor = VoiceProcessingAudioProcessor(
        engine: VoiceProcessingEngine()
    )
    let recognition = SenseVoiceRecognition(
        modelPath: senseVoiceModelDirectory.path,
        audioProcessor: audioProcessor
    )
    let log = IdleListeningLog()
    await recognition.setEventHandler { event in
        await log.record(event)
        return false
    }
    await recognition.setFailureHandler { _, _ in
        await log.recordFailure()
    }
    let configuration = SidecarConfiguration(
        sessionID: 7,
        speechStartMilliseconds: 200,
        finalSilenceMilliseconds: 600
    )
    try await recognition.prepare(configuration: configuration)
    try await recognition.start(configuration: configuration)

    // Each buffer is four windows, handed on once the last four were
    // processed, so the voice mailbox never overflows into a discontinuity.
    let silence = [Float](repeating: 0, count: 6_400)
    var largestBuffer = 0
    for buffer in 1...1_650 {
        audioProcessor.consumeCaptureEvent(
            .buffer(
                try captureBuffer(silence[...]),
                arrivedAtNanoseconds: DispatchTime.now().uptimeNanoseconds
            )
        )
        let deadline = ContinuousClock.now.advanced(by: .seconds(30))
        while await log.windows < buffer * 4, ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(1))
        }
        largestBuffer = max(
            largestBuffer,
            await recognition.turnAudioProcessor.audioSamples.count
        )
    }

    #expect(await log.windows == 6_600)
    #expect(await log.failures == 0)
    #expect(largestBuffer <= 160_000 + 6_400)
    await recognition.stop()
}

@Test(.enabled(if: senseVoiceModelAvailable()))
func aFinalDecodesOnlyUpToItsSpeechEnd() async throws {
    let audioProcessor = VoiceProcessingAudioProcessor(
        engine: VoiceProcessingEngine()
    )
    let recognition = SenseVoiceRecognition(
        modelPath: senseVoiceModelDirectory.path,
        audioProcessor: audioProcessor
    )
    let configuration = SidecarConfiguration(
        sessionID: 7,
        speechStartMilliseconds: 200,
        finalSilenceMilliseconds: 3_000
    )
    try await recognition.prepare(configuration: configuration)
    try await recognition.start(configuration: configuration)

    // One capture buffer of eight windows, so the turn buffer holds 300 ms
    // past the speech end before the final is even asked for.
    let samples = [Float](repeating: 0.25, count: 6_400)
        + [Float](repeating: 0, count: 6_400)
    audioProcessor.consumeCaptureEvent(
        .buffer(
            try captureBuffer(samples[...]),
            arrivedAtNanoseconds: DispatchTime.now().uptimeNanoseconds
        )
    )
    let deadline = ContinuousClock.now.advanced(by: .seconds(30))
    while await recognition.tracker.finalizedPosition == 0,
        ContinuousClock.now < deadline
    {
        try await Task.sleep(for: .milliseconds(5))
    }

    // Four windows of speech and the one that ended it.
    #expect(await recognition.tracker.finalizedPosition == 8_000)
    #expect(await recognition.turnAudioProcessor.capturePosition == 12_800)
    await recognition.stop()
}
