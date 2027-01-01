// Compile with KoASRDecoder.swift and KoASRStream.swift only. In this test
// executable the model loader and C functions record calls without using an
// actual model, microphone, speech service or Metal device.
import Foundation
import os

private struct Counts: Equatable {
    var checks = 0, opens = 0, closes = 0, decodes = 0
}
private let calls = OSAllocatedUnfairLock(initialState: Counts())
private func counts() -> Counts { calls.withLock { $0 } }

enum KoASRModel {
    static let fileURL = URL(filePath: "/mock/model.gguf")
    static func verifiedURL(at url: URL) -> URL? {
        calls.withLock { $0.checks += 1 }
        return url == fileURL ? url : nil
    }
}

func nocap_asr_open(_ path: String) -> UnsafeMutableRawPointer? {
    precondition(path == KoASRModel.fileURL.path)
    calls.withLock { $0.opens += 1 }
    return UnsafeMutableRawPointer.allocate(byteCount: 1, alignment: 1)
}

func nocap_asr_close(_ handle: UnsafeMutableRawPointer) {
    handle.deallocate()
    calls.withLock { $0.closes += 1 }
}

func nocap_asr_decode(_ handle: UnsafeMutableRawPointer, _ samples: [Float], _ count: Int32,
                      _ out: inout [CChar], _ size: Int32) -> Int32 {
    calls.withLock { $0.decodes += 1 }
    out[0] = 97
    return 0
}

@main
enum WarmthTests {
    static func main() async throws {
        let decoder = KoASRDecoder(grace: .milliseconds(150))
        let hidden = KoASRDecoder.Warmth()
        let visible = KoASRDecoder.Warmth(koreanWindow: true)
        let pressure = KoASRDecoder.Warmth(koreanWindow: true, memoryPressure: true)
        await decoder.updateWarmth(hidden, revision: 1)
        precondition(counts() == Counts())
        await decoder.updateWarmth(visible, revision: 2)
        try await Task.sleep(for: .milliseconds(260))
        precondition(counts() == Counts(checks: 1, opens: 1))

        // Reopen before expiry. Neither an older Task nor its release timer
        // may undo the new window state.
        await decoder.updateWarmth(hidden, revision: 3)
        await decoder.updateWarmth(visible, revision: 4)
        await decoder.updateWarmth(hidden, revision: 3)
        try await Task.sleep(for: .milliseconds(260))
        guard let first = await decoder.beginRecording(),
              let second = await decoder.beginRecording() else { fatalError("Missing recording lease") }
        await decoder.endRecording(first)
        await decoder.updateWarmth(hidden, revision: 5)
        try await Task.sleep(for: .milliseconds(260))
        await decoder.endRecording(first)
        await decoder.updateWarmth(pressure, revision: 6)
        precondition(counts() == Counts(checks: 1, opens: 1))
        let final = try await decoder.decode([0.2])
        precondition(final == "a")
        await decoder.endRecording(second)
        precondition(counts() == Counts(checks: 1, opens: 1, closes: 1, decodes: 1))

        await decoder.updateWarmth(visible, revision: 7)
        precondition(counts().opens == 2)
        await decoder.updateWarmth(pressure, revision: 8)
        precondition(counts().closes == 2)
        await decoder.updateWarmth(hidden, revision: 9)
        precondition(counts().opens == 2)
        await decoder.updateWarmth(visible, revision: 10)
        await decoder.updateWarmth(hidden, revision: 11)
        for _ in 0..<100 {
            if counts().closes == 3 { break }
            try await Task.sleep(for: .milliseconds(20))
        }
        precondition(counts() == Counts(checks: 3, opens: 3, closes: 3, decodes: 1))

        let missing = KoASRDecoder(file: URL(filePath: "/mock/missing.gguf"))
        await missing.updateWarmth(visible, revision: 1)
        let unavailable = await missing.beginRecording()
        precondition(unavailable == nil && counts().opens == 3)
        print("KoASR decoder window, pressure, lease and idle release tests passed.")
    }
}
