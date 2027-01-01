@preconcurrency import AVFoundation
import Foundation

/// Local test harness. Replays a WAV in microphone-sized chunks through the
/// same converter, segmentation, decoder and result pipeline as the app.
/// No microphone access or network. Only prints transcripts with --show-text.
@main
struct Replay {
    @MainActor
    static func main() async throws {
        let args = CommandLine.arguments.dropFirst()
        let showText = args.contains("--show-text")
        let realTime = args.contains("--realtime")
        let paths = args.filter { !$0.hasPrefix("--") }
        guard let file = paths.first, paths.count > 1 else {
            throw CocoaError(.fileNoSuchFile)
        }
        let decoder = KoASRDecoder(file: URL(fileURLWithPath: file))
        let start = Date()
        guard await decoder.prepare() else { throw KoASRError.unavailable }
        print("Model ready in \(Int(Date().timeIntervalSince(start) * 1000)) ms")
        for path in paths.dropFirst() {
            let url = URL(fileURLWithPath: path)
            let input = try AVAudioFile(forReading: url)
            let rate = input.processingFormat.sampleRate
            let recording = KoASRRecording()
            let tap = recording.makeTap { _ in }
            let time = Date()
            var partialCount = 0
            var first: Int?
            let result = Task {
                try await recording.transcribe(decode: { try await decoder.decode($0) }) { text in
                    if first == nil { first = Int(Date().timeIntervalSince(time) * 1000) }
                    partialCount += 1
                    if showText { print("  \(partialCount) \(text)") }
                }
            }
            let chunk = AVAudioFrameCount(rate * 0.08)
            guard let buffer = AVAudioPCMBuffer(pcmFormat: input.processingFormat, frameCapacity: chunk) else {
                throw KoASRError.conversion
            }
            let clock = ContinuousClock()
            let epoch = clock.now
            while input.framePosition < input.length {
                try input.read(into: buffer, frameCount: chunk)
                if buffer.frameLength == 0 { break }
                if realTime {
                    try await clock.sleep(until: epoch + .seconds(Double(input.framePosition) / rate))
                }
                tap(buffer, AVAudioTime(sampleTime: input.framePosition, atRate: rate))
                // Leave time for normal decoding even when not simulating wall time.
                if !realTime { try await Task.sleep(for: .milliseconds(24)) }
            }
            let stop = Date()
            recording.finish()
            let transcript = try await result.value
            let text = transcript.text
            let drain = Int(Date().timeIntervalSince(stop) * 1000)
            print("\(url.lastPathComponent) partials=\(partialCount) firstMs=\(first ?? -1) stopMs=\(drain) chars=\(text.count) review=\(transcript.needsReview)")
            if showText { print("  final \(text)") }
        }
    }
}
