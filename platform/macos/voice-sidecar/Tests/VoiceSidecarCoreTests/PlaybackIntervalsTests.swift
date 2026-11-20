import Testing
@testable import VoiceSidecarCore

private let margin: UInt64 = 100_000_000

private func s(_ seconds: Double) -> UInt64 {
    UInt64((seconds * 1_000_000_000).rounded())
}

private func capture(
    first: UInt64 = 10_000_000_000,
    last: UInt64 = 12_000_000_000,
    preRoll: Int = 4_800
) -> TurnCapture {
    TurnCapture(
        firstSampleNanoseconds: first,
        lastSampleNanoseconds: last,
        preRollSamples: preRoll,
        nextTurnEarliestNanoseconds: last
    )
}

private func intervals(_ pairs: [(UInt64, UInt64)]) -> PlaybackIntervals {
    var value = PlaybackIntervals()
    for (start, end) in pairs {
        value.open(atNanoseconds: start)
        value.close(atNanoseconds: end)
    }
    return value
}

@Test func playbackThatEndedBeforeTheMarginIsClear() {
    let value = intervals([(s(5), s(9.85))])
    #expect(value.verdict(for: capture(), marginNanoseconds: margin) == .clear)
}

@Test func playbackEndingExactlyTheMarginBeforeTheFirstSampleIsClear() {
    let value = intervals([(s(5), s(9.9))])
    #expect(value.verdict(for: capture(), marginNanoseconds: margin) == .clear)
}

@Test func playbackEndingInThePreRollTrimsIt() {
    let value = intervals([(s(5), s(10.0))])
    #expect(value.verdict(for: capture(), marginNanoseconds: margin) == .trimmed(leadingSamples: 1_600))
}

@Test func playbackEndingTheMarginBeforeSpeechTrimsTheWholePreRoll() {
    let value = intervals([(s(5), s(10.2))])
    #expect(value.verdict(for: capture(), marginNanoseconds: margin) == .trimmed(leadingSamples: 4_800))
}

@Test func playbackReachingSpeechIsFlagged() {
    let value = intervals([(s(5), s(10.2) + 1)])
    #expect(value.verdict(for: capture(), marginNanoseconds: margin) == .flagged)
}

@Test func playbackInAPauseInsideTheTurnIsFlagged() {
    let value = intervals([(s(11), s(11.2))])
    #expect(value.verdict(for: capture(), marginNanoseconds: margin) == .flagged)
}

@Test func anOpenIntervalIsFlagged() {
    var value = PlaybackIntervals()
    value.open(atNanoseconds: s(11.5))
    #expect(value.verdict(for: capture(), marginNanoseconds: margin) == .flagged)
}

@Test func playbackStartingWithinTheMarginAfterTheLastSampleIsFlagged() {
    var value = PlaybackIntervals()
    value.open(atNanoseconds: s(12.05))
    #expect(value.verdict(for: capture(), marginNanoseconds: margin) == .flagged)
}

@Test func playbackStartingTheMarginAfterTheLastSampleIsClear() {
    var value = PlaybackIntervals()
    value.open(atNanoseconds: s(12.1))
    #expect(value.verdict(for: capture(), marginNanoseconds: margin) == .clear)
}

@Test func twoIntervalsInThePreRollTrimToTheLaterOne() {
    let value = intervals([(s(5), s(10.0)), (s(10.05), s(10.15))])
    #expect(value.verdict(for: capture(), marginNanoseconds: margin) == .trimmed(leadingSamples: 4_000))
}

@Test func aTurnThatStartsInAGapAndRunsIntoTheNextIntervalIsFlagged() {
    let value = intervals([(s(5), s(10.0)), (s(10.5), s(11))])
    #expect(value.verdict(for: capture(), marginNanoseconds: margin) == .flagged)
}

@Test func aTurnWithNoPreRollIsFlaggedByAnyTouch() {
    let value = intervals([(s(5), s(9.95))])
    #expect(value.verdict(for: capture(preRoll: 0), marginNanoseconds: margin) == .flagged)
}

@Test func timesNearZeroDoNotTrap() {
    let value = intervals([(0, s(0.01))])
    let turn = capture(first: s(0.05), last: s(1))
    #expect(value.verdict(for: turn, marginNanoseconds: margin) == .trimmed(leadingSamples: 960))
}

@Test func openingWhileOpenAndClosingWhileClosedChangeNothing() {
    var value = PlaybackIntervals()
    value.open(atNanoseconds: 1)
    value.open(atNanoseconds: 2)
    value.close(atNanoseconds: 3)
    value.close(atNanoseconds: 4)
    #expect(value.count == 1)
    #expect(value.latestEnd(atOrBefore: 10) == 3)
}

@Test func theListIsCappedByMergingTheOldest() {
    var value = PlaybackIntervals()
    for i in 0..<40 {
        value.open(atNanoseconds: s(Double(i)))
        value.close(atNanoseconds: s(Double(i)) + s(0.5))
    }
    #expect(value.count == 32)
    let turn = capture(first: s(1.6), last: s(1.9), preRoll: 0)
    #expect(value.verdict(for: turn, marginNanoseconds: margin) == .flagged)
}

@Test func forgettingDropsOnlyIntervalsThatEndedBeforeTheMargin() {
    var value = intervals([(s(1), s(2)), (s(3), s(4))])
    value.open(atNanoseconds: s(5))
    value.forget(endedBefore: s(4.05), marginNanoseconds: margin)
    #expect(value.count == 2)
    #expect(value.latestEnd(atOrBefore: s(10)) == s(4))
}
