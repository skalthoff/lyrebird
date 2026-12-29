import LyrebirdCore
import SwiftUI

/// Every album, however many there are.
struct AlbumsView: View {
    @AppStorage("albums.sort") private var sort = Order.added
    @State private var favorites = false
    @State private var lossless = false
    @State private var hiRes = false

    enum Order: String, CaseIterable, Identifiable {
        case added, name, artist, year, lastPlayed

        var id: Self { self }

        var title: String {
            switch self {
            case .added: "Recently Added"
            case .name: "Title"
            case .artist: "Artist"
            case .year: "Year"
            case .lastPlayed: "Recently Played"
            }
        }

        var sort: LibrarySort {
            switch self {
            case .added: .added
            case .name: .name
            case .artist: .artist
            case .year: .year
            case .lastPlayed: .lastPlayed
            }
        }

        var descending: Bool {
            self == .added || self == .year || self == .lastPlayed
        }
    }

    var body: some View {
        let filter = LibraryFilter(favorites: favorites, lossless: lossless, hiRes: hiRes)
        AlbumList(query: LibraryQuery(sort: sort.sort, descending: sort.descending, filter: filter), title: "Albums")
            .toolbar {
                ToolbarItemGroup {
                    Picker("Sort", selection: $sort) {
                        ForEach(Order.allCases) { Text($0.title).tag($0) }
                    }
                    Menu("Filter", systemImage: "line.3.horizontal.decrease") {
                        Toggle("Favourites", isOn: $favorites)
                        Toggle("Lossless", isOn: $lossless)
                        Toggle("Hi-Res", isOn: $hiRes)
                    }
                }
            }
    }
}

/// A grid over one query, with an A–Z rail when it is sorted by name.
struct AlbumList: View {
    let query: LibraryQuery
    let title: String

    @Environment(AppModel.self) private var app
    /// The grid on screen, which stays there until the next one is read.
    @State private var shown: (query: LibraryQuery, albums: Windowed<Album>, letters: [LetterStart])?

    private struct Key: Hashable {
        let query: LibraryQuery
        let version: Int
    }

    var body: some View {
        Group {
            if let shown {
                if shown.albums.count == 0 {
                    ContentUnavailableView("No albums here", systemImage: "square.stack", description: Text("Try fewer filters."))
                } else {
                    // A new order starts at the top.
                    Grid(albums: shown.albums, letters: shown.letters, title: title).id(shown.query)
                }
            } else {
                Color.clear
            }
        }
        .task(id: Key(query: query, version: app.libraryVersion)) {
            await load()
        }
    }

    private func load() async {
        let (core, query) = (app.core, query)
        let list = shown.flatMap { $0.query == query ? $0.albums : nil } ?? Windowed(
            count: { Int(try await core.count(kind: .album, filter: query.filter)) },
            fetch: { try await core.albums(query: query, offset: UInt64($0), limit: UInt32($1)) }
        )
        await list.reload()
        let byName = query.sort == .name && !query.descending
        let letters = byName ? (try? await core.sections(kind: .album, filter: query.filter)) ?? [] : []
        if !Task.isCancelled { shown = (query, list, letters) }
    }

    private struct Grid: View {
        let albums: Windowed<Album>
        let letters: [LetterStart]
        let title: String

        @Environment(Navigation.self) private var navigation
        @Environment(\.accessibilityReduceMotion) private var reduceMotion
        @State private var position = ScrollPosition()
        @State private var selected: Int?
        @FocusState private var focused: Bool

        private static let gap: CGFloat = 20
        private static let caption: CGFloat = 46
        private static let header: CGFloat = 76

        var body: some View {
            GeometryReader { space in
                let columns = max(2, Int((space.size.width - 40) / 196))
                let side = floor((space.size.width - 48 - Self.gap * CGFloat(columns - 1)) / CGFloat(columns))
                let rowHeight = side + Self.caption + Self.gap
                ScrollView {
                    header.frame(height: Self.header)
                    LazyVGrid(
                        columns: Array(repeating: GridItem(.fixed(side), spacing: Self.gap), count: columns),
                        spacing: Self.gap
                    ) {
                        ForEach(0..<albums.count, id: \.self) { index in
                            AlbumTile(album: albums[index], side: side, isSelected: focused && selected == index)
                                .frame(height: side + Self.caption, alignment: .top)
                        }
                    }
                    .padding(.horizontal, 24)
                    .padding(.bottom, 24)
                }
                .scrollPosition($position)
                // The letters take its place.
                .scrollIndicators(letters.isEmpty ? .automatic : .never)
                .focusable()
                .focusEffectDisabled()
                .focused($focused)
                .onMoveCommand { move($0, columns: columns, rowHeight: rowHeight, page: space.size.height) }
                .onKeyPress(.return) {
                    guard let selected, let album = albums[selected] else { return .ignored }
                    navigation.open(.album(id: album.id, title: album.title))
                    return .handled
                }
                .overlay(alignment: .trailing) {
                    if !letters.isEmpty {
                        LetterRail(letters: letters) { offset in
                            // Every row has the same height, so any place in the
                            // list can be reached without laying out the rest.
                            position.scrollTo(y: Self.header + CGFloat(Int(offset) / columns) * rowHeight)
                        }
                    }
                }
            }
        }

