import LyrebirdCore
import SwiftUI

struct HomeView: View {
    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    @Environment(Navigation.self) private var navigation
    @AppStorage("albums.sort") private var sort = AlbumsView.Order.added
    @State private var added: [Album] = []
    @State private var played: [Album] = []
    @State private var songs: [Track] = []
    @State private var loaded = false

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 36) {
                Text("Home").font(.figtree(.display, .display)).padding(.horizontal, 32)
                if !played.isEmpty {
                    Shelf(title: "Back to these", albums: played) { open(.lastPlayed) }
                }
                if !added.isEmpty {
                    Shelf(title: "Just added", albums: added) { open(.added) }
                }
                if !songs.isEmpty {
                    VStack(alignment: .leading, spacing: 10) {
                        Text("Played most").font(.figtree(.heading, .bold)).padding(.horizontal, 12)
                        ForEach(Array(songs.enumerated()), id: \.element.id) { index, track in
                            TrackRow(track: track, isCurrent: player.track?.id == track.id) {
                                app.play(.tracks(ids: songs.map(\.id)), start: index, track: track.id, shuffle: false)
                            }
                        }
                    }
                    .padding(.horizontal, 20)
                }
                if loaded, added.isEmpty, played.isEmpty {
                    ContentUnavailableView(
                        "Nothing here yet",
                        systemImage: "music.note.house",
                        description: Text("Your library appears as it is read from the server.")
                    )
                }
            }
            .padding(.vertical, 28)
        }
        .task(id: app.libraryVersion) { await load() }
    }

    private func open(_ order: AlbumsView.Order) {
        sort = order
        navigation.go(to: .albums)
    }

    private func load() async {
        let everything = LibraryFilter()
        async let new = app.core.albums(query: .init(sort: .added, descending: true, filter: everything), offset: 0, limit: 24)
        async let recent = app.core.albums(query: .init(sort: .lastPlayed, descending: true, filter: everything), offset: 0, limit: 24)
        async let most = app.core.tracks(query: .init(sort: .playCount, descending: true, filter: everything), offset: 0, limit: 10)
        // One at a time, so one that fails doesn't empty the page.
        if let new = try? await new { added = new }
        if let recent = try? await recent { played = recent.filter { $0.playCount > 0 } }
        if let most = try? await most { songs = most.filter { $0.playCount > 0 } }
        loaded = true
    }
}

struct SongsView: View {
    @State private var sort: (LibrarySort, Bool) = (.name, false)
    @State private var favorites = false
    @State private var lossless = false
    @State private var hiRes = false

    var body: some View {
        let filter = LibraryFilter(favorites: favorites, lossless: lossless, hiRes: hiRes)
        SongList(query: LibraryQuery(sort: sort.0, descending: sort.1, filter: filter), sort: $sort)
            .toolbar {
                Menu("Filter", systemImage: "line.3.horizontal.decrease") {
                    Toggle("Favourites", isOn: $favorites)
                    Toggle("Lossless", isOn: $lossless)
                    Toggle("Hi-Res", isOn: $hiRes)
                }
            }
    }
}

struct SongList: View {
    let query: LibraryQuery
    var title = "Songs"
    @Binding var sort: (LibrarySort, Bool)

    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    /// The list on screen, which stays there until the next one is read.
    @State private var shown: (query: LibraryQuery, rows: Windowed<TrackTable.Row>)?

    private struct Key: Hashable {
        let query: LibraryQuery
        let version: Int
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .center, spacing: 14) {
                Text(title).font(.figtree(.display, .display)).lineLimit(1)
                Text((shown?.rows.count ?? 0).formatted()).font(.figtree(.lead, .medium)).foregroundStyle(Palette.ink3)
                Spacer()
                PlayButtons(source: .library(query: query))
            }
            .padding(.horizontal, 24)
            .padding(.top, 20)
            if let shown {
                TrackTable(
                    rows: shown.rows,
                    columns: [.title, .artist, .album, .year, .plays, .quality, .time],
                    sort: $sort,
                    playing: player.track?.id,
                    isPlaying: player.isPlaying
                ) { app.play(.library(query: shown.query), start: $0, track: $1, shuffle: false) }
            } else {
                Spacer()
            }
        }
        .task(id: Key(query: query, version: app.libraryVersion)) { await load() }
    }

    private func load() async {
        let (core, query) = (app.core, query)
        let list = shown.flatMap { $0.query == query ? $0.rows : nil } ?? Windowed(
            pageSize: 200,
            count: { Int(try await core.count(kind: .track, filter: query.filter)) },
            fetch: { offset, limit in
                try await core.tracks(query: query, offset: UInt64(offset), limit: UInt32(limit))
                    .map { TrackTable.Row(id: $0.id, track: $0) }
            }
        )
        await list.reload()
        if !Task.isCancelled { shown = (query, list) }
    }
}

