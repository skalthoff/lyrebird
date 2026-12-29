import LyrebirdCore
import SwiftUI

/// A cover. Shows the picture's own colour until it has loaded.
struct Artwork: View {
    let id: String?
    let tag: String?
    var blurhash: String?
    let side: CGFloat
    var radius = Radius.small
    var round = false
    /// Hands the picture's colour to whatever surrounds it.
    var onTint: ((Tint?) -> Void)?

    @Environment(AppModel.self) private var app
    @Environment(\.displayScale) private var scale
    @State private var loaded: (url: URL, picture: Picture)?

    var body: some View {
        let url = url
        let picture = loaded.flatMap { $0.url == url ? $0.picture : nil } ?? url.flatMap(ArtworkStore.shared.ready)
        ZStack {
            Rectangle().fill(placeholder)
            if let picture {
                Image(decorative: picture.image, scale: scale)
                    .resizable()
                    .interpolation(.high)
                    .aspectRatio(contentMode: .fill)
                    .transition(.opacity)
            } else if url == nil {
                Image(systemName: round ? "music.microphone" : "music.note")
                    .font(.system(size: side * 0.3))
                    .foregroundStyle(Palette.ink3)
            }
        }
        .frame(width: side, height: side)
        .clipShape(round ? AnyShape(.circle) : AnyShape(.rect(cornerRadius: radius)))
        .task(id: url) {
            guard let url else {
                onTint?(nil)
                return
            }
            guard let picture = await ArtworkStore.shared.picture(url, pixels: pixels), !Task.isCancelled else { return }
            onTint?(picture.tint)
            // A picture that was ready is already on screen.
            withAnimation(loaded == nil && ArtworkStore.shared.ready(url) != nil ? nil : Motion.change) {
                loaded = (url, picture)
            }
        }
        .accessibilityHidden(true)
    }

    /// A few fixed sizes, so that views share downloads.
    private var pixels: Int {
        let wanted = Int(side * scale)
        return [128, 384, 768, 1400].first { $0 >= wanted } ?? 1400
    }

    private var url: URL? {
        guard let id, let tag else { return nil }
        return app.core.imageUrl(id: id, tag: tag, pixels: UInt32(pixels)).flatMap(URL.init(string:))
    }

    private var placeholder: Color {
        blurhash.flatMap(ArtworkStore.tint(blurhash:)).map(Color.init(tint:)) ?? Palette.raised
    }
}

extension Color {
    init(tint: Tint) {
        self.init(.sRGB, red: tint.red, green: tint.green, blue: tint.blue)
    }
}

/// Artwork's colour fading into the page behind a header. The one place the
/// app uses a gradient, and the record picks the colour.
struct TintedHeader: View {
    let tint: Tint?

    var body: some View {
        LinearGradient(
            colors: [tint.map(Color.init(tint:))?.opacity(0.55) ?? Palette.raised, Palette.bg],
            startPoint: .top,
            endPoint: .bottom
        )
        .animation(Motion.artwork, value: tint)
        .ignoresSafeArea()
        .accessibilityHidden(true)
    }
}