        private var header: some View {
            HStack(alignment: .firstTextBaseline, spacing: 14) {
                Text(title).font(.figtree(.display, .display))
                Text(albums.count.formatted()).font(.figtree(.lead, .medium)).foregroundStyle(Palette.ink3)
                Spacer()
            }
            .padding(.horizontal, 24)
        }

        private func move(_ direction: MoveCommandDirection, columns: Int, rowHeight: CGFloat, page: CGFloat) {
            guard let current = selected else {
                selected = 0
                return
            }
            let step = switch direction {
            case .left: -1
            case .right: 1
            case .up: -columns
            case .down: columns
            @unknown default: 0
            }
            let next = current + step
            guard next >= 0, next < albums.count else { return }
            selected = next
            let top = Self.header + CGFloat(next / columns) * rowHeight
            withAnimation(reduceMotion ? nil : Motion.change) {
                position.scrollTo(y: max(0, top - (page - rowHeight) / 2))
            }
        }
    }
}

struct AlbumTile: View {
    let album: Album?
    let side: CGFloat
    var isSelected = false

    @Environment(AppModel.self) private var app
    @Environment(Navigation.self) private var navigation
    @State private var hovering = false

    var body: some View {
        if let album {
            VStack(alignment: .leading, spacing: 8) {
                Button { navigation.open(.album(id: album.id, title: album.title)) } label: {
                    Artwork(id: album.id, tag: album.imageTag, blurhash: album.blurhash, side: side, radius: Radius.medium)
                        .overlay {
                            RoundedRectangle(cornerRadius: Radius.medium)
                                .strokeBorder(isSelected ? Palette.primary : .clear, lineWidth: 3)
                        }
                }
                .buttonStyle(.plain)
                .accessibilityLabel("\(album.title), \(album.artists.names)")
                .overlay(alignment: .bottomTrailing) {
                    if hovering {
                        Button("Play \(album.title)", systemImage: "play.fill") { app.play(.album(id: album.id), shuffle: false) }
                            .labelStyle(.iconOnly)
                            .buttonStyle(.glass)
                            .buttonBorderShape(.circle)
                            .controlSize(.large)
                            .padding(8)
                            .transition(.opacity)
                    }
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text(album.title).font(.figtree(.body, .semibold))
                    ArtistLinks(artists: album.artists).font(.figtree(.small)).foregroundStyle(Palette.ink2)
                }
                .lineLimit(1)
            }
            .frame(width: side, alignment: .leading)
            .onHover { over in withAnimation(Motion.hover) { hovering = over } }
            .contextMenu { AlbumMenu(album: album) }
        } else {
            RoundedRectangle(cornerRadius: Radius.medium)
                .fill(Palette.raised)
                .frame(width: side, height: side)
        }
    }
}

struct AlbumMenu: View {
    let album: Album
    @Environment(AppModel.self) private var app
    @Environment(Navigation.self) private var navigation

    var body: some View {
        Button("Play") { app.play(.album(id: album.id), shuffle: false) }
        Button("Shuffle") { app.play(.album(id: album.id), shuffle: true) }
        Button("Play Next") { app.enqueue(.album(id: album.id), next: true) }
        Button("Add to Queue") { app.enqueue(.album(id: album.id), next: false) }
        Button("Start a Mix") { app.play(.mix(id: album.id)) }
        Divider()
        ForEach(Array(album.artists.enumerated()), id: \.offset) { _, artist in
            if artist.id != nil { Button("Go to \(artist.name)") { navigation.open(artist) } }
        }
        Button(album.favorite ? "Remove from Favourites" : "Add to Favourites") {
            app.setFavorite(album.id, !album.favorite)
        }
    }
}

/// Press or drag along the letters to jump.
struct LetterRail: View {
    let letters: [LetterStart]
    let jump: (UInt64) -> Void
    @State private var last: Int?

    var body: some View {
        GeometryReader { space in
            let step = min(18, space.size.height / CGFloat(max(letters.count, 1)))
            VStack(spacing: 0) {
                ForEach(Array(letters.enumerated()), id: \.offset) { index, start in
                    Text(start.letter)
                        .font(.figtree(.caption, .bold))
                        .foregroundStyle(last == index ? Palette.ink : Palette.ink3)
                        .frame(width: 22, height: step)
                }
            }
            .contentShape(.rect)
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { drag in
                        let index = min(max(0, Int(drag.location.y / max(step, 1))), letters.count - 1)
                        guard index != last, letters.indices.contains(index) else { return }
                        last = index
                        jump(letters[index].offset)
                    }
                    .onEnded { _ in last = nil }
            )
            .frame(maxHeight: .infinity)
        }
        .frame(width: 22)
        .padding(.trailing, 2)
        // The list's own keyboard navigation does this job for VoiceOver.
        .accessibilityHidden(true)
    }
}
