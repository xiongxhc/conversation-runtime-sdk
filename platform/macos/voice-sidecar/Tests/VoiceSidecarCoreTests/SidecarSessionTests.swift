import Foundation
import Testing
@testable import VoiceSidecarCore

@Test
func startSessionSnapshotsThresholdsAndEmitsReady() async throws {
    let audio = RecordingAudioService()
    let recognition = RecordingRecognitionService()
    let playback = RecordingPlaybackService()
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: audio,
        recognitionService: recognition,
        playbackService: playback,
        eventSink: events
    )

    try await session.handleControl(
        ChildFrame(
            control: .startSession(
                sessionID: 7,
                speechStartMilliseconds: 200,
                finalSilenceMilliseconds: 600
            )
        )
    )

    #expect(await audio.configurations.isEmpty)
    #expect(await recognition.configurations.isEmpty)
    #expect(
        await events.frames
            == [ChildFrame(control: .ready(sessionID: 7))]
    )
}

@Test
func injectedServicesStartOnlyAfterStartCapture() async throws {
    let callLog = CallLog()
    let audio = RecordingAudioService(callLog: callLog)
    let recognition = RecordingRecognitionService(callLog: callLog)
    let session = SidecarSession(
        audioService: audio,
        recognitionService: recognition,
        playbackService: RecordingPlaybackService(),
        eventSink: RecordingEventSink()
    )

    try await startSession(session)
    #expect(await audio.configurations.isEmpty)
    #expect(await recognition.preparedConfigurations.isEmpty)
    #expect(await recognition.configurations.isEmpty)
    await callLog.clear()

    try await session.handleControl(
        ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
    )

    let expected = SidecarConfiguration(
        sessionID: 7,
        speechStartMilliseconds: 200,
        finalSilenceMilliseconds: 600
    )
    #expect(await audio.configurations == [expected])
    #expect(await recognition.preparedConfigurations == [expected])
    #expect(await recognition.configurations == [expected])
    #expect(
        await callLog.entries
            == [
                "recognition.prepare",
                "audio.start",
                "recognition.start",
            ]
    )
}

@Test
func startCapturePublishesActiveAudioDeviceLabels() async throws {
    let devices = AudioDeviceStatus(
        inputLabel: "MacBook Pro Microphone",
        outputLabel: "Chris 的 AirPods"
    )
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingDeviceAudioService(status: devices),
        recognitionService: RecordingRecognitionService(),
        playbackService: RecordingPlaybackService(),
        eventSink: events
    )
    try await startSession(session)

    try await session.handleControl(
        ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
    )

    #expect(
        await events.frames.suffix(2)
            == [
                ChildFrame(
                    control: .audioDeviceStatus(
                        sessionID: 7,
                        inputLabel: devices.inputLabel,
                        outputLabel: devices.outputLabel
                    )
                ),
                ChildFrame(
                    control: .captureStarted(
                        sessionID: 7,
                        operationID: 1
                    )
                ),
            ]
    )
}

@Test
func startCaptureSucceedsWhenTheDeviceLabelLookupFails() async throws {
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingDeviceAudioService(status: nil),
        recognitionService: RecordingRecognitionService(),
        playbackService: RecordingPlaybackService(),
        eventSink: events
    )
    try await startSession(session)

    try await session.handleControl(
        ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
    )

    #expect(
        await events.frames
            == [
                ChildFrame(control: .ready(sessionID: 7)),
                ChildFrame(control: .captureStarted(sessionID: 7, operationID: 1)),
            ]
    )
}

@Test
func startCaptureSkipsBlankDeviceLabels() async throws {
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingDeviceAudioService(
            status: AudioDeviceStatus(inputLabel: "  ", outputLabel: "Speakers")
        ),
        recognitionService: RecordingRecognitionService(),
        playbackService: RecordingPlaybackService(),
        eventSink: events
    )
    try await startSession(session)

    try await session.handleControl(
        ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
    )

    #expect(
        await events.frames
            == [
                ChildFrame(control: .ready(sessionID: 7)),
                ChildFrame(control: .captureStarted(sessionID: 7, operationID: 1)),
            ]
    )
}

@Test
func resumeCaptureRepublishesActiveAudioDeviceLabels() async throws {
    let devices = AudioDeviceStatus(
        inputLabel: "MacBook Pro Microphone",
        outputLabel: "Chris 的 AirPods"
    )
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingDeviceAudioService(status: devices),
        recognitionService: RecordingRecognitionService(),
        playbackService: RecordingPlaybackService(),
        eventSink: events
    )
    try await startSession(session)
    try await session.handleControl(
        ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
    )
    try await session.handleControl(
        ChildFrame(control: .pauseCapture(sessionID: 7, operationID: 2))
    )

    try await session.handleControl(
        ChildFrame(control: .resumeCapture(sessionID: 7, operationID: 3))
    )

    #expect(
        await events.frames.suffix(2)
            == [
                ChildFrame(
                    control: .audioDeviceStatus(
                        sessionID: 7,
                        inputLabel: devices.inputLabel,
                        outputLabel: devices.outputLabel
                    )
                ),
                ChildFrame(control: .captureResumed(sessionID: 7, operationID: 3)),
            ]
    )
}

@Test
func pauseStopsCaptureBeforeAcknowledgementAndResumeRestartsIt() async throws {
    let callLog = CallLog()
    let audio = RecordingAudioService(callLog: callLog)
    let recognition = RecordingRecognitionService(callLog: callLog)
    let events = RecordingEventSink(callLog: callLog)
    let session = SidecarSession(
        audioService: audio,
        recognitionService: recognition,
        playbackService: RecordingPlaybackService(),
        eventSink: events
    )
    try await startSession(session)
    try await session.handleControl(
        ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
    )
    await callLog.clear()

    try await session.handleControl(
        ChildFrame(control: .pauseCapture(sessionID: 7, operationID: 2))
    )
    #expect(await audio.pauseCaptureCount == 1)
    #expect(
        await callLog.entries
            == ["recognition.stop", "audio.pause", "event.capturePaused"]
    )

    await callLog.clear()
    try await session.handleControl(
        ChildFrame(control: .resumeCapture(sessionID: 7, operationID: 3))
    )
    #expect(await audio.resumeCaptureCount == 1)
    #expect(await recognition.preparedConfigurations.count == 2)
    #expect(
        await callLog.entries
            == [
                "recognition.prepare",
                "audio.resume",
                "recognition.start",
                "event.captureResumed",
            ]
    )
    #expect(
        await events.frames.suffix(3)
            == [
                ChildFrame(control: .captureStarted(sessionID: 7, operationID: 1)),
                ChildFrame(control: .capturePaused(sessionID: 7, operationID: 2)),
                ChildFrame(control: .captureResumed(sessionID: 7, operationID: 3)),
            ]
    )
}

@Test
func invalidThresholdsEmitTypedContentFreeFailure() async {
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: RecordingPlaybackService(),
        eventSink: events
    )

    do {
        try await session.handleControl(
            ChildFrame(
                control: .startSession(
                    sessionID: 7,
                    speechStartMilliseconds: 99,
                    finalSilenceMilliseconds: 600
                )
            )
        )
        Issue.record("expected invalid speech threshold")
    } catch let error as SidecarSessionError {
        #expect(error == .invalidSpeechStartThreshold)
    } catch {
        Issue.record("unexpected error \(error)")
    }

    #expect(
        await events.frames
            == [
                ChildFrame(
                    control: .failure(
                        sessionID: 7,
                        stage: .voiceSidecar,
                        code: .invalidState
                    )
                )
            ]
    )
}

@Test
func acceptedPCMUsesExactIdentityAndSession() async throws {
    let playback = RecordingPlaybackService()
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)
    let frame = try pcmFrame(generationID: 3, utteranceID: 4, sequence: 0)

    try await session.handleMedia(ChildFrame(audioSessionID: 7, frame: frame))

    #expect(await playback.frames == [frame])
    #expect(
        await events.frames.last
            == ChildFrame(
                control: .playbackAccepted(
                    sessionID: 7,
                    turnID: 3,
                    generationID: 3,
                    utteranceID: 4,
                    sequence: 0
                )
            )
    )
}

@Test
func flushedRenderedCallbackIsTheOnlyIgnoredOutputCallback() async throws {
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: RecordingPlaybackService(),
        eventSink: events
    )
    try await startAndCapture(session)
    let frame = try pcmFrame(generationID: 5)
    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: frame)
    )
    try await session.handleControl(
        ChildFrame(
            control: .flushGeneration(
                sessionID: 7,
                generationID: 5,
                operationID: 9
            )
        )
    )
    let framesBeforeLateCallback = await events.frames

    try await session.playbackRendered(frame.identity)

    #expect(await events.frames == framesBeforeLateCallback)
}

