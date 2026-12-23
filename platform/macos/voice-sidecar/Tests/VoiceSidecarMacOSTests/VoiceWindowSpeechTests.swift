import Foundation
import Testing
@preconcurrency import WhisperKit

@testable import VoiceSidecarMacOS

/// A 100 ms window of 1,600 samples from a fixed-seed generator, scaled so
/// its RMS is `rms`.
private func window(rms: Float, seed: UInt64) -> [Float] {
    var state = seed &+ 0x9E37_79B9_7F4A_7C15
    var samples = [Float](repeating: 0, count: 1_600)
    for index in samples.indices {
        state = state &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
        samples[index] = Float(Double(state >> 11) / Double(1 << 53)) * 2 - 1
    }
    let current = (samples.reduce(0.0) { $0 + Double($1) * Double($1) }
        / Double(samples.count)).squareRoot()
    let scale = Float(Double(rms) / current)
    return samples.map { $0 * scale }
}

private let zeros = [Float](repeating: 0, count: 1_600)

@Test
func aNewDetectorFlagsExactlyWhatTheFixedDetectorFlags() {
    let fixed = EnergyVAD(
        sampleRate: 16_000,
        frameLength: 0.1,
        energyThreshold: 0.04
    )
    var levels: [Float] = (0..<190).map { Float($0) * 0.2 / 189 }
    levels += [0.0399, 0.03999, 0.039999, 0.04, 0.040001, 0.04001, 0.0401, 0, 0.2, 0.04]
    #expect(levels.count == 200)
    var flagged = 0
    for (index, rms) in levels.enumerated() {
        let samples = window(rms: rms, seed: UInt64(index))
        var speech = VoiceWindowSpeech()
        let decided = speech.decide(samples).isSpeech
        #expect(decided == (fixed.voiceActivity(in: samples).last == true))
        if decided { flagged += 1 }
    }
    // Both sides of 0.04 are exercised.
    #expect(flagged > 0 && flagged < levels.count)
}

/// 20 windows of zeros, each followed by the gate's observation.
private func silentMicrophone(segmentOpen: Bool) -> VoiceWindowSpeech {
    var speech = VoiceWindowSpeech()
    for _ in 0..<20 {
        _ = speech.decide(zeros)
        speech.gateObserved(segmentOpen: segmentOpen)
    }
    return speech
}

@Test
func aSilentMicrophoneLowersTheLevelInUse() {
    var speech = silentMicrophone(segmentOpen: false)
    let decision = speech.decide(window(rms: 0.02, seed: 7))
    #expect(decision.speechLevel == 0.01)
    #expect(decision.isSpeech == true)
}

@Test
func tenthsInsideAnOpenSegmentAreNotRecorded() {
    var speech = silentMicrophone(segmentOpen: true)
    #expect(speech.decide(zeros).speechLevel == 0.04)
}

@Test
func anEmptyWindowIsNotSpeechAndIsNotRecorded() {
    var speech = VoiceWindowSpeech()
    let decision = speech.decide([])
    #expect(decision.level == 0)
    #expect(decision.isSpeech == false)
    speech.gateObserved(segmentOpen: false)
    for _ in 1..<20 {
        _ = speech.decide([])
        speech.gateObserved(segmentOpen: false)
    }
    #expect(speech.decide(zeros).speechLevel == 0.04)
}

@Test
func aWindowWithSamplesThatAreNotFiniteIsNotSpeechAndIsNotRecorded() {
    var samples = window(rms: 0.1, seed: 3)
    samples[800] = .nan
    var speech = VoiceWindowSpeech()
    for _ in 0..<20 {
        #expect(speech.decide(samples).isSpeech == false)
        speech.gateObserved(segmentOpen: false)
    }
    #expect(speech.decide(zeros).speechLevel == 0.04)
}

@Test
func resetReturnsToTheHighestLevel() {
    var speech = silentMicrophone(segmentOpen: false)
    speech.reset()
    #expect(speech.decide(zeros).speechLevel == 0.04)
}

@Test
func theDiagnosticLineIsNumbersAndFlagsOnly() {
    let line = VoiceWindowDiagnostic.line(
        atMilliseconds: 1200,
        decision: .init(level: 0.01234, speechLevel: 0.01, isSpeech: true),
        transition: .started
    )
    #expect(line == "win,1200,0.0123,0.0100,true,started")
}

@Test
func theDiagnosticWritesOnlyToAFileThatExists() throws {
    let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent(UUID().uuidString, isDirectory: true)
    try FileManager.default.createDirectory(
        at: directory,
        withIntermediateDirectories: true
    )
    defer { try? FileManager.default.removeItem(at: directory) }
    let path = directory.appendingPathComponent("diag.csv").path

    VoiceWindowDiagnostic.append("a", toFileAt: path)
    #expect(!FileManager.default.fileExists(atPath: path))

    #expect(FileManager.default.createFile(atPath: path, contents: Data()))
    VoiceWindowDiagnostic.append("a", toFileAt: path)
    VoiceWindowDiagnostic.append("a", toFileAt: path)
    #expect(try String(contentsOfFile: path, encoding: .utf8) == "a\na\n")
}

/// A `VoiceWindowSpeech` and a speech gate run together in the order the
/// backends use: decide, the gate observes, then `gateObserved`.
private struct GatedSpeech {
    var speech = VoiceWindowSpeech()
    var gate = RecognitionSpeechGate(thresholdMilliseconds: 300)

