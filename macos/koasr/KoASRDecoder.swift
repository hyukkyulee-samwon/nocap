import Foundation

/// One inference context for the app. All C calls, including model loading
/// and destruction, are serialized away from the main thread and audio tap.
actor KoASRDecoder {
    static let shared = KoASRDecoder()

    struct Warmth: Equatable, Sendable {
        var koreanWindow = false
        var memoryPressure = false
    }

    private final class Model {
        let handle: UnsafeMutableRawPointer
        init?(_ file: URL) {
            guard let handle = nocap_asr_open(file.path) else { return nil }
            self.handle = handle
        }
        deinit { nocap_asr_close(handle) }
    }

    private let file: URL
    private let grace: Duration
    private var model: Model?
    private var idleRelease: Task<Void, Never>?
    private var warmth = Warmth()
    private var revision: UInt64 = 0
    private var recordings = Set<UUID>()

    init(file: URL = KoASRModel.fileURL, grace: Duration = .seconds(120)) {
        self.file = file
        self.grace = grace
    }

    func updateWarmth(_ next: Warmth, revision: UInt64) {
        // Independent AppKit tasks can arrive out of order after a slow Metal open.
        guard revision > self.revision else { return }
        self.revision = revision
        warmth = next
        if next.koreanWindow && !next.memoryPressure {
            _ = prepare()
        } else {
            updateRetention()
        }
    }

    // Pin through long silences and the final decode, including when memory
    // pressure or a window/language change arrives during a recording.
    func beginRecording() -> UUID? {
        let id = UUID()
        recordings.insert(id)
        guard prepare() else { recordings.remove(id); return nil }
        return id
    }

    func endRecording(_ id: UUID) {
        guard recordings.remove(id) != nil else { return }
        updateRetention()
    }

    func prepare() -> Bool {
        guard !Task.isCancelled, !warmth.memoryPressure || !recordings.isEmpty else { return false }
        if model == nil {
            guard let url = KoASRModel.verifiedURL(at: file), !Task.isCancelled,
                  let loaded = Model(url) else { return false }
            model = loaded
        }
        updateRetention()
        return true
    }

    private func updateRetention() {
        idleRelease?.cancel()
        idleRelease = nil
        guard model != nil, recordings.isEmpty else { return }
        if warmth.memoryPressure { model = nil; return }
        guard !warmth.koreanWindow else { return }
        idleRelease = Task { [weak self, grace] in
            do { try await Task.sleep(for: grace) } catch { return }
            await self?.releaseIfIdle()
        }
    }

    private func releaseIfIdle() {
        guard !Task.isCancelled, !warmth.koreanWindow, recordings.isEmpty else { return }
        idleRelease = nil
        model = nil
    }

    func decode(_ samples: [Float]) throws -> String {
        try Task.checkCancellation()
        guard prepare(), let model else { throw KoASRError.unavailable }
        var output = [CChar](repeating: 0, count: 8192)
        let size = Int32(output.count)
        let status = nocap_asr_decode(model.handle, samples, Int32(samples.count), &output, size)
        guard status == 0, let text = String(bytes: output.prefix { $0 != 0 }.map(UInt8.init(bitPattern:)), encoding: .utf8) else {
            throw KoASRError.decode
        }
        return text
    }
}