@Test
func outOfOrderRenderedAcknowledgementResolvesTheOrderedPrefix() async throws {
    let audio = RecordingAudioService()
    let recognition = RecordingRecognitionService()
    let playback = RecordingPlaybackService()
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: audio,
        recognitionService: recognition,
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)
    let first = try pcmFrame(generationID: 5, sequence: 0)
    let second = try pcmFrame(generationID: 5, sequence: 1)
    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: first)
    )
    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: second)
    )

    // Rendered acknowledgements cross several actors between the playback
    // engine and this session, so a later frame's acknowledgement can land
    // first. Playback renders strictly in order, so it proves the earlier
    // frame also finished.
    try await session.playbackRendered(second.identity)
    // The earlier frame's own acknowledgement is a duplicate by now.
    try await session.playbackRendered(first.identity)

    #expect(await audio.stopCount == 0)
    #expect(
        await events.frames.suffix(2)
            == [
                ChildFrame(
                    control: .playbackRendered(
                        sessionID: 7,
                        turnID: 5,
                        generationID: 5,
                        utteranceID: 1,
                        sequence: 0
                    )
                ),
                ChildFrame(
                    control: .playbackRendered(
                        sessionID: 7,
                        turnID: 5,
                        generationID: 5,
                        utteranceID: 1,
                        sequence: 1
                    )
                ),
            ]
    )
}

@Test
func suspendedEnqueueCannotResurrectFlushedGenerationOrEmitLateAccepted() async throws {
    let playback = ControllablePlaybackService()
    await playback.setSuspendEnqueue(true)
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)
    let frame = try pcmFrame(generationID: 3)

    let enqueue = Task {
        try await session.handleMedia(
            ChildFrame(audioSessionID: 7, frame: frame)
        )
    }
    await playback.waitUntilEnqueueStarted()

    try await session.handleControl(
        ChildFrame(
            control: .flushGeneration(
                sessionID: 7,
                generationID: 3,
                operationID: 9
            )
        )
    )
    await playback.releaseEnqueues()
    try await enqueue.value

    #expect(
        await events.frames
            == [
                ChildFrame(control: .ready(sessionID: 7)),
                ChildFrame(control: .captureStarted(sessionID: 7, operationID: 1)),
                ChildFrame(
                    control: .playbackFlushed(
                        sessionID: 7,
                        generationID: 3,
                        operationID: 9
                    )
                ),
            ]
    )

    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: frame)
    )
    #expect(
        await events.frames
            == [
                ChildFrame(control: .ready(sessionID: 7)),
                ChildFrame(control: .captureStarted(sessionID: 7, operationID: 1)),
                ChildFrame(
                    control: .playbackFlushed(
                        sessionID: 7,
                        generationID: 3,
                        operationID: 9
                    )
                ),
            ]
    )
}

@Test
func frameArrivingAfterItsGenerationWasFlushedIsDroppedWithoutFailure() async throws {
    let playback = ControllablePlaybackService()
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)
    try await session.handleControl(
        ChildFrame(
            control: .flushGeneration(
                sessionID: 7,
                generationID: 3,
                operationID: 9
            )
        )
    )

    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: pcmFrame(generationID: 3))
    )

    #expect(await playback.frames.isEmpty)
    #expect(
        await events.frames
            == [
                ChildFrame(control: .ready(sessionID: 7)),
                ChildFrame(control: .captureStarted(sessionID: 7, operationID: 1)),
                ChildFrame(
                    control: .playbackFlushed(
                        sessionID: 7,
                        generationID: 3,
                        operationID: 9
                    )
                ),
            ]
    )
}

@Test
func mediaFrameArrivingDuringSuspendedFlushIsDroppedWithoutFailure() async throws {
    let playback = ControllablePlaybackService()
    await playback.setSuspendFlush(true)
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)
    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: pcmFrame(generationID: 3))
    )

    let flush = Task {
        try await session.handleControl(
            ChildFrame(
                control: .flushGeneration(
                    sessionID: 7,
                    generationID: 3,
                    operationID: 2
                )
            )
        )
    }
    await playback.waitUntilFlushStarted()

    // The media channel is independent of the control channel, so a frame
    // of the generation being flushed can land while the flush is still
    // awaiting the playback service.
    try await session.handleMedia(
        ChildFrame(
            audioSessionID: 7,
            frame: pcmFrame(generationID: 3, sequence: 1)
        )
    )

    await playback.releaseFlushes()
    try await flush.value

    #expect(await playback.frames.count == 1)
    #expect(
        await events.frames.last
            == ChildFrame(
                control: .playbackFlushed(
                    sessionID: 7,
                    generationID: 3,
                    operationID: 2
                )
            )
    )
}

@Test
func newerGenerationFrameArrivingDuringSuspendedFlushIsEnqueuedAfterward() async throws {
    let playback = ControllablePlaybackService()
    await playback.setSuspendFlush(true)
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)
    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: pcmFrame(generationID: 3))
    )

    let flush = Task {
        try await session.handleControl(
            ChildFrame(
                control: .flushGeneration(
                    sessionID: 7,
                    generationID: 3,
                    operationID: 2
                )
            )
        )
    }
    await playback.waitUntilFlushStarted()

    // The next turn's audio can start streaming before the previous
    // generation's flush acknowledgement completes; the frame belongs to
    // a live generation and must survive the transient flush phase.
    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: pcmFrame(generationID: 4))
    )

    await playback.releaseFlushes()
    try await flush.value

    #expect(await playback.frames.map(\.generationID) == [3, 4])
    #expect(
        await events.frames.suffix(2)
            == [
                ChildFrame(
                    control: .playbackFlushed(
                        sessionID: 7,
                        generationID: 3,
                        operationID: 2
                    )
                ),
                ChildFrame(
                    control: .playbackAccepted(
                        sessionID: 7,
                        turnID: 4,
                        generationID: 4,
                        utteranceID: 1,
                        sequence: 0
                    )
                ),
            ]
    )
}

@Test
func staleParentFlushAfterLocalBargeInIsAcknowledgedWithoutFailure() async throws {
    let playback = RecordingPlaybackService()
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)
    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: pcmFrame(generationID: 5))
    )
    _ = try await session.observeBargeIn(
        isSpeech: true,
        frameMilliseconds: 100,
        atMilliseconds: 10
    )
    #expect(
        try await session.observeBargeIn(
            isSpeech: true,
            frameMilliseconds: 100,
            atMilliseconds: 110
        ) == true
    )
    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: pcmFrame(generationID: 6))
    )

    try await session.handleControl(
        ChildFrame(
            control: .flushGeneration(
                sessionID: 7,
                generationID: 5,
                operationID: 11
            )
        )
    )

    #expect(await playback.flushedGenerations == [5])
    #expect(
        await events.frames.last
            == ChildFrame(
                control: .playbackFlushed(
                    sessionID: 7,
                    generationID: 5,
                    operationID: 11
                )
            )
    )
}

@Test
func mismatchedSessionFailsWithoutCallingPlayback() async throws {
    let playback = RecordingPlaybackService()
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)

    do {
        try await session.handleMedia(
            ChildFrame(audioSessionID: 8, frame: pcmFrame())
        )
        Issue.record("expected session mismatch")
    } catch let error as SidecarSessionError {
        #expect(error == .sessionMismatch)
    }

    #expect(await playback.frames.isEmpty)
    #expect(
        await events.frames.last
            == ChildFrame(
                control: .failure(
                    sessionID: 7,
                    stage: .voiceSidecar,
                    code: .invalidState
                )
            )
    )
}

@Test
func localFlushPrecedesBargeInActivity() async throws {
    let callLog = CallLog()
    let playback = RecordingPlaybackService(callLog: callLog)
    let events = RecordingEventSink(callLog: callLog)
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)
    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: pcmFrame(generationID: 5))
    )
    await callLog.clear()

    #expect(
        try await session.observeBargeIn(
            isSpeech: true,
            frameMilliseconds: 100,
            atMilliseconds: 10
        ) == false
    )
    #expect(
        try await session.observeBargeIn(
            isSpeech: true,
            frameMilliseconds: 100,
            atMilliseconds: 110
        ) == true
    )

    #expect(
        await callLog.entries
            == ["playback.flush.5", "event.voiceActivity"]
    )
}

@Test(arguments: [
    (UInt64(100), 1),
    (UInt64(200), 2),
    (UInt64(1_000), 10),
])
func bargeInHonorsConfiguredSpeechStartThreshold(
    speechStartMilliseconds: UInt64,
    requiredWindows: Int
) async throws {
    let playback = RecordingPlaybackService()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: RecordingEventSink()
    )
    try await startAndCapture(
        session,
        speechStartMilliseconds: speechStartMilliseconds
    )
    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: pcmFrame(generationID: 5))
    )

    for index in 1..<requiredWindows {
        #expect(
            try await session.observeBargeIn(
                isSpeech: true,
                frameMilliseconds: 100,
                atMilliseconds: UInt64(index * 100)
            ) == false
        )
        #expect(await playback.flushedGenerations.isEmpty)
    }
    #expect(
        try await session.observeBargeIn(
            isSpeech: true,
            frameMilliseconds: 100,
            atMilliseconds: UInt64(requiredWindows * 100)
        ) == true
    )
    #expect(await playback.flushedGenerations == [5])
}