    mutating func feed(
        _ samples: [Float]
    ) -> (decision: VoiceWindowSpeech.Decision, transition: RecognitionSpeechTransition) {
        let decision = speech.decide(samples)
        let transition = gate.observe(isSpeech: decision.isSpeech)
        speech.gateObserved(segmentOpen: gate.isSpeaking)
        return (decision, transition)
    }

    mutating func feedZeros(_ count: Int) {
        for _ in 0..<count {
            _ = feed(zeros)
        }
    }
}

/// Fixed-seed levels, uniform in 0.004...0.028, the quiet-room band.
private struct NoiseLevels {
    private var state: UInt64 = 0x2545_F491_4F6C_DD1D

    mutating func next() -> Float {
        state = state &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
        let unit = Float(state >> 40) / Float(1 << 24)
        return 0.004 + unit * (0.028 - 0.004)
    }
}

@Test
func steadySoundOnASilentFloorEndsItsOwnSegment() {
    var gated = GatedSpeech()
    gated.feedZeros(200)

    let steady = window(rms: 0.015, seed: 11)
    var startedAt: Int?
    var endedAt: Int?
    var windows = 0
    while endedAt == nil, windows < 1_000 {
        windows += 1
        switch gated.feed(steady).transition {
        case .started: startedAt = windows
        case .ended: endedAt = windows
        default: break
        }
    }
    // At 300 ms the gate starts on the 3rd window; the 2 before it are
    // closed tenths and are recorded. Windows 3 to 52 are the first 50 of the
    // open segment and are not. From window 53 each is recorded: 98 of them
    // fill the history to 300 (200 zeros, 100 at 0.015), and each of the
    // next 50 evicts a zero, so after window 200 the median (index 150) is
    // 0.015, the level is 0.04, and window 201 is not speech and ends it.
    #expect(startedAt == 3)
    #expect(endedAt == 201)

    for _ in 0..<100 {
        let decision = gated.feed(steady).decision
        #expect(decision.speechLevel == 0.04)
        #expect(decision.isSpeech == false)
    }
}

@Test
func noiseAfterSilenceReturnsToTheHighestLevel() {
    var gated = GatedSpeech()
    gated.feedZeros(200)

    var noise = NoiseLevels()
    var seed: UInt64 = 1_000
    func nextWindow() -> [Float] {
        seed += 1
        return window(rms: noise.next(), seed: seed)
    }
    var windowsUntilHighest = 0
    while windowsUntilHighest < 1_000 {
        windowsUntilHighest += 1
        if gated.feed(nextWindow()).decision.speechLevel == 0.04 {
            break
        }
    }
    // The type alone gets there on the 150th tenth of noise. With the gate,
    // noise above 0.01 opens short segments whose tenths are not recorded,
    // so the history fills more slowly; this seed takes 288 windows.
    #expect(windowsUntilHighest == 288)

    for _ in 0..<300 {
        #expect(gated.feed(nextWindow()).decision.speechLevel == 0.04)
    }
}

@Test
func anUnbrokenSentenceDoesNotRaiseTheLevel() {
    // The sentence records 70 windows: the 2 before the gate starts and the
    // 68 after its 50th open window. The median stays 0 only while zeros
    // outnumber them, so the history needs more than 70 zeros before it;
    // after only 30, window 81 would be decided at 0.04 and end the segment.
    var gated = GatedSpeech()
    gated.feedZeros(200)

    let sentence = window(rms: 0.02, seed: 13)
    var transitions: [RecognitionSpeechTransition] = []
    for _ in 0..<120 {
        transitions.append(gated.feed(sentence).transition)
    }
    #expect(transitions.filter { $0 == .started }.count == 1)
    #expect(!transitions.contains(.ended))
    #expect(gated.feed(zeros).transition == .ended)
    gated.feedZeros(9)

    #expect(gated.feed(zeros).decision.speechLevel == 0.01)
    #expect(gated.feed(sentence).decision.isSpeech)
}

@Test
func earlyInASessionALongUnbrokenSentenceRaisesTheLevel() {
    // After 30 zeros the level is 0.01. Windows 1 and 2 at 0.02 come before
    // the gate starts and are recorded; windows 3 to 52 are the first 50 of
    // the open segment and are not; from window 53 each is recorded. After
    // window 52 + r the history holds 30 zeros and 2 + r values of 0.02, and
    // its median (index (32 + r) / 2) first reaches 0.02 at r = 28, after
    // window 80. So window 80 is still decided at 0.01, and window 81 is the
    // first decided at 0.04: it is not speech and ends the segment.
    var gated = GatedSpeech()
    gated.feedZeros(30)

    let sentence = window(rms: 0.02, seed: 13)
    var firstHighest: Int?
    var startedAt: Int?
    var endedAt: Int?
    for index in 1...120 {
        let (decision, transition) = gated.feed(sentence)
        if firstHighest == nil, decision.speechLevel == 0.04 {
            firstHighest = index
        }
        if index == 80 {
            #expect(decision.speechLevel == 0.01)
        }
        if transition == .started, startedAt == nil { startedAt = index }
        if transition == .ended, endedAt == nil { endedAt = index }
    }
    #expect(startedAt == 3)
    #expect(firstHighest == 81)
    #expect(endedAt == 81)
}
