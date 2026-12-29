import LyrebirdCore
import SwiftUI

struct AlbumView: View {
    let id: String

    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    @State private var page: AlbumPage?
    @State private var similar: [Album] = []
    @State private var tint: Tint?
    @State private var missing = false

    var body: some View {
        ScrollView {
            if let page {
                VStack(alignment: .leading, spacing: 28) {
                    header(page)
                    tracks(page)
                    if !similar.isEmpty {
                        Shelf(title: "Goes with this", albums: similar)
                    }
                }
                .padding(.bottom, 32)
            } else if missing {
                ContentUnavailableView("This album is gone", systemImage: "square.stack", description: Text("It is no longer in the library."))
                    .padding(.top, 120)
            }
        }
        .background(alignment: .top) { TintedHeader(tint: tint).frame(height: 420) }
        .task(id: "\(id) \(app.libraryVersion)") {
            let new = try? await app.core.album(id: id)
            page = new ?? page
            missing = new == nil && page == nil
        }
        .task(id: id) {
            similar = (try? await app.core.similarAlbums(album: id, limit: 12)) ?? []
        }
    }

    private func header(_ page: AlbumPage) -> some View {
        let album = page.album
        return PageHeader {
            Artwork(id: album.id, tag: album.imageTag, blurhash: album.blurhash, side: $0 ? 140 : 240, radius: Radius.large) { tint = $0 }
                .shadow(color: .black.opacity(0.4), radius: 24, y: 12)
        } words: {
            Breadcrumbs()
            Text(album.title)
                .font(.figtree(album.title.count > 28 ? .display : .hero, .display))
                .lineLimit(3)
                .minimumScaleFactor(0.6)
                .textSelection(.enabled)
            ArtistLinks(artists: album.artists)
                .font(.figtree(.title, .semibold))
            Text(facts(page))
                .font(.figtree(.body))
                .foregroundStyle(Palette.ink2)
            PlayButtons(source: .album(id: album.id)) {
                FavoriteButton(id: album.id, isOn: album.favorite)
                    .font(.system(size: 18))
            }
            .padding(.top, 6)
        }
    }

    /// Year, length and format: what the sleeve would say.
    private func facts(_ page: AlbumPage) -> String {
        let length = page.tracks.reduce(0) { $0 + $1.durationMs }
        let formats = Set(page.tracks.map(\.quality))
        return [
            page.album.year.map(String.init),
            Format.count(UInt64(page.tracks.count), "song", "songs"),
            Format.length(length),
            formats.count == 1 ? formats.first : formats.isEmpty ? nil : "Mixed formats",
            page.album.genres.first,
        ]
        .compactMap(\.self).filter { !$0.isEmpty }.joined(separator: "  ·  ")
    }

    private func tracks(_ page: AlbumPage) -> some View {
        let discs = Set(page.tracks.compactMap(\.disc)).count > 1
        return LazyVStack(alignment: .leading, spacing: 0) {
            ForEach(Array(page.tracks.enumerated()), id: \.offset) { index, track in
                if discs, index == 0 || page.tracks[index - 1].disc != track.disc {
                    Eyebrow("Disc \(track.disc ?? 1)")
                        .padding(.horizontal, 12)
                        .padding(.top, index == 0 ? 0 : 20)
                        .padding(.bottom, 8)
                }
                TrackRow(track: track, album: page.album, isCurrent: player.track?.id == track.id) {
                    app.play(.album(id: page.album.id), start: index, track: track.id, shuffle: false)
                }
            }
        }
        .padding(.horizontal, 20)
    }
}

/// A picture with words beside it, or below it when the page is narrow.
struct PageHeader<Cover: View, Words: View>: View {
    /// Given true for the narrow page.
    @ViewBuilder let cover: (Bool) -> Cover
    @ViewBuilder let words: Words

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(alignment: .bottom, spacing: 28) {
                cover(false)
                // The ideal width decides, and a long title's own is one line.
                VStack(alignment: .leading, spacing: 10) { words }
                    .frame(minWidth: 340, idealWidth: 340, maxWidth: .infinity, alignment: .leading)
            }
            VStack(alignment: .leading, spacing: 20) {
                cover(true)
                VStack(alignment: .leading, spacing: 10) { words }
            }
        }
        .padding(.horizontal, 32)
        .padding(.top, 28)
    }
}

/// Play and Shuffle, the same everywhere they appear.
struct PlayButtons<Extra: View>: View {
    let source: Source
    @ViewBuilder let extra: Extra
    @Environment(AppModel.self) private var app