@Test
func playbackInactiveSpeechCannotTriggerLocalFlush() async throws {
    let playback = RecordingPlaybackService()
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)

    #expect(
        try await session.observeBargeIn(
            isSpeech: true,
            frameMilliseconds: 100,
            atMilliseconds: 10
        ) == false
    )
    #expect(
        try await session.observeBargeIn(
            isSpeech: true,
            frameMilliseconds: 100,
            atMilliseconds: 110
        ) == false
    )

    #expect(await playback.flushedGenerations.isEmpty)
    #expect(await events.frames.count == 2)
}

@Test
func parentFlushCompletesLocallyBeforeAcknowledgement() async throws {
    let callLog = CallLog()
    let playback = RecordingPlaybackService(callLog: callLog)
    let events = RecordingEventSink(callLog: callLog)
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)
    await callLog.clear()

    try await session.handleControl(
        ChildFrame(
            control: .flushGeneration(
                sessionID: 7,
                generationID: 9,
                operationID: 11
            )
        )
    )

    #expect(
        await callLog.entries
            == ["playback.flush.9", "event.playbackFlushed"]
    )
}

@Test
func controlArrivingDuringSuspendedFlushWaitsForTheFlushToSettle() async throws {
    let playback = ControllablePlaybackService()
    await playback.setSuspendFlush(true)
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)

    let firstFlush = Task {
        try await session.handleControl(
            ChildFrame(
                control: .flushGeneration(
                    sessionID: 7,
                    generationID: 3,
                    operationID: 1
                )
            )
        )
    }
    await playback.waitUntilFlushStarted()

    // A runtime interrupt flush regularly races a local barge-in flush, so
    // a control landing mid-flush is normal operation, not a violation. It
    // must wait for the flush to settle instead of failing the session.
    let secondDone = CompletionFlag()
    let secondFlush = Task { () -> SidecarSessionError? in
        do {
            try await session.handleControl(
                ChildFrame(
                    control: .flushGeneration(
                        sessionID: 7,
                        generationID: 4,
                        operationID: 2
                    )
                )
            )
            await secondDone.complete()
            return nil
        } catch let error as SidecarSessionError {
            await secondDone.complete()
            return error
        } catch {
            await secondDone.complete()
            Issue.record("unexpected error \(error)")
            return nil
        }
    }

    // Give the racing control ample scheduler turns to enter handleControl
    // while the first flush still holds the transient phase.
    for _ in 0..<100 {
        await Task.yield()
    }
    await playback.releaseFlushes()
    try await firstFlush.value

    #expect(await secondFlush.value == nil)
    #expect(await secondDone.isComplete)
    #expect(
        await waitUntil {
            await playback.flushedGenerations == [3, 4]
        }
    )
    #expect(
        await events.frames.suffix(2)
            == [
                ChildFrame(
                    control: .playbackFlushed(
                        sessionID: 7,
                        generationID: 3,
                        operationID: 1
                    )
                ),
                ChildFrame(
                    control: .playbackFlushed(
                        sessionID: 7,
                        generationID: 4,
                        operationID: 2
                    )
                ),
            ]
    )

    try await session.handleControl(
        ChildFrame(control: .shutdown(sessionID: 7))
    )
    #expect(await playback.stopCount == 1)
    #expect(await events.frames.last == ChildFrame(control: .shutdownComplete(sessionID: 7)))
}

@Test
func startAndShutdownCannotInterleaveDuplicateLifecycle() async throws {
    let audio = SuspendingAudioService()
    let recognition = RecordingRecognitionService()
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: audio,
        recognitionService: recognition,
        playbackService: RecordingPlaybackService(),
        eventSink: events
    )
    try await startSession(session)

    let firstStart = Task {
        try await session.handleControl(
            ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
        )
    }
    await audio.waitUntilStarted()

    let duplicateDone = CompletionFlag()
    let duplicateStart = Task { () -> SidecarSessionError? in
        do {
            try await session.handleControl(
                ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
            )
            await duplicateDone.complete()
            return nil
        } catch let error as SidecarSessionError {
            await duplicateDone.complete()
            return error
        } catch {
            await duplicateDone.complete()
            Issue.record("unexpected error \(error)")
            return nil
        }
    }
    let shutdownDone = CompletionFlag()
    let concurrentShutdown = Task { () -> SidecarSessionError? in
        do {
            try await session.handleControl(
                ChildFrame(control: .shutdown(sessionID: 7))
            )
            await shutdownDone.complete()
            return nil
        } catch let error as SidecarSessionError {
            await shutdownDone.complete()
            return error
        } catch {
            await shutdownDone.complete()
            Issue.record("unexpected error \(error)")
            return nil
        }
    }

    #expect(
        await waitUntil {
            let shutdownComplete = await shutdownDone.isComplete
            let startCount = await audio.startCount
            return shutdownComplete || startCount == 2
        }
    )
    await audio.releaseStarts()
    try await firstStart.value

    #expect(await duplicateStart.value == .invalidState)
    #expect(await concurrentShutdown.value == .invalidState)
    #expect(await duplicateDone.isComplete)
    #expect(await audio.startCount == 1)
    #expect(await recognition.configurations.count == 1)
    #expect(
        await events.frames
            == [
                ChildFrame(control: .ready(sessionID: 7)),
                ChildFrame(control: .captureStarted(sessionID: 7, operationID: 1)),
            ]
    )

    try await session.handleControl(
        ChildFrame(control: .shutdown(sessionID: 7))
    )
    #expect(await audio.stopCount == 1)
    #expect(await recognition.stopCount == 1)
    #expect(await session.isTerminated)
}

@Test
func hypothesesAreForwardedWithoutConversationalFinalization() async throws {
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: RecordingPlaybackService(),
        eventSink: events
    )
    try await startAndCapture(session)
    let hypothesis = RecognitionHypothesis(segmentID: 3, text: "hello", engineFinal: true)

    try await session.publishRecognitionHypothesis(hypothesis)

    #expect(
        await events.frames.last
            == ChildFrame(
                control: .transcriptHypothesis(
                    sessionID: 7,
                    hypothesis: hypothesis
                )
            )
    )
}

@Test
func playbackFailureEmitsClosedTypedFailure() async throws {
    let audio = RecordingAudioService()
    let recognition = RecordingRecognitionService()
    let playback = RecordingPlaybackService()
    await playback.setEnqueueFailure(
        SidecarServiceFailure(stage: .audioOutput, code: .playbackFailed)
    )
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: audio,
        recognitionService: recognition,
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)

    do {
        try await session.handleMedia(
            ChildFrame(audioSessionID: 7, frame: pcmFrame())
        )
        Issue.record("expected playback failure")
    } catch let error as SidecarServiceFailure {
        #expect(error == SidecarServiceFailure(stage: .audioOutput, code: .playbackFailed))
    }

    #expect(
        await events.frames.last
            == ChildFrame(
                control: .failure(
                    sessionID: 7,
                    stage: .audioOutput,
                    code: .playbackFailed
                )
            )
    )
    #expect(await audio.stopCount == 1)
    #expect(await recognition.stopCount == 1)
    #expect(await playback.stopCount == 1)
}

@Test
func partialAudioStartFailureStopsAttemptedServiceOnceBeforeFailure() async throws {
    let callLog = CallLog()
    let audio = RecordingAudioService(callLog: callLog)
    let failure = SidecarServiceFailure(
        stage: .audioCapture,
        code: .audioDeviceUnavailable
    )
    await audio.setStartFailure(failure)
    let recognition = RecordingRecognitionService(callLog: callLog)
    let playback = RecordingPlaybackService(callLog: callLog)
    let events = RecordingEventSink(callLog: callLog)
    let session = SidecarSession(
        audioService: audio,
        recognitionService: recognition,
        playbackService: playback,
        eventSink: events
    )
    try await startSession(session)
    await callLog.clear()

    do {
        try await session.handleControl(
            ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
        )
        Issue.record("expected partial audio startup failure")
    } catch let error as SidecarServiceFailure {
        #expect(error == failure)
    } catch {
        Issue.record("unexpected error \(error)")
    }

    #expect(
        await callLog.entries
            == [
                "recognition.prepare",
                "audio.start",
                "audio.stop",
                "recognition.stop",
                "playback.stop",
                "event.failure",
            ]
    )
    #expect(await audio.stopCount == 1)
    #expect(await recognition.stopCount == 1)
    #expect(await playback.stopCount == 1)
}