struct ArtistsView: View {
    @Environment(AppModel.self) private var app
    @Environment(Navigation.self) private var navigation
    @State private var shown: (favorites: Bool, artists: Windowed<Artist>, letters: [LetterStart])?
    @State private var favorites = false
    @State private var position = ScrollPosition()

    private static let rowHeight: CGFloat = 60
    private static let header: CGFloat = 76

    var body: some View {
        let letters = shown?.letters ?? []
        ScrollView {
            HStack(alignment: .firstTextBaseline, spacing: 14) {
                Text("Artists").font(.figtree(.display, .display))
                Text((shown?.artists.count ?? 0).formatted()).font(.figtree(.lead, .medium)).foregroundStyle(Palette.ink3)
                Spacer()
            }
            .frame(height: Self.header)
            .padding(.horizontal, 24)
            if let artists = shown?.artists {
                LazyVStack(spacing: 0) {
                    ForEach(0..<artists.count, id: \.self) { index in
                        row(artists[index]).frame(height: Self.rowHeight)
                    }
                }
                .padding(.horizontal, 12)
                .padding(.bottom, 24)
            }
        }
        .scrollPosition($position)
        // The letters take its place.
        .scrollIndicators(letters.isEmpty ? .automatic : .never)
        .overlay(alignment: .trailing) {
            if !letters.isEmpty {
                LetterRail(letters: letters) { position.scrollTo(y: Self.header + CGFloat($0) * Self.rowHeight) }
            }
        }
        .toolbar { Toggle("Favourites", systemImage: "heart", isOn: $favorites) }
        .task(id: "\(favorites) \(app.libraryVersion)") { await load() }
        .onChange(of: favorites) { position.scrollTo(edge: .top) }
    }

    @ViewBuilder private func row(_ artist: Artist?) -> some View {
        if let artist {
            Button { navigation.open(.artist(id: artist.id, name: artist.name)) } label: {
                HStack(spacing: 14) {
                    Artwork(id: artist.id, tag: artist.imageTag, blurhash: artist.blurhash, side: 44, round: true)
                    Text(artist.name).font(.figtree(.lead, .medium)).lineLimit(1)
                    Spacer()
                    if artist.favorite { Image(systemName: "heart.fill").foregroundStyle(Palette.accent) }
                }
                .padding(.horizontal, 12)
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .contextMenu {
                Button("Play") { app.play(.artist(id: artist.id), shuffle: false) }
                Button("Shuffle") { app.play(.artist(id: artist.id), shuffle: true) }
                Button("Start a Mix") { app.play(.mix(id: artist.id)) }
                Button(artist.favorite ? "Remove from Favourites" : "Add to Favourites") {
                    app.setFavorite(artist.id, !artist.favorite)
                }
            }
        } else {
            Color.clear
        }
    }

    private func load() async {
        let (core, favorites) = (app.core, favorites)
        let query = LibraryQuery(sort: .name, descending: false, filter: LibraryFilter(favorites: favorites))
        let list = shown.flatMap { $0.favorites == favorites ? $0.artists : nil } ?? Windowed(
            count: { Int(try await core.count(kind: .artist, filter: query.filter)) },
            fetch: { try await core.artists(query: query, offset: UInt64($0), limit: UInt32($1)) }
        )
        await list.reload()
        let letters = (try? await core.sections(kind: .artist, filter: query.filter)) ?? []
        if !Task.isCancelled { shown = (favorites, list, letters) }
    }
}

struct ArtistView: View {
    let id: String

    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    @State private var page: ArtistPage?
    @State private var tint: Tint?