    var body: some View {
        ViewThatFits(in: .horizontal) {
            row
            row.labelStyle(.iconOnly)
        }
        .controlSize(.large)
        .font(.figtree(.body, .semibold))
    }

    private var row: some View {
        HStack(spacing: 12) {
            Button("Play", systemImage: "play.fill") { app.play(source, shuffle: false) }
                .buttonStyle(.glassProminent)
            Button("Shuffle", systemImage: "shuffle") { app.play(source, shuffle: true) }
                .buttonStyle(.glass)
            extra
        }
        .fixedSize()
    }
}

extension PlayButtons where Extra == EmptyView {
    init(source: Source) {
        self.init(source: source) { EmptyView() }
    }
}

struct TrackRow: View {
    let track: Track
    /// Set on the album's own page, where its name and artist go without
    /// saying.
    var album: Album?
    let isCurrent: Bool
    let play: () -> Void

    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    @Environment(Navigation.self) private var navigation
    @State private var hovering = false
    @FocusState private var focused: Bool

    var body: some View {
        HStack(spacing: 14) {
            Group {
                if isCurrent {
                    Image(systemName: player.isPlaying ? "speaker.wave.2.fill" : "speaker.fill")
                        .foregroundStyle(Palette.primary)
                } else if hovering {
                    Image(systemName: "play.fill")
                } else if album != nil {
                    Text(track.number.map(String.init) ?? "").foregroundStyle(Palette.ink2)
                } else {
                    Artwork(id: track.pictureId, tag: track.imageTag, side: 36)
                }
            }
            .font(.figtree(.body, .medium).monospacedDigit())
            .frame(width: 36, height: 36)
            VStack(alignment: .leading, spacing: 2) {
                Text(track.title)
                    .font(.figtree(.body, .medium))
                    .foregroundStyle(isCurrent ? Palette.primary : Palette.ink)
                if album == nil || track.artists != album?.artists {
                    ArtistLinks(artists: track.artists).font(.figtree(.small)).foregroundStyle(Palette.ink2)
                }
            }
            .lineLimit(1)
            Spacer(minLength: 12)
            if hovering || track.favorite {
                FavoriteButton(id: track.id, isOn: track.favorite)
            }
            Text(Format.time(track.durationMs))
                .font(.figtree(.small).monospacedDigit())
                .foregroundStyle(Palette.ink2)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 4)
        .background(hovering || focused ? Palette.surface : .clear, in: .rect(cornerRadius: Radius.medium))
        .contentShape(.rect)
        .onHover { hovering = $0 }
        .onTapGesture(count: 2, perform: play)
        .focusable()
        .focusEffectDisabled()
        .focused($focused)
        .onKeyPress(.return) {
            play()
            return .handled
        }
        .contextMenu {
            Button("Play", action: play)
            Button("Play Next") { app.enqueue(.tracks(ids: [track.id]), next: true) }
            Button("Add to Queue") { app.enqueue(.tracks(ids: [track.id]), next: false) }
            Button("Start a Mix") { app.play(.mix(id: track.id)) }
            Divider()
            if album == nil, let id = track.albumId {
                Button("Go to Album") { navigation.open(.album(id: id, title: track.album)) }
            }
            ForEach(Array(track.artists.enumerated()), id: \.offset) { _, artist in
                if artist.id != nil { Button("Go to \(artist.name)") { navigation.open(artist) } }
            }
            Button(track.favorite ? "Remove from Favourites" : "Add to Favourites") {
                app.setFavorite(track.id, !track.favorite)
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isButton)
        .accessibilityAction(.default, play)
    }
}

/// A row of albums that scrolls sideways.
struct Shelf: View {
    let title: String
    let albums: [Album]
    var more: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text(title).font(.figtree(.heading, .bold))
                Spacer()
                if let more {
                    Button("See All", action: more)
                        .buttonStyle(.plain)
                        .font(.figtree(.body, .medium))
                        .foregroundStyle(Palette.primary)
                }
            }
            .padding(.horizontal, 32)
            ScrollView(.horizontal) {
                LazyHStack(alignment: .top, spacing: 20) {
                    ForEach(albums, id: \.id) { AlbumTile(album: $0, side: 168) }
                }
                .scrollTargetLayout()
                .padding(.horizontal, 32)
            }
            .scrollTargetBehavior(.viewAligned)
            .scrollIndicators(.hidden)
        }
    }
}