@Test
func recognitionPreflightFailureDoesNotActivateCapture() async throws {
    let callLog = CallLog()
    let audio = RecordingAudioService(callLog: callLog)
    let recognition = RecordingRecognitionService(callLog: callLog)
    let failure = SidecarServiceFailure(
        stage: .speechRecognizer,
        code: .recognitionFailed
    )
    await recognition.setPrepareFailure(failure)
    let playback = RecordingPlaybackService(callLog: callLog)
    let events = RecordingEventSink(callLog: callLog)
    let session = SidecarSession(
        audioService: audio,
        recognitionService: recognition,
        playbackService: playback,
        eventSink: events
    )
    try await startSession(session)
    await callLog.clear()

    do {
        try await session.handleControl(
            ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
        )
        Issue.record("expected recognition preflight failure")
    } catch let error as SidecarServiceFailure {
        #expect(error == failure)
    } catch {
        Issue.record("unexpected error \(error)")
    }

    #expect(
        await callLog.entries
            == [
                "recognition.prepare",
                "recognition.stop",
                "playback.stop",
                "event.failure",
            ]
    )
    #expect(await audio.configurations.isEmpty)
    #expect(await audio.stopCount == 0)
    #expect(await recognition.stopCount == 1)
    #expect(await playback.stopCount == 1)
}

@Test
func partialRecognitionStartFailureCleansUpInReverseOrderOnce() async throws {
    let callLog = CallLog()
    let audio = RecordingAudioService(callLog: callLog)
    let recognition = RecordingRecognitionService(callLog: callLog)
    let failure = SidecarServiceFailure(
        stage: .speechRecognizer,
        code: .recognitionFailed
    )
    await recognition.setStartFailure(failure)
    let playback = RecordingPlaybackService(callLog: callLog)
    let events = RecordingEventSink(callLog: callLog)
    let session = SidecarSession(
        audioService: audio,
        recognitionService: recognition,
        playbackService: playback,
        eventSink: events
    )
    try await startSession(session)
    await callLog.clear()

    do {
        try await session.handleControl(
            ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
        )
        Issue.record("expected partial recognition startup failure")
    } catch let error as SidecarServiceFailure {
        #expect(error == failure)
    } catch {
        Issue.record("unexpected error \(error)")
    }

    #expect(
        await callLog.entries
            == [
                "recognition.prepare",
                "audio.start",
                "recognition.start",
                "recognition.stop",
                "audio.stop",
                "playback.stop",
                "event.failure",
            ]
    )
    #expect(await audio.stopCount == 1)
    #expect(await recognition.stopCount == 1)
    #expect(await playback.stopCount == 1)
}

@Test
func shutdownStopsInjectedServicesAndEmitsCompletion() async throws {
    let audio = RecordingAudioService()
    let recognition = RecordingRecognitionService()
    let playback = RecordingPlaybackService()
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: audio,
        recognitionService: recognition,
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)

    try await session.handleControl(
        ChildFrame(control: .shutdown(sessionID: 7))
    )

    #expect(await audio.stopCount == 1)
    #expect(await recognition.stopCount == 1)
    #expect(await playback.stopCount == 1)
    #expect(await session.isTerminated)
    #expect(
        await events.frames.last
            == ChildFrame(control: .shutdownComplete(sessionID: 7))
    )
}

private func startSession(
    _ session: SidecarSession,
    speechStartMilliseconds: UInt64 = 200
) async throws {
    try await session.handleControl(
        ChildFrame(
            control: .startSession(
                sessionID: 7,
                speechStartMilliseconds: speechStartMilliseconds,
                finalSilenceMilliseconds: 600
            )
        )
    )
}

private func startAndCapture(
    _ session: SidecarSession,
    speechStartMilliseconds: UInt64 = 200
) async throws {
    try await startSession(
        session,
        speechStartMilliseconds: speechStartMilliseconds
    )
    try await session.handleControl(
        ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
    )
}

// MARK: - Turn audio

/// A turn's speech as a backend cuts it: 2 s of a rising ramp, so a frame
/// shows which of its samples it starts with.
private let turnSamples = ContiguousArray<Float>((0..<32_000).map { Float($0) / 32_000 })
private let turnPCM = TurnAudioSnapshot.pcm16(turnSamples)

/// Seconds on the uptime clock, in nanoseconds.
private func s(_ seconds: Double) -> UInt64 {
    UInt64((seconds * 1_000_000_000).rounded())
}

/// When a turn's samples were captured; by default those of `turnSamples`,
/// with the 300 ms pre-roll and the next turn's earliest sample at a reset
/// 600 ms after the last one.
private func turnCapture(
    first: Double = 10,
    last: Double = 12,
    preRollSamples: Int = 4_800
) -> TurnCapture {
    TurnCapture(
        firstSampleNanoseconds: s(first),
        lastSampleNanoseconds: s(last),
        preRollSamples: preRollSamples,
        nextTurnEarliestNanoseconds: s(last + 0.3)
    )
}

private func partial(_ segmentID: UInt64) -> RecognitionHypothesis {
    RecognitionHypothesis(segmentID: segmentID, text: "partial", engineFinal: false)
}

private func final(_ segmentID: UInt64) -> RecognitionHypothesis {
    RecognitionHypothesis(segmentID: segmentID, text: "final", engineFinal: true)
}

private func hypothesisFrame(
    _ hypothesis: RecognitionHypothesis,
    version: UInt16
) -> ChildFrame {
    ChildFrame(
        control: .transcriptHypothesis(sessionID: 7, hypothesis: hypothesis)
    ).atVersion(version)
}

private func turnAudioFrame(
    segmentID: UInt64,
    finalSegments: UInt16,
    playbackOverlap: Bool,
    samples: [Int16] = turnPCM
) -> ChildFrame {
    ChildFrame(
        turnAudio: TurnAudioFrame(
            sessionID: 7,
            segmentID: segmentID,
            finalSegments: finalSegments,
            playbackOverlap: playbackOverlap,
            samples: samples
        )
    )
}

private func capturingSession(
    version: UInt16,
    speechStartMilliseconds: UInt64 = 200,
    audioService: any SidecarAudioService = RecordingAudioService(),
    playbackService: any SidecarPlaybackService = RecordingPlaybackService(),
    clock: ManualClock = ManualClock()
) async throws -> (SidecarSession, RecordingEventSink) {
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: audioService,
        recognitionService: RecordingRecognitionService(),
        playbackService: playbackService,
        eventSink: events,
        clock: clock.read
    )
    try await session.handleControl(
        ChildFrame(
            control: .startSession(
                sessionID: 7,
                speechStartMilliseconds: speechStartMilliseconds,
                finalSilenceMilliseconds: 600
            )
        ).atVersion(version)
    )
    try await session.handleControl(
        ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
            .atVersion(version)
    )
    return (session, events)
}

private func startPlayback(
    _ session: SidecarSession,
    generationID: UInt64 = 5,
    version: UInt16 = 2
) async throws -> PCMFrame {
    let frame = try pcmFrame(generationID: generationID)
    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: frame).atVersion(version)
    )
    return frame
}

private func speechWindow(
    _ session: SidecarSession,
    isSpeech: Bool = true,
    at atMilliseconds: UInt64
) async throws {
    try await session.observeBargeInFromRecognitionWorker(
        isSpeech: isSpeech,
        frameMilliseconds: 100,
        atMilliseconds: atMilliseconds
    )
}

/// Ends the current turn the way a backend does.
private func endTurn(
    _ session: SidecarSession,
    samples: ContiguousArray<Float> = turnSamples,
    capture: TurnCapture? = turnCapture(),
    discontinuities: UInt64 = 0
) async throws {
    try await session.publishTurnEndedFromRecognitionWorker(
        RecognitionTurnEnd(
            samples: samples,
            capture: capture,
            discontinuities: discontinuities
        )
    )
}

private func turnAudioFrames(_ events: RecordingEventSink) async -> [ChildFrame] {
    await events.frames.filter { $0.turnAudio != nil }
}

@Test
func versionTwoSessionSendsTurnAudioAfterTheTurnsFinals() async throws {
    let (session, events) = try await capturingSession(version: 2)

    try await session.publishRecognitionHypothesisFromWorker(partial(1))
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)
    // The next turn's first hypothesis restarts at segment 1.
    try await session.publishRecognitionHypothesisFromWorker(partial(1))

    #expect(
        await events.frames
            == [
                ChildFrame(control: .ready(sessionID: 7)).atVersion(2),
                ChildFrame(control: .captureStarted(sessionID: 7, operationID: 1))
                    .atVersion(2),
                hypothesisFrame(partial(1), version: 2),
                hypothesisFrame(final(1), version: 2),
                turnAudioFrame(segmentID: 1, finalSegments: 1, playbackOverlap: false),
                hypothesisFrame(partial(1), version: 2),
            ]
    )
}

