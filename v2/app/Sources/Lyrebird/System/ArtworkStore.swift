import CoreGraphics
import Foundation
import ImageIO

/// A decoded picture and the colour it gives its surroundings.
nonisolated struct Picture: @unchecked Sendable {
    // CGImage never changes after it is made.
    let image: CGImage
    let tint: Tint?
}

nonisolated struct Tint: Equatable, Sendable {
    let red, green, blue: Double
}

/// Loads artwork at the size it is shown, decoded off the main thread. The
/// server puts a version tag in each address, so nothing is ever stale and
/// everything can be kept on disk.
actor ArtworkStore {
    static let shared = ArtworkStore()

    // NSCache locks itself.
    private nonisolated(unsafe) let memory = NSCache<NSURL, Box>()
    private var running: [URL: Task<Picture?, Never>] = [:]
    private let session: URLSession

    private final class Box: Sendable {
        let picture: Picture

        init(_ picture: Picture) {
            self.picture = picture
        }
    }

    private init() {
        memory.totalCostLimit = 96 << 20
        let config = URLSessionConfiguration.default
        let folder = URL.cachesDirectory.appending(path: "Lyrebird 2/artwork")
        config.urlCache = URLCache(memoryCapacity: 0, diskCapacity: 2 << 30, directory: folder)
        config.requestCachePolicy = .returnCacheDataElseLoad
        config.httpMaximumConnectionsPerHost = 8
        session = URLSession(configuration: config)
    }

    /// Without waiting, so a tile that scrolls back in never blinks.
    nonisolated func ready(_ url: URL) -> Picture? {
        memory.object(forKey: url as NSURL)?.picture
    }

    func picture(_ url: URL, pixels: Int) async -> Picture? {
        if let ready = ready(url) { return ready }
        if let task = running[url] { return await task.value }
        let task = Task { [session] () -> Picture? in
            guard let (data, response) = try? await session.data(from: url),
                  (response as? HTTPURLResponse)?.statusCode == 200
            else { return nil }
            return await Self.decode(data, pixels: pixels)
        }
        running[url] = task
        let picture = await task.value
        running[url] = nil
        if let picture {
            let cost = picture.image.bytesPerRow * picture.image.height
            memory.setObject(Box(picture), forKey: url as NSURL, cost: cost)
        }
        return picture
    }

    @concurrent
    private static func decode(_ data: Data, pixels: Int) async -> Picture? {
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceThumbnailMaxPixelSize: pixels,
        ]
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
        else { return nil }
        return Picture(image: image, tint: tint(of: image))
    }

    /// The most colourful part of the picture rather than its average, which
    /// is nearly always brown.
    nonisolated static func tint(of image: CGImage) -> Tint? {
        let side = 16
        var pixels = [UInt8](repeating: 0, count: side * side * 4)
        let drawn = pixels.withUnsafeMutableBytes { buffer in
            guard let space = CGColorSpace(name: CGColorSpace.sRGB),
                  let context = CGContext(
                      data: buffer.baseAddress, width: side, height: side, bitsPerComponent: 8,
                      bytesPerRow: side * 4, space: space,
                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
                  )
            else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: side, height: side))
            return true
        }
        guard drawn else { return nil }
        var (red, green, blue, total) = (0.0, 0.0, 0.0, 0.0)
        for i in stride(from: 0, to: pixels.count, by: 4) {
            let (r, g, b) = (Double(pixels[i]) / 255, Double(pixels[i + 1]) / 255, Double(pixels[i + 2]) / 255)
            let (high, low) = (max(r, g, b), min(r, g, b))
            // A little weight for every pixel keeps grey covers grey.
            let weight = 0.02 + (high - low) * high
            red += r * weight
            green += g * weight
            blue += b * weight
            total += weight
        }
        return Tint(red: red / total, green: green / total, blue: blue / total)
    }

    /// The average colour a BlurHash starts with: something to show before
    /// the first byte of the picture arrives.
    nonisolated static func tint(blurhash: String) -> Tint? {
        let digits = Array("0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz#$%*+,-.:;=?@[]^_{|}~")
        let text = Array(blurhash)
        guard text.count >= 6 else { return nil }
        var value = 0
        for character in text[2..<6] {
            guard let digit = digits.firstIndex(of: character) else { return nil }
            value = value * 83 + digit
        }
        guard value <= 0xFFFFFF else { return nil }
        return Tint(
            red: Double(value >> 16) / 255,
            green: Double(value >> 8 & 0xFF) / 255,
            blue: Double(value & 0xFF) / 255
        )
    }
}
