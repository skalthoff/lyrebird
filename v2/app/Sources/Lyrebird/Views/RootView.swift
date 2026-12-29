import Accessibility
import LyrebirdCore
import SwiftUI

struct RootView: View {
    @Environment(AppModel.self) private var app
    @Environment(Navigation.self) private var navigation
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ZStack {
            switch app.phase {
            case .opening: Color.clear
            case .signedOut: SignInView()
            case .ready: LibraryWindow()
            }
            if app.phase == .ready, navigation.showsNowPlaying {
                NowPlayingView()
                    .transition(reduceMotion ? .opacity : .move(edge: .bottom).combined(with: .opacity))
                    .zIndex(1)
            }
        }
        .frame(minWidth: 900, minHeight: 560)
        .background(Palette.bg)
        .preferredColorScheme(.dark)
        .tint(Palette.primary)
        .foregroundStyle(Palette.ink)
        .animation(Motion.entrance, value: navigation.showsNowPlaying)
        .overlay(alignment: .top) { NoticeBanner() }
    }
}

/// Sidebar, page, optional side panel, and the player below all of them.
private struct LibraryWindow: View {
    @Environment(AppModel.self) private var app
    @Environment(Navigation.self) private var navigation

    var body: some View {
        @Bindable var navigation = navigation
        // One above the other. An inset around a split view doesn't reach its
        // columns, so the bar would cover the end of every list.
        VStack(spacing: 0) {
            NavigationSplitView {
                Sidebar()
                    .navigationSplitViewColumnWidth(min: 190, ideal: 220, max: 320)
            } detail: {
                NavigationStack(path: $navigation.path) {
                    Group {
                        if navigation.isSearching {
                            SearchView(text: navigation.search)
                        } else {
                            PlaceView(place: navigation.place)
                        }
                    }
                    .background(Palette.bg)
                    .navigationDestination(for: Page.self) { page in
                        PageView(page: page).background(Palette.bg)
                    }
                }
                .searchable(text: $navigation.search, isPresented: $navigation.searching, prompt: "Songs, albums, artists")
                .inspector(isPresented: Binding { navigation.panel != nil } set: { if !$0 { navigation.panel = nil } }) {
                    SidePanel()
                        .inspectorColumnWidth(min: 280, ideal: 330, max: 440)
                }
            }
            PlayerBar().padding(.top, 8)
        }
    }
}

private struct PlaceView: View {
    let place: Place

    var body: some View {
        switch place {
        case .home: HomeView()
        case .albums: AlbumsView()
        case .artists: ArtistsView()
        case .songs: SongsView()
        case .genres: GenresView()
        case let .playlist(id, name): PlaylistView(id: id, name: name).id(id)
        }
    }
}

private struct PageView: View {
    let page: Page

    var body: some View {
        switch page {
        case let .album(id, _): AlbumView(id: id)
        case let .artist(id, _): ArtistView(id: id)
        case let .genre(name): GenreView(name: name)
        }
    }
}

private struct Sidebar: View {
    @Environment(AppModel.self) private var app
    @Environment(Navigation.self) private var navigation
    @State private var playlists: [Playlist] = []

    var body: some View {
        let selection = Binding<Place?> { navigation.place } set: { if let place = $0 { navigation.go(to: place) } }
        List(selection: selection) {
            Section("Library") {
                ForEach([Place.home, .albums, .artists, .songs, .genres], id: \.self, content: row)
            }
            if !playlists.isEmpty {
                Section("Playlists") {
                    ForEach(playlists, id: \.id) { row(.playlist(id: $0.id, name: $0.name)) }
                }
            }
        }
        .listStyle(.sidebar)
        .safeAreaInset(edge: .bottom) { SyncLabel().padding(12) }
        .task(id: app.libraryVersion) {
            if let new = try? await app.core.playlists() { playlists = new }
        }
    }

    private func row(_ place: Place) -> some View {
        Label(place.title, systemImage: place.icon)
            .font(.figtree(.body, .medium))
            .tag(place)
    }
}

/// One quiet line about the mirror, only while there is something to say.
private struct SyncLabel: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        Group {
            switch app.sync {
            case let .importing(done, total):
                VStack(alignment: .leading, spacing: 6) {
                    ProgressView(value: Double(done), total: Double(max(total, 1)))
                    Text("Reading the library, \(done.formatted()) of \(total.formatted())")
                }
            case let .offline(reason):
                Label("Offline. The library still works.", systemImage: "wifi.slash").help(reason.sentence)
            case .upToDate, .checking, .signedOut:
                EmptyView()
            }
        }
        .font(.figtree(.caption))
        .foregroundStyle(Palette.ink3)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Where this page is, with a way back to each step.
struct Breadcrumbs: View {
    @Environment(Navigation.self) private var navigation

    var body: some View {
        HStack(spacing: 6) {
            Button(navigation.place.title) { navigation.path = [] }
            ForEach(Array(navigation.path.enumerated()), id: \.offset) { index, page in
                Image(systemName: "chevron.compact.right").foregroundStyle(Palette.ink3)
                if index == navigation.path.count - 1 {
                    Text(page.title).foregroundStyle(Palette.ink)
                } else {
                    Button(page.title) { navigation.path = Array(navigation.path.prefix(index + 1)) }
                }
            }
        }
        .buttonStyle(.plain)
        .font(.figtree(.small, .medium))
        .foregroundStyle(Palette.ink2)
        .lineLimit(1)
    }
}

private struct NoticeBanner: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        if let notice = app.notice {
            HStack(spacing: 12) {
                Image(systemName: "exclamationmark.circle").foregroundStyle(Palette.warning)
                Text(notice).font(.figtree(.body, .medium)).textSelection(.enabled)
                Button("Dismiss", systemImage: "xmark") { app.notice = nil }
                    .labelStyle(.iconOnly)
                    .buttonStyle(.plain)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            .glassEffect(.regular, in: .capsule)
            .padding(.top, 12)
            .padding(.horizontal, 40)
            .transition(.move(edge: .top).combined(with: .opacity))
            .task(id: notice) {
                AccessibilityNotification.Announcement(notice).post()
                try? await Task.sleep(for: .seconds(8))
                if !Task.isCancelled { app.notice = nil }
            }
        }
    }
}