@Test
func versionOneSessionNeverSendsTurnAudio() async throws {
    let (session, events) = try await capturingSession(version: 1)
    _ = try await startPlayback(session, version: 1)
    try await speechWindow(session, at: 10)

    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    let frames = await events.frames
    #expect(frames.allSatisfy { $0.version == 1 })
    #expect(
        frames
            == [
                ChildFrame(control: .ready(sessionID: 7)),
                ChildFrame(control: .captureStarted(sessionID: 7, operationID: 1)),
                ChildFrame(
                    control: .playbackAccepted(
                        sessionID: 7,
                        turnID: 5,
                        generationID: 5,
                        utteranceID: 1,
                        sequence: 0
                    )
                ),
                hypothesisFrame(final(1), version: 1),
                hypothesisFrame(final(1), version: 1),
            ]
    )
}

@Test
func aTurnWithoutAFinalSendsNoTurnAudio() async throws {
    let (session, events) = try await capturingSession(version: 2)

    try await session.publishRecognitionHypothesisFromWorker(partial(1))
    try await session.publishRecognitionHypothesisFromWorker(partial(2))
    try await endTurn(session)
    #expect(await turnAudioFrames(events).isEmpty)

    // A turn with no speech start hands over no speech.
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session, samples: [])
    #expect(await turnAudioFrames(events).isEmpty)

    // Neither turn leaks into the next one.
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)
    #expect(
        await turnAudioFrames(events)
            == [turnAudioFrame(segmentID: 1, finalSegments: 1, playbackOverlap: false)]
    )
}

@Test
func aJoinedTurnReportsItsFinalSegmentCount() async throws {
    let (session, events) = try await capturingSession(version: 2)

    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await session.publishRecognitionHypothesisFromWorker(partial(2))
    try await session.publishRecognitionHypothesisFromWorker(final(2))
    // A repeated final of the same segment is still one segment.
    try await session.publishRecognitionHypothesisFromWorker(final(2))
    try await endTurn(session)

    #expect(
        await events.frames.last
            == turnAudioFrame(segmentID: 2, finalSegments: 2, playbackOverlap: false)
    )
}

/// A version 2 session with a reply of one frame enqueued at `s(enqueuedAt)`
/// and, unless `renderedAt` is nil, rendered at `s(renderedAt)`.
private func sessionWithReply(
    enqueuedAt: Double = 5,
    renderedAt: Double?,
    audioService: any SidecarAudioService = RecordingAudioService(),
    playbackService: any SidecarPlaybackService = RecordingPlaybackService()
) async throws -> (SidecarSession, RecordingEventSink, ManualClock, PCMFrame) {
    let clock = ManualClock()
    let (session, events) = try await capturingSession(
        version: 2,
        audioService: audioService,
        playbackService: playbackService,
        clock: clock
    )
    clock.set(s(enqueuedAt))
    let frame = try await startPlayback(session)
    if let renderedAt {
        clock.set(s(renderedAt))
        try await session.playbackRendered(frame.identity)
    }
    return (session, events, clock, frame)
}

/// The playback flag of each turn-audio frame the session sent.
private func playbackFlags(_ events: RecordingEventSink) async -> [Bool?] {
    await turnAudioFrames(events).map { $0.turnAudio?.playbackOverlap }
}

@Test
func playbackThatEndedBeforeTheMarginLeavesTheTurnUnmarked() async throws {
    let (session, events, _, _) = try await sessionWithReply(renderedAt: 9.85)
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    #expect(
        await turnAudioFrames(events)
            == [turnAudioFrame(segmentID: 1, finalSegments: 1, playbackOverlap: false)]
    )
}

@Test
func theMarginAddsTheReportedLatency() async throws {
    let (session, events, _, _) = try await sessionWithReply(
        renderedAt: 9.85,
        audioService: LatencyReportingAudioService(
            latency: ReportedAudioLatency(
                inputNanoseconds: 150_000_000,
                outputNanoseconds: 120_000_000
            )
        )
    )
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    // A 370 ms margin puts the reply's end at 10.22 s, 3,520 samples into
    // the pre-roll; the samples captured before it are dropped.
    let audio = try #require(await turnAudioFrames(events).first?.turnAudio)
    #expect(audio.samples.count == 28_480)
    #expect(audio.samples.first == turnPCM[3_520])
    #expect(!audio.playbackOverlap)
}

@Test
func aServiceThatReportsNoLatencyKeepsTheBaseMargin() async throws {
    let (session, events, _, _) = try await sessionWithReply(
        renderedAt: 9.85,
        audioService: RecordingAudioService()
    )
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    let audio = try #require(await turnAudioFrames(events).first?.turnAudio)
    #expect(audio.samples.count == 32_000)
    #expect(!audio.playbackOverlap)
}

@Test
func playbackThatEndedInThePreRollTrimsItAndLeavesTheTurnUnmarked() async throws {
    let (session, events, _, _) = try await sessionWithReply(renderedAt: 10.0)
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    // The reply's end plus the 100 ms margin falls 1,600 samples into the
    // pre-roll; the samples captured before it are dropped.
    let audio = try #require(await turnAudioFrames(events).first?.turnAudio)
    #expect(audio.samples.count == 30_400)
    #expect(audio.samples.first == turnPCM[1_600])
    #expect(audio.samples == Array(turnPCM.dropFirst(1_600)))
    #expect(!audio.playbackOverlap)
}

/// The turn playback reports a session handed over, in order.
private final class TurnPlaybackReports: @unchecked Sendable {
    private let lock = NSLock()
    private var reports: [TurnPlaybackReport] = []

    var all: [TurnPlaybackReport] {
        lock.withLock { reports }
    }

    var record: @Sendable (TurnPlaybackReport) -> Void {
        { [self] report in
            lock.withLock { reports.append(report) }
        }
    }
}

@Test
func aSentTurnIsReportedWithoutItsAudio() async throws {
    let (session, events, _, _) = try await sessionWithReply(renderedAt: 10.0)
    let reports = TurnPlaybackReports()
    await session.setTurnPlaybackReportHandler(reports.record)
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    // The reply ended at 10.0 s and the first speech sample, after the
    // 300 ms pre-roll, was captured at 10.3 s.
    #expect(await turnAudioFrames(events).count == 1)
    #expect(
        reports.all == [
            TurnPlaybackReport(
                sampleCount: 30_400,
                playbackOverlap: false,
                trimmedSamples: 1_600,
                sinceLastPlaybackEndNanoseconds: 300_000_000,
                marginNanoseconds: 100_000_000,
                latency: ReportedAudioLatency(inputNanoseconds: 0, outputNanoseconds: 0)
            ),
        ]
    )
}

@Test
func aTurnWithNoPlaybackBeforeItReportsNoGap() async throws {
    let (session, _) = try await capturingSession(version: 2)
    let reports = TurnPlaybackReports()
    await session.setTurnPlaybackReportHandler(reports.record)
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    #expect(
        reports.all == [
            TurnPlaybackReport(
                sampleCount: 32_000,
                playbackOverlap: false,
                trimmedSamples: 0,
                sinceLastPlaybackEndNanoseconds: nil,
                marginNanoseconds: 100_000_000,
                latency: ReportedAudioLatency(inputNanoseconds: 0, outputNanoseconds: 0)
            ),
        ]
    )
}

@Test
func playbackReachingIntoSpeechMarksTheTurn() async throws {
    let (session, events, _, _) = try await sessionWithReply(renderedAt: 10.5)
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    #expect(
        await turnAudioFrames(events)
            == [turnAudioFrame(segmentID: 1, finalSegments: 1, playbackOverlap: true)]
    )
}

@Test
func playbackInAPauseInsideTheTurnMarksIt() async throws {
    let (session, events, _, _) = try await sessionWithReply(
        enqueuedAt: 11,
        renderedAt: 11.2
    )
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    #expect(await playbackFlags(events) == [true])
}

@Test
func playbackStillActiveAtTheTurnEndMarksIt() async throws {
    let (session, events, _, _) = try await sessionWithReply(renderedAt: nil)
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    #expect(await playbackFlags(events) == [true])
}

@Test
func aBargeInMarksTheTurn() async throws {
    let (session, events, clock, _) = try await sessionWithReply(renderedAt: nil)
    clock.set(s(10.6))
    try await speechWindow(session, at: 10)
    try await speechWindow(session, at: 110)
    #expect(
        await events.frames.last
            == ChildFrame(
                control: .voiceActivity(
                    sessionID: 7,
                    activity: .speechStarted(atMilliseconds: 110)
                )
            ).atVersion(2)
    )

    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    #expect(
        await turnAudioFrames(events)
            == [turnAudioFrame(segmentID: 1, finalSegments: 1, playbackOverlap: true)]
    )
}

