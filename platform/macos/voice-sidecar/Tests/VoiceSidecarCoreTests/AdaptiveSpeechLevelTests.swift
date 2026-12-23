import Testing
@testable import VoiceSidecarCore

private let tolerance: Float = 1e-6

private func near(_ actual: Float, _ expected: Float) -> Bool {
    abs(actual - expected) <= tolerance
}

/// Fixed-seed linear congruential generator, uniform in 0.004...0.028, the
/// quiet-room band the speech level was calibrated against.
private struct NoiseLevels {
    private var state: UInt64 = 0x2545_F491_4F6C_DD1D

    mutating func next() -> Float {
        state = state &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
        let unit = Float(state >> 40) / Float(1 << 24)
        return 0.004 + unit * (0.028 - 0.004)
    }
}

private func record(
    _ level: Float,
    times: Int,
    into speech: inout AdaptiveSpeechLevel
) {
    for _ in 0..<times {
        speech.recordClosedTenth(level: level)
    }
}

@Test
func warmUpHoldsTheHighestLevel() {
    var speech = AdaptiveSpeechLevel()
    #expect(near(speech.speechLevel, 0.04))

    record(0, times: 19, into: &speech)
    #expect(near(speech.speechLevel, 0.04))

    speech.recordClosedTenth(level: 0)
    #expect(near(speech.speechLevel, 0.01))
}

@Test
func aSilentFloorGivesTheLowestLevel() {
    var speech = AdaptiveSpeechLevel()
    record(0, times: 20, into: &speech)

    #expect(speech.isSpeech(level: 0.011))
    #expect(!speech.isSpeech(level: 0.01))
}

@Test
func theLevelRisesWithTheFloorAndStopsAtTheHighest() {
    let expectations: [(floor: Float, level: Float)] = [
        (0.001, 0.025), (0.002, 0.04), (0.004, 0.04), (0.5, 0.04),
    ]
    for expectation in expectations {
        var speech = AdaptiveSpeechLevel()
        record(expectation.floor, times: 20, into: &speech)
        #expect(near(speech.speechLevel, expectation.level))
    }
}

@Test
func anOpenMicrophoneKeepsTheEarlierFixedLevel() {
    var speech = AdaptiveSpeechLevel()
    var noise = NoiseLevels()
    for _ in 0..<600 {
        speech.recordClosedTenth(level: noise.next())
        #expect(near(speech.speechLevel, 0.04))
    }

    #expect(speech.isSpeech(level: 0.05))
    #expect(!speech.isSpeech(level: 0.028))
}

@Test
func aGatedMicrophoneIsDetected() {
    var speech = AdaptiveSpeechLevel()
    record(0, times: 30, into: &speech)

    for level: Float in [0.012, 0.02, 0.035, 0.09] {
        #expect(speech.isSpeech(level: level))
    }
}

@Test
func quietSpeechAndEchoHoldTheHighestLevel() {
    var speech = AdaptiveSpeechLevel()
    for index in 0..<1_000 {
        speech.recordClosedTenth(level: index.isMultiple(of: 2) ? 0.03 : 0.2)
        if index >= 19 {
            #expect(near(speech.speechLevel, 0.04))
        }
    }
}

@Test
func silenceThenNoiseReturnsToTheHighestLevelAfter150Tenths() {
    var speech = AdaptiveSpeechLevel()
    record(0, times: 200, into: &speech)

    var noise = NoiseLevels()
    for tenth in 1...150 {
        speech.recordClosedTenth(level: noise.next())
        if tenth == 149 {
            #expect(near(speech.speechLevel, 0.01))
        }
    }
    #expect(near(speech.speechLevel, 0.04))
}

@Test
func onlyTheLast300TenthsCount() {
    var speech = AdaptiveSpeechLevel()
    record(0.005, times: 300, into: &speech)
    #expect(near(speech.speechLevel, 0.04))

    record(0, times: 300, into: &speech)
    #expect(near(speech.speechLevel, 0.01))
}

@Test
func anOddCountTakesTheMiddleTenth() {
    // 21 tenths: the median is the 11th smallest, index 21 / 2 = 10.
    var mostlyZeros = AdaptiveSpeechLevel()
    record(0, times: 11, into: &mostlyZeros)
    record(0.004, times: 10, into: &mostlyZeros)
    #expect(near(mostlyZeros.speechLevel, 0.01))

    var mostlyNoise = AdaptiveSpeechLevel()
    record(0, times: 10, into: &mostlyNoise)
    record(0.004, times: 11, into: &mostlyNoise)
    #expect(near(mostlyNoise.speechLevel, 0.04))
}

@Test
func resetClearsTheHistory() {
    var speech = AdaptiveSpeechLevel()
    record(0, times: 20, into: &speech)
    speech.reset()
    #expect(near(speech.speechLevel, 0.04))

    record(0, times: 19, into: &speech)
    #expect(near(speech.speechLevel, 0.04))
    speech.recordClosedTenth(level: 0)
    #expect(near(speech.speechLevel, 0.01))
}

@Test
func levelsThatAreNotFiniteAreIgnored() {
    var speech = AdaptiveSpeechLevel()
    #expect(!speech.isSpeech(level: .nan))
    #expect(!speech.isSpeech(level: .infinity))

    record(0, times: 19, into: &speech)
    speech.recordClosedTenth(level: .nan)
    speech.recordClosedTenth(level: .infinity)
    speech.recordClosedTenth(level: -1)
    #expect(near(speech.speechLevel, 0.04))

    speech.recordClosedTenth(level: 0)
    #expect(near(speech.speechLevel, 0.01))
}
