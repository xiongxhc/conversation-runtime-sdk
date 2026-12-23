import Foundation

/// The per-window speech detection diagnostic both recognition backends
/// write. It is switched on by `VOICE_VAD_DIAG_PATH` naming a file that
/// already exists, and carries numbers and flags only: no audio, no words.
enum VoiceWindowDiagnostic {
    private static let path =
        ProcessInfo.processInfo.environment["VOICE_VAD_DIAG_PATH"]

    /// "win,<ms>,<level>,<speechLevel>,<true|false>,<none|started|continued|ended>",
    /// levels with four decimals.
    static func line(
        atMilliseconds: UInt64,
        decision: VoiceWindowSpeech.Decision,
        transition: RecognitionSpeechTransition
    ) -> String {
        let transitionName =
            switch transition {
            case .none: "none"
            case .started: "started"
            case .continued: "continued"
            case .ended: "ended"
            }
        return [
            "win",
            String(atMilliseconds),
            String(format: "%.4f", decision.level),
            String(format: "%.4f", decision.speechLevel),
            String(decision.isSpeech),
            transitionName,
        ].joined(separator: ",")
    }

    /// Appends `line` and a newline to the file at `path` if it exists and
    /// can be opened for writing; otherwise does nothing.
    static func append(_ line: String, toFileAt path: String) {
        guard let handle = FileHandle(forWritingAtPath: path) else {
            return
        }
        defer { try? handle.close() }
        _ = try? handle.seekToEnd()
        try? handle.write(contentsOf: Data((line + "\n").utf8))
    }

    /// `append` to the file `VOICE_VAD_DIAG_PATH` names, when it is set.
    static func log(
        atMilliseconds: UInt64,
        decision: VoiceWindowSpeech.Decision,
        transition: RecognitionSpeechTransition
    ) {
        guard let path else { return }
        append(
            line(
                atMilliseconds: atMilliseconds,
                decision: decision,
                transition: transition
            ),
            toFileAt: path
        )
    }
}