@Test
func aTurnAfterAShortTurnAndAReplyIsUnmarked() async throws {
    let clock = ManualClock()
    let (session, events) = try await capturingSession(version: 2, clock: clock)
    let shortSamples = ContiguousArray(turnSamples.prefix(6_400))
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(
        session,
        samples: shortSamples,
        capture: turnCapture(first: 1, last: 1.4)
    )
    // The reply to the short turn.
    clock.set(s(2))
    let frame = try await startPlayback(session)
    clock.set(s(4))
    try await session.playbackRendered(frame.identity)

    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    #expect(
        await turnAudioFrames(events)
            == [
                turnAudioFrame(
                    segmentID: 1,
                    finalSegments: 1,
                    playbackOverlap: false,
                    samples: Array(turnPCM.prefix(6_400))
                ),
                turnAudioFrame(segmentID: 1, finalSegments: 1, playbackOverlap: false),
            ]
    )
}

@Test
func processingDelayChangesNoFlag() async throws {
    let (session, events, clock, _) = try await sessionWithReply(renderedAt: 9.85)
    // The turn's voice windows and its speech start reach the session only
    // after it was captured, while a second reply plays.
    clock.set(s(13))
    _ = try await startPlayback(session, generationID: 6)
    try await speechWindow(session, at: 12_000)
    try await session.publishVoiceActivityFromRecognitionWorker(
        .speechStarted(atMilliseconds: 12_000)
    )
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await speechWindow(session, isSpeech: false, at: 12_100)
    try await session.publishVoiceActivityFromRecognitionWorker(
        .speechEnded(atMilliseconds: 12_100)
    )
    try await endTurn(session)

    #expect(await playbackFlags(events) == [false])
}

@Test
func aTurnEndKeepsPlaybackThatTheNextTurnCanHold() async throws {
    let clock = ManualClock()
    let (session, events) = try await capturingSession(version: 2, clock: clock)
    // The person speaks over the tail of a reply at the end of turn A.
    clock.set(s(11.5))
    let frame = try await startPlayback(session)
    clock.set(s(11.85))
    try await session.playbackRendered(frame.identity)
    // A 200 ms final silence: the next turn's pre-roll begins at s(11.9),
    // before A's last sample.
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(
        session,
        capture: TurnCapture(
            firstSampleNanoseconds: s(10),
            lastSampleNanoseconds: s(12),
            preRollSamples: 4_800,
            nextTurnEarliestNanoseconds: s(11.9)
        )
    )
    // Turn B starts with that pre-roll; the reply's end plus the margin,
    // s(11.95), lies 800 samples into it.
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(
        session,
        capture: TurnCapture(
            firstSampleNanoseconds: s(11.9),
            lastSampleNanoseconds: s(13.9),
            preRollSamples: 4_800,
            nextTurnEarliestNanoseconds: s(14.2)
        )
    )

    #expect(
        await turnAudioFrames(events)
            == [
                turnAudioFrame(segmentID: 1, finalSegments: 1, playbackOverlap: true),
                turnAudioFrame(
                    segmentID: 1,
                    finalSegments: 1,
                    playbackOverlap: false,
                    samples: Array(turnPCM.dropFirst(800))
                ),
            ]
    )
}

@Test
func aTurnWhoseSamplesAreAllTrimmedSendsNothing() async throws {
    let (session, events, _, _) = try await sessionWithReply(renderedAt: 11.9)
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session, capture: turnCapture(preRollSamples: 32_000))

    #expect(await turnAudioFrames(events).isEmpty)
}

@Test
func aTurnWhoseCaptureTimeIsUnknownSendsNothing() async throws {
    let (session, events, _, _) = try await sessionWithReply(renderedAt: 9.85)
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session, samples: [], capture: nil)

    #expect(await turnAudioFrames(events).isEmpty)
}

@Test
func aTurnCapturedAfterAPauseIsJudgedOnItsOwnSamples() async throws {
    let (session, events, clock, frame) = try await sessionWithReply(renderedAt: nil)
    clock.set(s(6))
    try await session.handleControl(
        ChildFrame(control: .pauseCapture(sessionID: 7, operationID: 2)).atVersion(2)
    )
    clock.set(s(7))
    try await session.playbackRendered(frame.identity)
    clock.set(s(8))
    try await session.handleControl(
        ChildFrame(control: .resumeCapture(sessionID: 7, operationID: 3)).atVersion(2)
    )

    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    #expect(await playbackFlags(events) == [false])
}

@Test
func aFlushClosesItsIntervalOnlyAfterThePlaybackServiceHasFlushed() async throws {
    let playback = ControllablePlaybackService()
    await playback.setSuspendFlush(true)
    let (session, events, clock, frame) = try await sessionWithReply(
        renderedAt: nil,
        playbackService: playback
    )
    clock.set(s(9))
    let flush = Task {
        try await session.handleControl(
            ChildFrame(
                control: .flushGeneration(
                    sessionID: 7,
                    generationID: frame.generationID,
                    operationID: 2
                )
            ).atVersion(2)
        )
    }
    await playback.waitUntilFlushStarted()
    // The player keeps sounding until its flush returns.
    clock.set(s(10.4))
    await playback.releaseFlushes()
    try await flush.value

    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    #expect(await playbackFlags(events) == [true])
}

@Test
func aStaleRenderedAcknowledgementDoesNotCloseALaterInterval() async throws {
    let (session, events, clock, replyA) = try await sessionWithReply(renderedAt: nil)
    clock.set(s(6))
    try await session.handleControl(
        ChildFrame(
            control: .flushGeneration(
                sessionID: 7,
                generationID: replyA.generationID,
                operationID: 2
            )
        ).atVersion(2)
    )
    clock.set(s(9))
    _ = try await startPlayback(session, generationID: replyA.generationID + 1)
    // The engine's acknowledgement for the flushed reply arrives late; the
    // later reply is never rendered.
    clock.set(s(9.5))
    try await session.playbackRendered(replyA.identity)

    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)

    #expect(await playbackFlags(events) == [true])
}

@Test
func aCaptureDiscontinuityDropsTheTurn() async throws {
    let (session, events) = try await capturingSession(version: 2)
    let frame = try await startPlayback(session)
    try await speechWindow(session, at: 10)
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await session.publishRecognitionHypothesisFromWorker(final(2))
    try await session.playbackRendered(frame.identity)

    try await session.observeCaptureDiscontinuityFromRecognitionWorker(
        atMilliseconds: 500
    )
    #expect(await turnAudioFrames(events).isEmpty)
    #expect(
        await events.frames.last
            == ChildFrame(
                control: .voiceActivity(
                    sessionID: 7,
                    activity: .captureDiscontinuity(atMilliseconds: 500)
                )
            ).atVersion(2)
    )

    // None of the dropped turn's finals carries on.
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session, discontinuities: 1)
    #expect(
        await turnAudioFrames(events)
            == [turnAudioFrame(segmentID: 1, finalSegments: 1, playbackOverlap: false)]
    )
}

@Test
func aTurnEndFromBeforeADiscontinuitySendsNothing() async throws {
    let (session, events) = try await capturingSession(version: 2)
    let frame = try await startPlayback(session)
    try await speechWindow(session, at: 10)
    try await session.playbackRendered(frame.identity)
    try await session.observeCaptureDiscontinuityFromRecognitionWorker(
        atMilliseconds: 500
    )
    // The turn's last final and its end were still queued in the backend.
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session, discontinuities: 0)
    #expect(await turnAudioFrames(events).isEmpty)

    // The next turn ends after the discontinuity and is sent.
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session, discontinuities: 1)
    #expect(
        await turnAudioFrames(events)
            == [turnAudioFrame(segmentID: 1, finalSegments: 1, playbackOverlap: false)]
    )
}

@Test
func aStaleTurnEndDropsTheFinalsThatPrecededIt() async throws {
    let (session, events) = try await capturingSession(version: 2)
    try await session.observeCaptureDiscontinuityFromRecognitionWorker(
        atMilliseconds: 500
    )
    // A final of the turn before the gap, then the backend closes that turn
    // with a turn end from before the gap (a discontinuity's own closing
    // end carries no audio).
    try await session.publishRecognitionHypothesisFromWorker(final(3))
    try await endTurn(session, samples: [], capture: nil, discontinuities: 0)

    // A turn after the gap with no final of its own sends nothing: the old
    // turn's final is not its segment.
    try await endTurn(session, discontinuities: 1)
    #expect(await turnAudioFrames(events).isEmpty)

    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session, discontinuities: 1)
    #expect(
        await turnAudioFrames(events)
            == [turnAudioFrame(segmentID: 1, finalSegments: 1, playbackOverlap: false)]
    )
}

