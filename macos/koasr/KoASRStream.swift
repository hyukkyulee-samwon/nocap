import Foundation

/// A recording is a sequence of short, revisable utterances. Only the current
/// utterance is retained as audio. All lengths below refer to 16 kHz mono PCM.
struct KoASRStream {
    struct Window {
        let samples: [Float]
        let commit: Bool
    }

    static let rate = 16_000
    private static let frameSize = rate / 50   // 20 ms
    private static let previewInterval = rate * 4 / 5
    private static let silence = rate * 3 / 5
    private static let preRoll = rate / 5
    private static let maxLength = rate * 20
    private static let minimumSpeech = frameSize * 3

    private var remainder = [Float]()
    private var pending = [Float]()
    private var voiced = 0
    private var quiet = 0
    private var nextPreview = Self.previewInterval
    private var recentPower = [Float]()
    private var quietCut: (end: Int, power: Float, voiced: Int)?

    mutating func append(_ samples: [Float]) -> [Window] {
        var windows = [Window]()
        remainder.append(contentsOf: samples)
        var offset = 0
        while offset + Self.frameSize <= remainder.count {
            let end = offset + Self.frameSize
            let frame = remainder[offset..<end]
            if let window = process(frame) { windows.append(window) }
            offset = end
        }
        remainder.removeFirst(offset)
        return windows
    }

    mutating func finish() -> Window? {
        pending.append(contentsOf: remainder)
        remainder.removeAll()
        return takeUtterance()
    }

    private mutating func process(_ frame: ArraySlice<Float>) -> Window? {
        let power = frame.reduce(Float(0)) { $0 + $1 * $1 } / Float(frame.count)
        // Estimate the floor from quiet frames in the last 300 ms. A fan
        // already running at mic start must not keep the utterance open.
        recentPower.append(power)
        if recentPower.count > 15 { recentPower.removeFirst() }
        let noise = recentPower.min() ?? 0
        let threshold = max(0.000004, min(0.000225, 4 * noise))
        let speech = power >= threshold
        pending.append(contentsOf: frame)
        if speech {
            voiced += frame.count
            quiet = 0
        } else if voiced == 0 {
            if pending.count > Self.preRoll { pending.removeFirst(pending.count - Self.preRoll) }
            return nil
        } else {
            quiet += frame.count
        }

        // Prefer a short gap before the hard bound for continuous speech.
        if quiet >= Self.silence || (pending.count >= 12 * Self.rate && quiet >= Self.rate / 6) {
            return takeUtterance()
        }
        // With steady background noise a natural gap may never be detected.
        // Prefer the quietest frame near the bound. Carry the exact remainder
        // and its original voice counts, without classifying those frames twice.
        if pending.count >= Self.maxLength - 2 * Self.rate,
           power <= (quietCut?.power ?? .infinity), voiced >= Self.minimumSpeech {
            quietCut = (pending.count, power, voiced)
        }
        if pending.count >= Self.maxLength {
            guard let cut = quietCut, voiced - cut.voiced >= Self.minimumSpeech else { return takeUtterance() }
            let prefix = Window(samples: Array(pending.prefix(cut.end)), commit: true)
            pending.removeFirst(cut.end)
            voiced -= cut.voiced
            // The trailing quiet frames all follow the carried speech.
            quietCut = nil
            nextPreview = Self.previewInterval
            return prefix
        }
        guard pending.count >= nextPreview, voiced >= Self.minimumSpeech else { return nil }
        nextPreview = pending.count + Self.previewInterval
        return Window(samples: pending, commit: false)
    }

    private mutating func takeUtterance() -> Window? {
        defer {
            pending = []
            voiced = 0
            quiet = 0
            quietCut = nil
            nextPreview = Self.previewInterval
        }
        guard voiced >= Self.minimumSpeech else { return nil }
        return Window(samples: pending, commit: true)
    }
}

struct KoASRTranscript {
    private(set) var committed = ""
    private(set) var needsReview = false
    private var preview = ""

    var text: String {
        if committed.isEmpty { return preview }
        return preview.isEmpty ? committed : committed + " " + preview
    }

    /// The decoder sees the entire open utterance each time. Replacing its
    /// preview (instead of appending a delta) lets it correct earlier words.
    mutating func update(_ result: String, commit: Bool) throws {
        let words = result.trimmingCharacters(in: .whitespacesAndNewlines)
        if words.isEmpty {
            // A burst of noise may decode to nothing. Keep listening and retain
            // the confirmed draft, but never send past a possible missing word.
            if commit {
                guard preview.isEmpty else { throw KoASRError.unconfirmed }
                needsReview = true
            }
            return
        }
        preview = words
        if commit {
            committed = text
            preview = ""
        }
    }
}

enum KoASRError: Error {
    case unavailable, conversion, backlog, decode, unconfirmed
}
