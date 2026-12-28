import Foundation

/// Runs blocking work on a thread of its own. Tests share a pool with one thread per core, so a
/// test that blocks there can stop the very work it is waiting for.
func onOwnThread<Value: Sendable>(
    _ work: @escaping @Sendable () -> Value
) async -> Value {
    await withCheckedContinuation { continuation in
        Thread.detachNewThread {
            continuation.resume(returning: work())
        }
    }
}
