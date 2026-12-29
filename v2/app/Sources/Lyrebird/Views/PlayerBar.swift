import LyrebirdCore
import SwiftUI

struct PlayerBar: View {
    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    @Environment(Navigation.self) private var navigation

    var body: some View {
        HStack(spacing: 20) {
            nowPlaying
                .frame(minWidth: 180, maxWidth: .infinity, alignment: .leading)
            VStack(spacing: 6) {
                Transport(size: .small)
                Scrubber()
            }
            .frame(minWidth: 260, idealWidth: 420, maxWidth: 520)
            HStack(spacing: 14) {
                SignalBadge { navigation.toggle(.signal) }
                ForEach(Panel.allCases.filter { $0 != .signal }) { panel in
                    Button(panel.title, systemImage: panel.icon) { navigation.toggle(panel) }
                        .foregroundStyle(navigation.panel == panel ? Palette.primary : Palette.ink2)
                        .help(panel.title)
                }
            }
            .labelStyle(.iconOnly)
            .buttonStyle(.plain)
            .font(.system(size: 15, weight: .medium))
            .frame(minWidth: 180, maxWidth: .infinity, alignment: .trailing)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .glassEffect(.regular, in: .rect(cornerRadius: Radius.panel))
        .padding(.horizontal, 12)
        .padding(.bottom, 12)
        .disabled(player.track == nil)
    }

    @ViewBuilder private var nowPlaying: some View {
        if let track = player.track {
            HStack(spacing: 12) {
                Button { navigation.showsNowPlaying = true } label: {
                    Artwork(id: track.pictureId, tag: track.imageTag, side: 48)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Show Now Playing")
                VStack(alignment: .leading, spacing: 2) {
                    Button(track.title) {
                        if let id = track.albumId { navigation.open(.album(id: id, title: track.album)) }
                    }
                    .font(.figtree(.body, .semibold))
                    ArtistLinks(artists: track.artists)
                        .font(.figtree(.small))
                        .foregroundStyle(Palette.ink2)
                }
                .buttonStyle(.plain)
                .lineLimit(1)
                FavoriteButton(id: track.id, isOn: track.favorite)
            }
        } else {
            Text("Nothing playing")
                .font(.figtree(.body, .medium))
                .foregroundStyle(Palette.ink3)
        }
    }
}

struct Transport: View {
    enum Size {
        case small, large
    }

    let size: Size
    @Environment(PlayerModel.self) private var player

    var body: some View {
        let big: CGFloat = size == .large ? 40 : 26
        let side: CGFloat = size == .large ? 22 : 15
        HStack(spacing: size == .large ? 32 : 20) {
            Button("Shuffle", systemImage: "shuffle") { player.toggleShuffle() }
                .foregroundStyle(player.shuffle ? Palette.primary : Palette.ink3)
                .font(.system(size: side * 0.85, weight: .semibold))
                .accessibilityValue(player.shuffle ? "On" : "Off")
            Button("Previous", systemImage: "backward.fill") { player.core.skipPrevious() }
                .font(.system(size: side))
            Button(player.isPlaying ? "Pause" : "Play", systemImage: player.isPlaying ? "pause.fill" : "play.fill") {
                player.toggle()
            }
            .font(.system(size: big))
            .frame(width: big * 1.2, height: big)
            .contentTransition(.symbolEffect(.replace))
            .opacity(player.status == .buffering ? 0.5 : 1)
            Button("Next", systemImage: "forward.fill") { player.core.skipNext() }
                .font(.system(size: side))
            Button("Repeat", systemImage: player.repeatMode == .one ? "repeat.1" : "repeat") { player.cycleRepeat() }
                .foregroundStyle(player.repeatMode == .off ? Palette.ink3 : Palette.primary)
                .font(.system(size: side * 0.85, weight: .semibold))
                .accessibilityValue(player.repeatMode == .off ? "Off" : player.repeatMode == .all ? "All" : "One")
        }
        .labelStyle(.iconOnly)
        .buttonStyle(.plain)
    }
}

/// The only view that redraws while a track plays. It stops with the music.
struct Scrubber: View {
    @Environment(PlayerModel.self) private var player
    @State private var dragging: Double?
    @State private var hovering = false

    var body: some View {
        TimelineView(.animation(minimumInterval: 0.25, paused: player.status != .playing)) { _ in
            let _ = player.version
            let position = player.positionMs()
            let length = max(player.durationMs, 1)
            let share = dragging ?? min(1, Double(position) / Double(length))
            HStack(spacing: 10) {
                Text(Format.time(dragging.map { UInt64($0 * Double(length)) } ?? position))
                    .frame(minWidth: 40, alignment: .trailing)
                track(share)
                Text(Format.time(player.durationMs))
                    .frame(minWidth: 40, alignment: .leading)
            }
            .font(.figtree(.caption, .medium).monospacedDigit())
            .foregroundStyle(Palette.ink3)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("Position")
            .accessibilityValue("\(Format.time(position)) of \(Format.time(player.durationMs))")
            .accessibilityAdjustableAction { direction in
                player.skip(seconds: direction == .increment ? 10 : -10)
            }
        }
    }

    private func track(_ share: Double) -> some View {
        GeometryReader { space in
            let width = space.size.width
            ZStack(alignment: .leading) {
                Capsule().fill(Palette.surfaceHover)
                Capsule().fill(Palette.ink).frame(width: max(0, width * share))
            }
            .frame(height: hovering || dragging != nil ? 6 : 4)
            .frame(maxHeight: .infinity)
            .contentShape(.rect)
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { dragging = min(1, max(0, $0.location.x / max(width, 1))) }
                    .onEnded { _ in
                        if let share = dragging {
                            player.seek(toMs: UInt64(share * Double(player.durationMs)))
                        }
                        dragging = nil
                    }
            )
        }
        .frame(height: 16)
        .onHover { hovering = $0 }
        .animation(Motion.hover, value: hovering)
    }
}

struct FavoriteButton: View {
    let id: String
    let isOn: Bool
    @Environment(AppModel.self) private var app

    var body: some View {
        Button(isOn ? "Remove from Favourites" : "Add to Favourites", systemImage: isOn ? "heart.fill" : "heart") {
            app.setFavorite(id, !isOn)
        }
        .labelStyle(.iconOnly)
        .buttonStyle(.plain)
        .foregroundStyle(isOn ? Palette.accent : Palette.ink3)
        .contentTransition(.symbolEffect(.replace))
    }
}

/// Each name leads to its own page.
struct ArtistLinks: View {
    let artists: [ArtistLink]
    @Environment(Navigation.self) private var navigation

    var body: some View {
        HStack(spacing: 0) {
            ForEach(Array(artists.enumerated()), id: \.offset) { index, artist in
                if index > 0 { Text(", ") }
                Button(artist.name) { navigation.open(artist) }
                    .buttonStyle(.plain)
                    .disabled(artist.id == nil)
            }
        }
        .lineLimit(1)
        .accessibilityElement(children: .combine)
    }
}
