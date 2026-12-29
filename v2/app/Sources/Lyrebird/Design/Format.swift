import Foundation
import LyrebirdCore

nonisolated enum Format {
    static func time(_ ms: UInt64) -> String {
        let seconds = Int(ms / 1000)
        let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60)
        return h > 0 ? String(format: "%d:%02d:%02d", h, m, s) : String(format: "%d:%02d", m, s)
    }

    /// "1 hr 12 min", for a whole record.
    static func length(_ ms: UInt64) -> String {
        let minutes = Int((ms + 30000) / 60000)
        return minutes < 60 ? "\(minutes) min" : "\(minutes / 60) hr \(minutes % 60) min"
    }

    /// 44100 is "44.1", 96000 is "96".
    static func kilohertz(_ rate: UInt32) -> String {
        rate % 1000 == 0 ? "\(rate / 1000)" : String(format: "%.1f", Double(rate) / 1000)
    }

    /// "24/96", the way records are labelled, or the rate alone for a lossy
    /// file, which has no depth.
    static func quality(bits: UInt8?, rate: UInt32) -> String {
        guard rate > 0 else { return "" }
        return bits.map { "\($0)/\(kilohertz(rate))" } ?? "\(kilohertz(rate)) kHz"
    }

    static func count(_ n: UInt64, _ one: String, _ many: String) -> String {
        "\(n.formatted()) \(n == 1 ? one : many)"
    }
}

extension [ArtistLink] {
    nonisolated var names: String {
        map(\.name).joined(separator: ", ")
    }
}

extension Track {
    /// The picture belongs to the album when there is one.
    nonisolated var pictureId: String {
        albumId ?? id
    }

    nonisolated var quality: String {
        let numbers = Format.quality(bits: bits, rate: sampleRate)
        return numbers.isEmpty ? codec : "\(codec) \(numbers)"
    }
}
