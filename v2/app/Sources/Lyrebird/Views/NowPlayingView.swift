import LyrebirdCore
import SwiftUI

/// The whole window for one record. Black, not dark grey, so that an OLED
/// panel turns those pixels off and the cover is the only light in the room.
struct NowPlayingView: View {
    @Environment(PlayerModel.self) private var player
    @Environment(Navigation.self) private var navigation
    @State private var tint: Tint?
    @State private var showsSignal = false
    @FocusState private var focused: Bool

    var body: some View {
        GeometryReader { space in
            let side = min(space.size.height * 0.62, space.size.width * 0.42)
            let lyrics = player.track?.hasLyrics == true && space.size.width > 900
            HStack(spacing: 64) {
                if let track = player.track {
                    VStack(alignment: .leading, spacing: 24) {
                        Artwork(id: track.pictureId, tag: track.imageTag, side: side, radius: Radius.large) { tint = $0 }
                            .shadow(color: glow.opacity(0.35), radius: 80)
                            .id(track.pictureId)
                            .transition(.opacity)
                        VStack(alignment: .leading, spacing: 6) {
                            Text(track.title)
                                .font(.figtree(.display, .display))
                                .lineLimit(2)
                                .minimumScaleFactor(0.7)
                            HStack(spacing: 14) {
                                ArtistLinks(artists: track.artists)
                                    .font(.figtree(.title, .medium))
                                    .foregroundStyle(Palette.ink2)
                                Spacer()
                                FavoriteButton(id: track.id, isOn: track.favorite).font(.system(size: 18))
                                // The side panel is behind this page.
                                SignalBadge { showsSignal.toggle() }
                                    .popover(isPresented: $showsSignal) {
                                        SignalPanel().frame(width: 330, height: 440)
                                    }
                            }
                        }
                        Scrubber()
                        Transport(size: .large).frame(maxWidth: .infinity)
                    }
                    .frame(width: side)
                    if lyrics {
                        LyricsPanel(size: .heading)
                            .frame(maxWidth: 560)
                            .mask {
                                LinearGradient(
                                    stops: [.init(color: .clear, location: 0), .init(color: .black, location: 0.15),
                                            .init(color: .black, location: 0.85), .init(color: .clear, location: 1)],
                                    startPoint: .top, endPoint: .bottom
                                )
                            }
                    }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .padding(40)
        .background(.black)
        .overlay(alignment: .topTrailing) {
            Button("Close", systemImage: "chevron.down") { navigation.showsNowPlaying = false }
                .labelStyle(.iconOnly)
                .buttonStyle(.glass)
                .buttonBorderShape(.circle)
                .controlSize(.large)
                .padding(20)
        }
        .animation(Motion.artwork, value: player.track?.pictureId)
        .animation(Motion.artwork, value: tint)
        // Takes the keyboard off the page behind, where Return would play the
        // selected song, and lets Escape reach this one.
        .focusable()
        .focusEffectDisabled()
        .focused($focused)
        .onAppear { focused = true }
        .onExitCommand { navigation.showsNowPlaying = false }
        .accessibilityAddTraits(.isModal)
    }

    private var glow: Color {
        tint.map(Color.init(tint:)) ?? .clear
    }
}