    var body: some View {
        ScrollView {
            if let page {
                VStack(alignment: .leading, spacing: 32) {
                    PageHeader {
                        Artwork(id: page.artist.id, tag: page.artist.imageTag, blurhash: page.artist.blurhash, side: $0 ? 120 : 200, round: true) { tint = $0 }
                    } words: {
                        Breadcrumbs()
                        Text(page.artist.name)
                            .font(.figtree(.hero, .display))
                            .lineLimit(2)
                            .minimumScaleFactor(0.5)
                        PlayButtons(source: .artist(id: id)) {
                            Button("Mix", systemImage: "wand.and.sparkles") { app.play(.mix(id: id)) }
                                .buttonStyle(.glass)
                            FavoriteButton(id: id, isOn: page.artist.favorite).font(.system(size: 18))
                        }
                    }
                    let most = page.mostPlayed.filter { $0.playCount > 0 }
                    if !most.isEmpty {
                        VStack(alignment: .leading, spacing: 10) {
                            Text("You play these most").font(.figtree(.heading, .bold)).padding(.horizontal, 12)
                            ForEach(Array(most.prefix(5).enumerated()), id: \.element.id) { index, track in
                                TrackRow(track: track, isCurrent: player.track?.id == track.id) {
                                    app.play(.tracks(ids: most.map(\.id)), start: index, track: track.id, shuffle: false)
                                }
                            }
                        }
                        .padding(.horizontal, 20)
                    }
                    VStack(alignment: .leading, spacing: 14) {
                        Text("Records").font(.figtree(.heading, .bold))
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 168), spacing: 20, alignment: .top)], alignment: .leading, spacing: 24) {
                            ForEach(page.albums, id: \.id) { AlbumTile(album: $0, side: 168) }
                        }
                    }
                    .padding(.horizontal, 32)
                }
                .padding(.bottom, 32)
            }
        }
        .background(alignment: .top) { TintedHeader(tint: tint).frame(height: 380) }
        .task(id: "\(id) \(app.libraryVersion)") {
            if let new = try? await app.core.artist(id: id) { page = new }
        }
    }
}

struct GenresView: View {
    @Environment(AppModel.self) private var app
    @Environment(Navigation.self) private var navigation
    @State private var genres: [Genre] = []

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                Text("Genres").font(.figtree(.display, .display))
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 200), spacing: 12)], spacing: 12) {
                    ForEach(genres, id: \.name) { genre in
                        Button { navigation.open(.genre(name: genre.name)) } label: {
                            HStack {
                                Text(genre.name).font(.figtree(.lead, .semibold)).lineLimit(1)
                                Spacer()
                                Text(genre.tracks.formatted()).font(.figtree(.small)).foregroundStyle(Palette.ink3)
                            }
                            .padding(14)
                            .background(Palette.surface, in: .rect(cornerRadius: Radius.medium))
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
            .padding(24)
        }
        .task(id: app.libraryVersion) {
            if let new = try? await app.core.genres() { genres = new }
        }
    }
}

struct GenreView: View {
    let name: String
    @State private var showsSongs = false
    @State private var sort: (LibrarySort, Bool) = (.artist, false)

    var body: some View {
        let filter = LibraryFilter(genre: name)
        VStack(alignment: .leading, spacing: 0) {
            Breadcrumbs().padding(.horizontal, 24).padding(.top, 16)
            if showsSongs {
                SongList(query: LibraryQuery(sort: sort.0, descending: sort.1, filter: filter), title: name, sort: $sort)
            } else {
                AlbumList(query: LibraryQuery(sort: .artist, descending: false, filter: filter), title: name)
            }
        }
        .toolbar {
            Picker("Show", selection: $showsSongs) {
                Text("Albums").tag(false)
                Text("Songs").tag(true)
            }
            .pickerStyle(.segmented)
        }
    }
}

struct PlaylistView: View {
    let id: String
    let name: String

    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    @State private var rows: Windowed<TrackTable.Row>?
    @State private var songs = Songs()
    @State private var length: UInt64 = 0

    /// A playlist is short enough to hold, and its order is its own.
    private final class Songs {
        var all: [TrackTable.Row] = []

