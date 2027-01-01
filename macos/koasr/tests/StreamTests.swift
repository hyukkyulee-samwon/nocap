// swiftc -swift-version 6 -target arm64-apple-macos13.0 -parse-as-library macos/koasr/{KoASRStream,KoASRRecording,tests/StreamTests}.swift -o /tmp/nocap-stream-tests
// /tmp/nocap-stream-tests
@preconcurrency import AVFoundation
import Foundation

@main
enum StreamTests {
    private static let rate = KoASRStream.rate

    static func main() async throws {
        try resampling()
        segmentation()
        sustainedSpeech()
        try previews()
        try await stopAfterPause()
        try await noiseAfterSpeech()
        try await failures()
        print("KoASR streaming tests passed.")
    }

    private static func resampling() throws {
        // Several buffers per format exercise resampler continuity as well
        // as the change of input format when switching microphones.
        var converter: AVAudioConverter?
        for channels: AVAudioChannelCount in [1, 2] {
            guard let format = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: channels),
                  let input = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 1024),
                  let data = input.floatChannelData else { throw KoASRError.conversion }
            input.frameLength = input.frameCapacity
            var output = [Float]()
            for packet in 0..<24 {
                for frame in 0..<1024 {
                    let phase = 2 * Double.pi * Double(frame + packet * 1024) / 48 // 1 kHz
                    for channel in 0..<Int(channels) { data[channel][frame] = Float(sin(phase)) * 0.2 }
                }
                output += try KoASRRecording.convert(input, using: &converter)
            }
            // Allow the converter's filter delay at the boundaries.
            precondition(abs(output.count - 8192) < 128)
            let crossings = zip(output, output.dropFirst()).filter { $0 < 0 && $1 >= 0 }.count
            precondition(abs(crossings - 512) < 10)
            precondition(output.allSatisfy(\.isFinite))
        }
    }

    private static func segmentation() {
        var stream = KoASRStream()
        for _ in 0..<50 {
            precondition(stream.append([Float](repeating: 0.0001, count: rate)).isEmpty)
        }
        precondition(stream.finish() == nil)
        let voice = [Float](repeating: 0.1, count: rate)
        for background: Float in [0.003, 0.009] {
            var fan = KoASRStream()
            let noise = [Float](repeating: background, count: rate)
            precondition(fan.append(noise).isEmpty)
            let segments = fan.append(voice + noise + noise)
            precondition(segments.filter(\.commit).count == 1)
            precondition(fan.finish() == nil)
        }
        let windows = stream.append(voice + voice)
        precondition(windows.map { $0.samples.count } == [12_800, 25_600])
        precondition(windows.allSatisfy { !$0.commit })
        let briefPause = stream.append([Float](repeating: 0, count: rate / 2))
        precondition(briefPause.allSatisfy { !$0.commit })
        let afterPause = stream.append([Float](repeating: 0, count: rate / 2))
        precondition(afterPause.count == 1 && afterPause[0].commit)
        precondition(stream.finish() == nil)

        // Continuous speech must be bounded without losing a frame at a split.
        var committed = 0
        for _ in 0..<45 {
            for part in stream.append(voice) {
                precondition(part.samples.count <= rate * 20)
                if part.commit { committed += part.samples.count }
            }
        }
        committed += stream.finish()?.samples.count ?? 0
        precondition(committed == rate * 45)
        precondition(stream.finish() == nil)
    }

    private static func sustainedSpeech() {
        // Even the dip is louder than the noise gate. A hard 20 s split
        // would miss it and split the next word. Verify exact sample ownership.
        let dip = 19 * rate
        let dipEnd = dip + rate / 25
        var input = [Float](repeating: 0.2, count: 21 * rate + 73)
        for i in dip..<dipEnd { input[i] = 0.02 }
        for i in dipEnd..<input.count { input[i] = -0.1 }
        var stream = KoASRStream()
        let windows = stream.append(input)
        let complete = windows.filter(\.commit)
        precondition(complete.count == 1)
        precondition((dip...dipEnd).contains(complete[0].samples.count))
        guard let tail = stream.finish() else { preconditionFailure("Carried voice lost") }
        precondition(complete[0].samples + tail.samples == input)
        precondition(stream.finish() == nil)

        // A pause after the hard bound must commit the carried speech.
        var stopped = KoASRStream()
        let end = rate * 20
        let paused = Array(input.prefix(end)) + [Float](repeating: 0, count: rate * 3 / 5)
        let segments = stopped.append(paused).filter(\.commit)
        precondition(segments.count == 2 && segments.flatMap(\.samples) == paused)
        precondition(stopped.finish() == nil)
    }

    private static func previews() throws {
        var text = KoASRTranscript()
        try text.update("git", commit: false)
        try text.update("git stats", commit: false)
        try text.update(" git status ", commit: true)
        try text.update("확인", commit: false)
        precondition(text.text == "git status 확인")
        try text.update("확인해 줘", commit: true)
        precondition(text.committed == "git status 확인해 줘")
        try text.update("", commit: true)
        precondition(text.text == "git status 확인해 줘" && text.needsReview)
        try text.update("배포하지 마", commit: false)
        do {
            try text.update(" ", commit: true)
            preconditionFailure("An empty final result accepted an unconfirmed preview")
        } catch KoASRError.unconfirmed {}
    }

    @MainActor
    private static func stopAfterPause() async throws {
        let recording = KoASRRecording()
        recording.append([Float](repeating: 0.1, count: rate))
        recording.append([Float](repeating: 0, count: rate))
        // A short second phrase ends mid-frame, before the next preview.
        recording.append([Float](repeating: -0.1, count: 3501))
        recording.finish()
        recording.append([Float](repeating: 0.2, count: rate))
        var events = [String]()
        let result = try await recording.transcribe(decode: { samples in
            if samples.contains(-0.1) {
                precondition(samples.filter { $0 < 0 }.count == 3501)
                return "배포하지 마"
            }
            return samples.last == 0 ? "빌드하고" : "빌드"
        }, preview: { events.append($0) })
        precondition(events.last == "빌드하고")
        precondition(result.text == "빌드하고 배포하지 마" && !result.needsReview)
    }

    @MainActor
    private static func noiseAfterSpeech() async throws {
        for resume in [false, true] {
            let recording = KoASRRecording()
            let pause = [Float](repeating: 0, count: rate)
            recording.append([Float](repeating: 0.1, count: rate))
            recording.append(pause)
            recording.append([Float](repeating: 0.2, count: rate / 10))
            if resume {
                recording.append(pause)
                recording.append([Float](repeating: -0.1, count: rate / 4))
            }
            recording.finish()
            let result = try await recording.transcribe(decode: { samples in
                if samples.contains(0.2) { return "" }
                return samples.contains(-0.1) ? "테스트만" : "안녕하세요"
            }, preview: { _ in })
            precondition(result.text == (resume ? "안녕하세요 테스트만" : "안녕하세요"))
            precondition(result.needsReview)
        }
    }

    private static func failures() async throws {
        var unknown = KoASRTranscript()
        try unknown.update("", commit: true)
        precondition(unknown.text.isEmpty && unknown.needsReview)
        let overflow = KoASRRecording()
        for _ in 0..<512 { overflow.append([0]) }
        overflow.finish()
        do {
            _ = try await overflow.transcribe(decode: { _ in "unexpected" }, preview: { _ in })
            preconditionFailure("A truncated recording returned a transcript")
        } catch KoASRError.backlog {}

        let failed = KoASRRecording()
        failed.append([Float](repeating: 0.1, count: rate / 4))
        failed.finish()
        do {
            _ = try await failed.transcribe(decode: { _ in throw KoASRError.decode }, preview: { _ in })
            preconditionFailure("A failed decode returned a transcript")
        } catch KoASRError.decode {}

        let shortTail = KoASRRecording()
        shortTail.append([Float](repeating: 0.1, count: rate / 4))
        shortTail.append([Float](repeating: 0, count: rate))
        shortTail.append([Float](repeating: -0.1, count: rate / 4))
        shortTail.finish()
        let incomplete = try await shortTail.transcribe(decode: { $0.contains(-0.1) ? "" : "첫 구절" }, preview: { _ in })
        precondition(incomplete.text == "첫 구절" && incomplete.needsReview)

        let cancelled = Task {
            let recording = KoASRRecording()
            recording.append([Float](repeating: 0.1, count: rate / 4))
            recording.finish()
            return try await recording.transcribe(decode: { _ in
                withUnsafeCurrentTask { $0?.cancel() }
                return "late result"
            }, preview: { _ in preconditionFailure("Cancelled result published") })
        }
        do {
            _ = try await cancelled.value
            preconditionFailure("A cancelled decode returned a transcript")
        } catch is CancellationError {}
    }
}
