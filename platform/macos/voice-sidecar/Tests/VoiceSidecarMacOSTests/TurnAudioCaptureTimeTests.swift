import Testing

@testable import VoiceSidecarCore
@testable import VoiceSidecarMacOS

private func s(_ seconds: Double) -> UInt64 {
    UInt64((seconds * 1_000_000_000).rounded())
}

private func chunk(_ count: Int) -> [Float] {
    [Float](repeating: 0, count: count)
}

@Test
func aSamplesCaptureTimeIsItsBuffersArrivalLessTheSamplesAfterIt() throws {
    let turn = TurnAudioProcessor()
    try turn.startRecordingLive(inputDeviceID: nil, callback: nil)

    turn.append(chunk(1_600), arrivedAtNanoseconds: s(1.0))
    turn.append(chunk(800), arrivedAtNanoseconds: s(1.05))

    #expect(turn.captureNanoseconds(ofPosition: 0) == s(0.9))
    #expect(turn.captureNanoseconds(ofPosition: 1_599) == s(1.0) - 62_500)
    #expect(turn.captureNanoseconds(ofPosition: 1_600) == s(1.0))
    #expect(turn.captureNanoseconds(ofPosition: 2_399) == s(1.05) - 62_500)
    #expect(turn.captureNanoseconds(ofPosition: 2_400) == nil)
}

@Test
func capturePositionsOlderThanThePreRollAreForgotten() {
    let turn = TurnAudioProcessor()

    for index in 0..<10 {
        turn.append(
            chunk(1_600),
            arrivedAtNanoseconds: s(1.0 + Double(index) * 0.1)
        )
    }

    #expect(turn.captureNanoseconds(ofPosition: 11_199) == nil)
    // The eighth chunk ends at 12,800 and arrived at 1.7 s.
    #expect(turn.captureNanoseconds(ofPosition: 11_200) == s(1.6))
}

@Test
func captureTimesSurviveAPurge() throws {
    let turn = TurnAudioProcessor()
    try turn.startRecordingLive(inputDeviceID: nil, callback: nil)

    for index in 0..<5 {
        turn.append(
            chunk(1_600),
            arrivedAtNanoseconds: s(1.0 + Double(index) * 0.1)
        )
    }
    turn.purgeAudioSamples(keepingLast: 1_600)

    #expect(turn.captureNanoseconds(ofPosition: 3_199) == nil)
    #expect(turn.captureNanoseconds(ofPosition: 3_200) != nil)
}

@Test
func captureTimesCoverTransitionSamples() throws {
    let turn = TurnAudioProcessor()

    turn.append(chunk(4_800), arrivedAtNanoseconds: s(1.0))
    turn.beginTransition()
    turn.append(chunk(3_200), arrivedAtNanoseconds: s(1.2))
    // The transition reaches back past the pre-roll to position 0.
    #expect(turn.captureNanoseconds(ofPosition: 0) == s(0.7))
    try turn.startRecordingLive(inputDeviceID: nil, callback: nil)

    let firstHeld = turn.capturePosition - UInt64(turn.audioSamples.count)
    #expect(turn.captureNanoseconds(ofPosition: firstHeld) != nil)
}

@Test
func captureTimesStayRightAfterTheProcessorIsReset() throws {
    let turn = TurnAudioProcessor()

    turn.append(chunk(1_600), arrivedAtNanoseconds: s(1.0))
    turn.reset()
    try turn.startRecordingLive(inputDeviceID: nil, callback: nil)
    turn.append(chunk(1_600), arrivedAtNanoseconds: s(50.0))

    #expect(turn.captureNanoseconds(ofPosition: 0) == s(49.9))
}
