import Foundation
import LyrebirdCore
import Observation

/// What the sidebar offers.
enum Place: Hashable {
    case home, albums, artists, songs, genres
    case playlist(id: String, name: String)

    var title: String {
        switch self {
        case .home: "Home"
        case .albums: "Albums"
        case .artists: "Artists"
        case .songs: "Songs"
        case .genres: "Genres"
        case let .playlist(_, name): name
        }
    }

    var icon: String {
        switch self {
        case .home: "house"
        case .albums: "square.stack"
        case .artists: "music.microphone"
        case .songs: "music.note"
        case .genres: "guitars"
        case .playlist: "music.note.list"
        }
    }
}

/// A page opened from a place. It carries its title, so breadcrumbs don't
/// have to look anything up.
enum Page: Hashable {
    case album(id: String, title: String)
    case artist(id: String, name: String)
    case genre(name: String)

    var title: String {
        switch self {
        case let .album(_, title): title
        case let .artist(_, name): name
        case let .genre(name): name
        }
    }
}

enum Panel: String, CaseIterable, Identifiable {
    case queue, lyrics, signal

    var id: Self { self }

    var title: String {
        switch self {
        case .queue: "Queue"
        case .lyrics: "Lyrics"
        case .signal: "Signal"
        }
    }

    var icon: String {
        switch self {
        case .queue: "list.bullet"
        case .lyrics: "quote.bubble"
        case .signal: "waveform.path"
        }
    }
}

@Observable
final class Navigation {
    var place = Place.home {
        didSet { path = [] }
    }
    var path: [Page] = []
    var panel: Panel?
    /// Results take the place's place, so anything on top of it has to go.
    var search = "" {
        didSet {
            guard isSearching else { return }
            path = []
            showsNowPlaying = false
        }
    }

    /// Spaces alone find nothing.
    var isSearching: Bool {
        !search.trimmingCharacters(in: .whitespaces).isEmpty
    }

    /// The search field has the keyboard.
    var searching = false
    var showsNowPlaying = false

    func open(_ page: Page) {
        search = ""
        searching = false
        showsNowPlaying = false
        if path.last != page {
            path.append(page)
        }
    }

    func open(_ artist: ArtistLink) {
        if let id = artist.id {
            open(.artist(id: id, name: artist.name))
        }
    }

    func go(to place: Place) {
        search = ""
        searching = false
        showsNowPlaying = false
        self.place = place
    }

    /// For the next one to sign in.
    func reset() {
        go(to: .home)
        panel = nil
    }

    func back() {
        if showsNowPlaying {
            showsNowPlaying = false
        } else if !path.isEmpty {
            path.removeLast()
        }
    }

    func toggle(_ panel: Panel) {
        self.panel = self.panel == panel ? nil : panel
    }
}
