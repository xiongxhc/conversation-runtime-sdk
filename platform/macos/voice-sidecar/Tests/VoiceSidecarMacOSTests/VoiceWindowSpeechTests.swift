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
func resetReturnsToTodaysLevel() {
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
