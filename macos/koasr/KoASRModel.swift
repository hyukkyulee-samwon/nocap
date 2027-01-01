import CryptoKit
import Foundation

/// The optional model is installed separately by install-model.sh.
enum KoASRModel {
    static let fileURL = URL.applicationSupportDirectory
        .appending(path: "nocap/Models/koasr-nano-450m-v5.1.3-Q8_0.gguf")

    private static let byteCount = 527_797_280
    private static let sha256 = "6d622caeccf1562ae0ba5a58f62c0210abed43f0be16b093015fbf25ab18c93d"

    /// Run once on the inference worker before loading the weights.
    static func verifiedURL() -> URL? {
        verifiedURL(at: fileURL)
    }

    static func verifiedURL(at url: URL) -> URL? {
        do {
            guard url.isFileURL else { return nil }
            let metadata = try url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey])
            guard metadata.isRegularFile == true, metadata.isSymbolicLink != true,
                  metadata.fileSize == byteCount else { return nil }
            let file = try FileHandle(forReadingFrom: url)
            defer { try? file.close() }
            var digest = SHA256()
            var remaining = byteCount
            while remaining > 0 {
                try Task.checkCancellation()
                // FileHandle can retain each chunk until the worker's next
                // autorelease pool drain, otherwise keeping all 503 MiB live.
                let count = try autoreleasepool {
                    guard let chunk = try file.read(upToCount: min(remaining, 1 << 20)) else { return 0 }
                    digest.update(data: chunk)
                    return chunk.count
                }
                guard count > 0 else { return nil }
                remaining -= count
            }
            guard (try file.read(upToCount: 1) ?? Data()).isEmpty else { return nil }
            let actual = digest.finalize().map { String(format: "%02x", $0) }.joined()
            return actual == sha256 ? url : nil
        } catch {
            return nil
        }
    }
}
