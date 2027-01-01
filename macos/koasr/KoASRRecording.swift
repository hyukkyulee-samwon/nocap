@preconcurrency import AVFoundation
import Foundation
import os

/// One producer (the audio tap), one ordered consumer. Stop drains the queue,
/// while cancellation invalidates outstanding results and discards the audio.
final class KoASRRecording: Sendable {
    private struct Packet: Sendable {
        let samples: [Float]
        let captured = ContinuousClock.now
    }
    private let stream: AsyncThrowingStream<Packet, Error>
    private let sink: AsyncThrowingStream<Packet, Error>.Continuation

    init() {
        (stream, sink) = AsyncThrowingStream.makeStream(bufferingPolicy: .bufferingOldest(128))
    }

    func append(_ samples: [Float]) {
        if case .dropped = sink.yield(Packet(samples: samples)) {
            // A missing word can invert a command. Never submit truncated audio.
            sink.finish(throwing: KoASRError.backlog)
        }
    }

    func finish() { sink.finish() }

    func makeTap(meter: @escaping @Sendable (AVAudioPCMBuffer) -> Void) -> AVAudioNodeTapBlock {
        var converter: AVAudioConverter?
        return { [self] buffer, _ in
            guard buffer.frameLength > 0 else { return }
            meter(buffer)
            do {
                let samples = try Self.convert(buffer, using: &converter)
                if !samples.isEmpty { append(samples) }
            } catch {
                sink.finish(throwing: error)
            }
        }
    }

    // The converter belongs to the tap and retains resampler state across
    // buffers. Never pass microphone-owned memory to a background task.
    static func convert(_ input: AVAudioPCMBuffer, using converter: inout AVAudioConverter?) throws -> [Float] {
        let rate = Double(KoASRStream.rate)
        if converter?.inputFormat != input.format {
            guard let mono = AVAudioFormat(standardFormatWithSampleRate: rate, channels: 1) else {
                throw KoASRError.conversion
            }
            converter = AVAudioConverter(from: input.format, to: mono)
        }
        guard let converter, input.format.sampleRate > 0 else { throw KoASRError.conversion }
        let capacity = AVAudioFrameCount(ceil(Double(input.frameLength) * rate / input.format.sampleRate)) + 64
        guard let output = AVAudioPCMBuffer(pcmFormat: converter.outputFormat, frameCapacity: capacity) else {
            throw KoASRError.conversion
        }
        let fed = OSAllocatedUnfairLock(initialState: false)
        var error: NSError?
        let status = converter.convert(to: output, error: &error) { _, state in
            let first = fed.withLock { value in
                defer { value = true }
                return !value
            }
            guard first else { state.pointee = .noDataNow; return nil }
            state.pointee = .haveData
            return input
        }
        guard status != .error, error == nil, let channel = output.floatChannelData?[0] else {
            throw KoASRError.conversion
        }
        return Array(UnsafeBufferPointer(start: channel, count: Int(output.frameLength)))
    }

    func transcribe(
        decode: @Sendable ([Float]) async throws -> String,
        preview: @MainActor @Sendable (String) -> Void
    ) async throws -> KoASRTranscript {
        var audio = KoASRStream()
        var transcript = KoASRTranscript()
        for try await packet in stream {
            try Task.checkCancellation()
            for window in audio.append(packet.samples) {
                // Under load, only skip outdated previews, never speech or commits.
                if !window.commit && packet.captured.duration(to: .now) > .milliseconds(500) { continue }
                let previous = transcript.text
                let words = try await decode(window.samples)
                try Task.checkCancellation()
                try transcript.update(words, commit: window.commit)
                if transcript.text != previous { await preview(transcript.text) }
            }
        }
        try Task.checkCancellation()
        if let tail = audio.finish() {
            let words = try await decode(tail.samples)
            try Task.checkCancellation()
            try transcript.update(words, commit: true)
        }
        return transcript
    }
}