@Test
func onlyAVersionTwoSessionAsksForTurnAudio() async throws {
    for (version, collects) in [(UInt16(1), false), (UInt16(2), true)] {
        let recognition = RecordingRecognitionService()
        let session = SidecarSession(
            audioService: RecordingAudioService(),
            recognitionService: recognition,
            playbackService: RecordingPlaybackService(),
            eventSink: RecordingEventSink()
        )
        try await session.handleControl(
            ChildFrame(
                control: .startSession(
                    sessionID: 7,
                    speechStartMilliseconds: 200,
                    finalSilenceMilliseconds: 600
                )
            ).atVersion(version)
        )
        try await session.handleControl(
            ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
                .atVersion(version)
        )
        #expect(
            await recognition.configurations.map(\.collectsTurnAudio) == [collects]
        )
    }
}

@Test
func everyFrameCarriesTheSessionsVersion() async throws {
    let (session, events) = try await capturingSession(
        version: 2,
        audioService: RecordingDeviceAudioService(
            status: AudioDeviceStatus(inputLabel: "Microphone", outputLabel: "Speakers")
        )
    )
    let frame = try await startPlayback(session)
    try await session.publishVoiceActivityFromRecognitionWorker(
        .speechStarted(atMilliseconds: 10)
    )
    try await session.publishRecognitionHypothesisFromWorker(final(1))
    try await endTurn(session)
    try await session.playbackRendered(frame.identity)
    _ = try await startPlayback(session, generationID: 6)
    try await session.handleControl(
        ChildFrame(
            control: .flushGeneration(sessionID: 7, generationID: 6, operationID: 2)
        ).atVersion(2)
    )
    try await session.recoverFromRecognitionFailure(
        SidecarServiceFailure(stage: .speechRecognizer, code: .recognitionFailed),
        fallbackSessionID: 7
    )
    try await session.handleControl(
        ChildFrame(control: .pauseCapture(sessionID: 7, operationID: 3)).atVersion(2)
    )
    try await session.handleControl(
        ChildFrame(control: .resumeCapture(sessionID: 7, operationID: 4)).atVersion(2)
    )
    try await session.handleControl(
        ChildFrame(control: .shutdown(sessionID: 7)).atVersion(2)
    )

    let frames = await events.frames
    #expect(
        Set(frames.map(\.kind))
            == [
                .ready, .audioDeviceStatus, .captureStarted, .playbackAccepted,
                .voiceActivity, .transcriptHypothesis, .turnAudio,
                .playbackRendered, .playbackFlushed, .failure, .capturePaused,
                .captureResumed, .shutdownComplete,
            ]
    )
    #expect(frames.allSatisfy { $0.version == 2 })
}

@Test(arguments: [(UInt16(2), UInt16(1)), (UInt16(1), UInt16(2))])
func aFrameAtAnotherVersionFailsTheSession(
    sessionVersion: UInt16,
    frameVersion: UInt16
) async throws {
    let malformed = ChildFrame(
        control: .failure(sessionID: 7, stage: .voiceSidecar, code: .malformedFrame)
    ).atVersion(sessionVersion)

    let (controlSession, controlEvents) = try await capturingSession(
        version: sessionVersion
    )
    await #expect(throws: (any Error).self) {
        try await controlSession.handleControl(
            ChildFrame(control: .pauseCapture(sessionID: 7, operationID: 2))
                .atVersion(frameVersion)
        )
    }
    #expect(await controlEvents.frames.last == malformed)
    #expect(await controlEvents.frames.allSatisfy { $0.version == sessionVersion })

    let (mediaSession, mediaEvents) = try await capturingSession(
        version: sessionVersion
    )
    await #expect(throws: (any Error).self) {
        try await mediaSession.handleMedia(
            ChildFrame(audioSessionID: 7, frame: try pcmFrame(generationID: 5))
                .atVersion(frameVersion)
        )
    }
    #expect(await mediaEvents.frames.last == malformed)
    #expect(await mediaEvents.frames.allSatisfy { $0.version == sessionVersion })
}

@Test
func aSessionAnswersInTheVersionOfItsStartSession() async throws {
    // A failure before any StartSession has no session version yet.
    let unstarted = RecordingEventSink()
    let unstartedSession = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: RecordingPlaybackService(),
        eventSink: unstarted
    )
    await #expect(throws: (any Error).self) {
        try await unstartedSession.handleControl(
            ChildFrame(control: .startCapture(sessionID: 7, operationID: 1))
                .atVersion(2)
        )
    }
    #expect(
        await unstarted.frames
            == [
                ChildFrame(
                    control: .failure(sessionID: 7, stage: .voiceSidecar, code: .invalidState)
                )
            ]
    )

    // A StartSession the sidecar refuses is still answered in its version.
    let refused = RecordingEventSink()
    let refusedSession = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: RecordingPlaybackService(),
        eventSink: refused
    )
    await #expect(throws: (any Error).self) {
        try await refusedSession.handleControl(
            ChildFrame(
                control: .startSession(
                    sessionID: 7,
                    speechStartMilliseconds: 50,
                    finalSilenceMilliseconds: 600
                )
            ).atVersion(2)
        )
    }
    #expect(
        await refused.frames
            == [
                ChildFrame(
                    control: .failure(sessionID: 7, stage: .voiceSidecar, code: .invalidState)
                ).atVersion(2)
            ]
    )
}

// MARK: - Pausing and resuming while a reply plays

private func rendered(_ frame: PCMFrame) -> ChildFrame {
    ChildFrame(
        control: .playbackRendered(
            sessionID: 7,
            turnID: frame.turnID,
            generationID: frame.generationID,
            utteranceID: frame.utteranceID,
            sequence: frame.sequence
        )
    )
}

private func accepted(_ frame: PCMFrame) -> ChildFrame {
    ChildFrame(
        control: .playbackAccepted(
            sessionID: 7,
            turnID: frame.turnID,
            generationID: frame.generationID,
            utteranceID: frame.utteranceID,
            sequence: frame.sequence
        )
    )
}

private func hasFailure(_ events: RecordingEventSink) async -> Bool {
    await events.frames.contains {
        if case .failure = $0.control { true } else { false }
    }
}

@Test(arguments: [SuspendingRecognitionService.Step.stop, .prepare])
func aReplyKeepsPlayingWhileCaptureChanges(
    suspendedStep: SuspendingRecognitionService.Step
) async throws {
    let recognition = SuspendingRecognitionService()
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: recognition,
        playbackService: RecordingPlaybackService(),
        eventSink: events
    )
    try await startAndCapture(session)
    let first = try pcmFrame(generationID: 5)
    let second = try pcmFrame(generationID: 5, sequence: 1)
    try await session.handleMedia(ChildFrame(audioSessionID: 7, frame: first))
    let pause = ChildFrame(control: .pauseCapture(sessionID: 7, operationID: 2))
    let resume = ChildFrame(control: .resumeCapture(sessionID: 7, operationID: 3))
    if suspendedStep == .prepare {
        try await session.handleControl(pause)
    }
    await recognition.suspend(at: suspendedStep)
    let change = Task {
        try await session.handleControl(suspendedStep == .stop ? pause : resume)
    }
    await recognition.waitUntilSuspended()

    let playback = Task {
        try await session.playbackRendered(first.identity)
        try await session.handleMedia(ChildFrame(audioSessionID: 7, frame: second))
        try await session.playbackRendered(second.identity)
    }
    #expect(await waitUntil { await events.frames.last == rendered(second) })
    await recognition.release()
    try await change.value
    try await playback.value

    #expect(await !hasFailure(events))
    #expect(
        await events.frames.suffix(4)
            == [
                rendered(first),
                accepted(second),
                rendered(second),
                ChildFrame(
                    control: suspendedStep == .stop
                        ? .capturePaused(sessionID: 7, operationID: 2)
                        : .captureResumed(sessionID: 7, operationID: 3)
                ),
            ]
    )
}

@Test
func aFrameTakenAsCapturePausesIsStillAccepted() async throws {
    let playback = ControllablePlaybackService()
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: RecordingRecognitionService(),
        playbackService: playback,
        eventSink: events
    )
    try await startAndCapture(session)
    await playback.setSuspendEnqueue(true)
    let frame = try pcmFrame(generationID: 5)
    let media = Task {
        try await session.handleMedia(ChildFrame(audioSessionID: 7, frame: frame))
    }
    await playback.waitUntilEnqueueStarted()
    try await session.handleControl(
        ChildFrame(control: .pauseCapture(sessionID: 7, operationID: 2))
    )
    await playback.releaseEnqueues()
    try await media.value

    #expect(await events.frames.last == accepted(frame))
}

// MARK: - Speech left open by a recognition stop

private func activity(_ activity: VoiceActivity) -> ChildFrame {
    ChildFrame(control: .voiceActivity(sessionID: 7, activity: activity))
}

private let recognitionFailed = SidecarServiceFailure(
    stage: .speechRecognizer,
    code: .recognitionFailed
)