        func page(_ offset: Int, _ limit: Int) -> [TrackTable.Row] {
            Array(all.dropFirst(offset).prefix(limit))
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 14) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(name).font(.figtree(.display, .display)).lineLimit(1)
                    if let rows {
                        Text("\(Format.count(UInt64(rows.count), "song", "songs"))  ·  \(Format.length(length))")
                            .font(.figtree(.body))
                            .foregroundStyle(Palette.ink2)
                    }
                }
                Spacer()
                PlayButtons(source: .playlist(id: id))
            }
            .padding(.horizontal, 24)
            .padding(.top, 20)
            if let rows {
                TrackTable(rows: rows, playing: player.track?.id, isPlaying: player.isPlaying) {
                    app.play(.playlist(id: id), start: $0, track: $1, shuffle: false)
                }
            } else {
                Spacer()
            }
        }
        .task(id: app.libraryVersion) { await load() }
    }

    private func load() async {
        guard let entries = try? await app.core.playlistTracks(id: id), !Task.isCancelled else { return }
        length = entries.reduce(0) { $0 + $1.track.durationMs }
        songs.all = entries.map { TrackTable.Row(id: $0.track.id, track: $0.track) }
        // The same list every time, so the table keeps its place.
        let list = rows ?? Windowed(
            pageSize: 200,
            count: { [songs] in await songs.all.count },
            fetch: { [songs] offset, limit in await songs.page(offset, limit) }
        )
        await list.reload()
        rows = list
    }
}

struct SearchView: View {
    let text: String

    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    @Environment(Navigation.self) private var navigation
    @State private var found: SearchResults?

    var body: some View {
        ScrollView {
            if let found {
                if found.tracks.isEmpty, found.albums.isEmpty, found.artists.isEmpty, found.playlists.isEmpty {
                    ContentUnavailableView.search(text: text).padding(.top, 100)
                } else {
                    results(found)
                }
            }
        }
        // The library answers within a frame or two, so every keystroke gets
        // its own answer. A newer one cancels this.
        .task(id: "\(text) \(app.libraryVersion)") {
            let new = try? await app.core.search(text: text, limit: 30)
            if !Task.isCancelled, let new { found = new }
        }
    }

    private func results(_ found: SearchResults) -> some View {
        VStack(alignment: .leading, spacing: 32) {
            if !found.artists.isEmpty {
                VStack(alignment: .leading, spacing: 14) {
                    Text("Artists").font(.figtree(.heading, .bold)).padding(.horizontal, 32)
                    ScrollView(.horizontal) {
                        HStack(spacing: 20) {
                            ForEach(found.artists, id: \.id) { artist in
                                Button { navigation.open(.artist(id: artist.id, name: artist.name)) } label: {
                                    VStack(spacing: 8) {
                                        Artwork(id: artist.id, tag: artist.imageTag, blurhash: artist.blurhash, side: 104, round: true)
                                        Text(artist.name).font(.figtree(.body, .medium)).lineLimit(1).frame(width: 110)
                                    }
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        .padding(.horizontal, 32)
                    }
                    .scrollIndicators(.hidden)
                }
            }
            if !found.albums.isEmpty { Shelf(title: "Albums", albums: found.albums) }
            if !found.playlists.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Playlists").font(.figtree(.heading, .bold))
                    ForEach(found.playlists, id: \.id) { playlist in
                        Button(playlist.name, systemImage: "music.note.list") {
                            navigation.go(to: .playlist(id: playlist.id, name: playlist.name))
                        }
                        .buttonStyle(.plain)
                        .font(.figtree(.lead, .medium))
                    }
                }
                .padding(.horizontal, 32)
            }
            if !found.tracks.isEmpty {
                VStack(alignment: .leading, spacing: 10) {
                    Text("Songs").font(.figtree(.heading, .bold)).padding(.horizontal, 12)
                    ForEach(Array(found.tracks.enumerated()), id: \.element.id) { index, track in
                        TrackRow(track: track, isCurrent: player.track?.id == track.id) {
                            app.play(.tracks(ids: found.tracks.map(\.id)), start: index, track: track.id, shuffle: false)
                        }
                    }
                }
                .padding(.horizontal, 20)
            }
        }
        .padding(.vertical, 28)
    }
}