@Test
func pausingDuringSpeechEndsItBeforeTheAcknowledgement() async throws {
    let (session, events) = try await capturingSession(version: 1)
    try await session.publishVoiceActivityFromRecognitionWorker(
        .speechStarted(atMilliseconds: 300)
    )
    try await session.publishVoiceActivityFromRecognitionWorker(
        .speechContinued(atMilliseconds: 400)
    )

    try await session.handleControl(
        ChildFrame(control: .pauseCapture(sessionID: 7, operationID: 2))
    )
    #expect(
        await events.frames.suffix(2)
            == [
                activity(.speechEnded(atMilliseconds: 400)),
                ChildFrame(control: .capturePaused(sessionID: 7, operationID: 2)),
            ]
    )

    try await session.handleControl(
        ChildFrame(control: .resumeCapture(sessionID: 7, operationID: 3))
    )
    try await session.publishVoiceActivityFromRecognitionWorker(
        .speechStarted(atMilliseconds: 200)
    )
    #expect(
        await events.frames.last == activity(.speechStarted(atMilliseconds: 200))
    )
}

@Test
func pausingOutsideSpeechReportsNoSpeechEnd() async throws {
    let (session, events) = try await capturingSession(version: 1)
    try await session.publishVoiceActivityFromRecognitionWorker(
        .speechStarted(atMilliseconds: 300)
    )
    try await session.publishVoiceActivityFromRecognitionWorker(
        .speechEnded(atMilliseconds: 900)
    )
    let before = await events.frames.count

    try await session.handleControl(
        ChildFrame(control: .pauseCapture(sessionID: 7, operationID: 2))
    )
    #expect(await events.frames.count == before + 1)
}

@Test
func aRecognitionRestartDuringSpeechEndsItBeforeTheFailure() async throws {
    let (session, events) = try await capturingSession(version: 1)
    try await session.publishVoiceActivityFromRecognitionWorker(
        .speechStarted(atMilliseconds: 300)
    )

    try await session.recoverFromRecognitionFailure(
        recognitionFailed,
        fallbackSessionID: 7
    )
    #expect(
        await events.frames.suffix(2)
            == [
                activity(.speechEnded(atMilliseconds: 300)),
                ChildFrame(
                    control: .failure(
                        sessionID: 7,
                        stage: .speechRecognizer,
                        code: .recognitionFailed
                    )
                ),
            ]
    )
}

// MARK: - Recognition failures outside steady capture

private func sessionWithSuspendingRecognition(
    playbackService: any SidecarPlaybackService = RecordingPlaybackService()
) async throws -> (SidecarSession, SuspendingRecognitionService, RecordingEventSink) {
    let recognition = SuspendingRecognitionService()
    let events = RecordingEventSink()
    let session = SidecarSession(
        audioService: RecordingAudioService(),
        recognitionService: recognition,
        playbackService: playbackService,
        eventSink: events
    )
    try await startAndCapture(session)
    return (session, recognition, events)
}

@Test(arguments: [
    ChildControl.pauseCapture(sessionID: 7, operationID: 2),
    ChildControl.shutdown(sessionID: 7),
])
func aRecognitionFailureWhileRecognitionStopsIsIgnored(control: ChildControl) async throws {
    let (session, recognition, events) = try await sessionWithSuspendingRecognition()
    await recognition.suspend(at: .stop)
    let stopping = Task {
        try await session.handleControl(ChildFrame(control: control))
    }
    await recognition.waitUntilSuspended()

    try await session.recoverFromRecognitionFailure(
        recognitionFailed,
        fallbackSessionID: 7
    )
    await recognition.release()
    try await stopping.value
    // The same failure can also arrive once the stop is over.
    try await session.recoverFromRecognitionFailure(
        recognitionFailed,
        fallbackSessionID: 7
    )

    #expect(await !hasFailure(events))
    #expect(await recognition.startCount == 1)
    #expect(await recognition.stopCount == 1)
}

@Test
func aStoppedRecognizersFailureDuringResumeIsIgnored() async throws {
    let (session, recognition, events) = try await sessionWithSuspendingRecognition()
    try await session.handleControl(
        ChildFrame(control: .pauseCapture(sessionID: 7, operationID: 2))
    )
    await recognition.suspend(at: .prepare)
    let resume = Task {
        try await session.handleControl(
            ChildFrame(control: .resumeCapture(sessionID: 7, operationID: 3))
        )
    }
    await recognition.waitUntilSuspended()

    try await session.recoverFromRecognitionFailure(
        recognitionFailed,
        fallbackSessionID: 7
    )
    await recognition.release()
    try await resume.value

    #expect(await !hasFailure(events))
    #expect(await recognition.startCount == 2)
}

@Test(arguments: [true, false])
func aRecognitionFailureAroundAFlushStillRestartsRecognition(
    failsBeforeTheFlush: Bool
) async throws {
    let playback = ControllablePlaybackService()
    let (session, recognition, events) = try await sessionWithSuspendingRecognition(
        playbackService: playback
    )
    try await session.handleMedia(
        ChildFrame(audioSessionID: 7, frame: pcmFrame(generationID: 5))
    )
    await playback.setSuspendFlush(true)
    if failsBeforeTheFlush {
        await recognition.suspend(at: .prepare)
    }
    let recover = {
        Task {
            try await session.recoverFromRecognitionFailure(
                recognitionFailed,
                fallbackSessionID: 7
            )
        }
    }
    let flush = {
        Task {
            try await session.handleControl(
                ChildFrame(
                    control: .flushGeneration(
                        sessionID: 7,
                        generationID: 5,
                        operationID: 11
                    )
                )
            )
        }
    }
    let recovery: Task<Void, Error>
    let flushing: Task<Void, Error>
    if failsBeforeTheFlush {
        recovery = recover()
        await recognition.waitUntilSuspended()
        flushing = flush()
        await playback.waitUntilFlushStarted()
        await recognition.release()
    } else {
        flushing = flush()
        await playback.waitUntilFlushStarted()
        recovery = recover()
    }
    // Long enough for the recovery to reach the flush it has to wait out.
    try await Task.sleep(for: .milliseconds(20))
    await playback.releaseFlushes()
    try await flushing.value
    try await recovery.value

    #expect(await recognition.startCount == 2)
    #expect(
        await events.frames.last
            == ChildFrame(
                control: .failure(
                    sessionID: 7,
                    stage: .speechRecognizer,
                    code: .recognitionFailed
                )
            )
    )
}

@Test(arguments: [true, false])
func capturePausedDuringARecognitionReloadCanResume(
    resumesBeforeTheReloadEnds: Bool
) async throws {
    let (session, recognition, events) = try await sessionWithSuspendingRecognition()
    await recognition.suspend(at: .prepare)
    let recovery = Task {
        try await session.recoverFromRecognitionFailure(
            recognitionFailed,
            fallbackSessionID: 7
        )
    }
    await recognition.waitUntilSuspended()
    try await session.handleControl(
        ChildFrame(control: .pauseCapture(sessionID: 7, operationID: 2))
    )

    let resume = {
        Task {
            try await session.handleControl(
                ChildFrame(control: .resumeCapture(sessionID: 7, operationID: 3))
            )
        }
    }
    let resuming: Task<Void, Error>
    if resumesBeforeTheReloadEnds {
        resuming = resume()
        // Long enough for the resume to reach the reload it has to wait out.
        try await Task.sleep(for: .milliseconds(20))
        await recognition.release()
        try await recovery.value
    } else {
        await recognition.release()
        try await recovery.value
        resuming = resume()
    }
    try await resuming.value

    #expect(await !hasFailure(events))
    #expect(
        await events.frames.last
            == ChildFrame(control: .captureResumed(sessionID: 7, operationID: 3))
    )
    #expect(await recognition.startCount == 2)
    // The failed recognizer, the pause, and the reload the pause overtook;
    // nothing stops the resumed one.
    #expect(await recognition.stopCount == 3)
}

@Test
func aRecoveryEndsOpenSpeechOnlyOnceTheRecognizerHasReloaded() async throws {
    let (session, recognition, events) = try await sessionWithSuspendingRecognition()
    try await session.publishVoiceActivityFromRecognitionWorker(
        .speechStarted(atMilliseconds: 300)
    )
    let before = await events.frames.count
    await recognition.suspend(at: .prepare)
    let recovery = Task {
        try await session.recoverFromRecognitionFailure(
            recognitionFailed,
            fallbackSessionID: 7
        )
    }
    await recognition.waitUntilSuspended()

    // A speech end now would let the gateway answer half the sentence
    // before the failure reaches it.
    #expect(await events.frames.count == before)

    await recognition.release()
    try await recovery.value
    #expect(
        await events.frames.dropFirst(before)
            == [
                activity(.speechEnded(atMilliseconds: 300)),
                ChildFrame(
                    control: .failure(
                        sessionID: 7,
                        stage: .speechRecognizer,
                        code: .recognitionFailed
                    )
                ),
            ]
    )
}
