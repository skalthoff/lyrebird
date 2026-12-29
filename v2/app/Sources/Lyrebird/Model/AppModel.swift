import Foundation
import LyrebirdCore
import Observation

/// Who is signed in, and what has changed. Screens read their own data from
/// `core`; nothing here holds a list.
@Observable
final class AppModel {
    enum Phase: Equatable {
        case opening, signedOut, ready
    }

    private(set) var phase = Phase.opening
    private(set) var userName = ""
    private(set) var sync = SyncState.checking
    /// On its own, because `sync` changes with every page of an import.
    private(set) var isOffline = false
    /// Goes up when lists have to be read again.
    private(set) var libraryVersion = 0
    /// Goes up when the output devices change.
    private(set) var devicesVersion = 0
    /// Shown once, then cleared.
    var notice: String?

    let core: MusicCore
    let player: PlayerModel
    let navigation = Navigation()

    @ObservationIgnored private var listener: Task<Void, Never>?
    @ObservationIgnored private var bump: Task<Void, Never>?
    @ObservationIgnored private var lastBump: ContinuousClock.Instant?
    @ObservationIgnored private var lastLook: ContinuousClock.Instant?

    init() throws {
        let relay = EventRelay()
        core = try MusicCore(config: .thisMac(), listener: relay)
        player = PlayerModel(core: core)
        player.onFailure = { [weak self] in self?.notice = $0.localizedDescription }
        listener = Task { [weak self] in
            for await event in relay.events {
                self?.handle(event)
            }
        }
    }

    /// Goes straight to the library when there is an account in the Keychain.
    /// The library is local, so this doesn't wait for the server.
    func start() async {
        guard phase == .opening else { return }
        guard let account = Keychain.account() else {
            phase = .signedOut
            return
        }
        await open(account)
    }

    func signIn(address: String, user: String, password: String) async throws {
        let account = try await core.signIn(address: address, user: user, password: password)
        try Keychain.save(account)
        await open(account)
    }

    func signOut() async {
        // Forget the token first: the server may be out of reach.
        Keychain.clear()
        phase = .signedOut
        navigation.reset()
        player.stop()
        try? await core.signOut()
    }

    /// Picks up what changed while the Mac slept or the app was hidden, in
    /// case the server's own message about it was missed.
    func becameActive() {
        guard phase == .ready, lastLook.map({ $0.duration(to: .now) > .seconds(60) }) ?? true else { return }
        lastLook = .now
        core.refresh()
    }

    private func open(_ account: Account) async {
        do {
            try await core.open(account: account)
            userName = account.userName
            phase = .ready
            lastLook = .now
            syncChanged()
            player.start()
        } catch {
            notice = error.localizedDescription
            phase = .signedOut
        }
    }

    private func handle(_ event: CoreEvent) {
        switch event {
        case .nowPlaying, .playState: player.refresh()
        case .queue: player.queueChanged()
        case .library, .userData: listsChanged()
        case .devices:
            devicesVersion += 1
            player.refreshSignal()
        case .sync: syncChanged()
        case let .failed(reason): notice = reason.sentence
        }
    }

    private func syncChanged() {
        sync = core.syncState()
        let offline = if case .offline = sync { true } else { false }
        if isOffline != offline { isOffline = offline }
        if case .signedOut = sync, phase == .ready {
            notice = "Your sign-in has ended. Sign in again."
            Task { await signOut() }
        }
    }

    /// A single change shows at once. An import reports every page, and reading
    /// lists again for each would keep the disk busy for nothing.
    private func listsChanged() {
        guard bump == nil else { return }
        bump = Task {
            if let lastBump {
                let wait = Duration.milliseconds(600) - lastBump.duration(to: .now)
                if wait > .zero { try? await Task.sleep(for: wait) }
            }
            bump = nil
            lastBump = .now
            libraryVersion += 1
            player.refresh()
        }
    }

    /// Runs something the listener asked for, and says so when it fails.
    func attempt(_ work: @escaping () async throws -> Void) {
        Task {
            do {
                try await work()
            } catch {
                notice = error.localizedDescription
            }
        }
    }

    /// `track` is what the listener saw at `start`, in case the list has
    /// changed since it was drawn.
    func play(_ source: Source, start: Int = 0, track: String? = nil, shuffle: Bool? = nil) {
        attempt { [core] in
            try await core.play(source: source, start: UInt32(start), track: track, shuffle: shuffle)
        }
    }

    func enqueue(_ source: Source, next: Bool) {
        attempt { [core] in _ = try await core.enqueue(source: source, next: next) }
    }

    func setFavorite(_ id: String, _ favorite: Bool) {
        attempt { [core] in try await core.setFavorite(id: id, favorite: favorite) }
    }
}

// The core's messages are written for people. The generated type would show
// the name of its case instead.
nonisolated extension LyrebirdError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .SignedOut: "Your sign-in has ended. Sign in again."
        case .BadCredentials: "The user name or password is wrong."
        case let .Unreachable(reason), let .Failed(reason): reason.sentence
        }
    }
}

extension String {
    /// "it broke" becomes "It broke."
    nonisolated var sentence: String {
        let first = prefix(1).uppercased() + dropFirst()
        return first.hasSuffix(".") || first.isEmpty ? first : first + "."
    }
}

/// Carries events from the core's threads to the main actor, in order.
nonisolated final class EventRelay: Listener, Sendable {
    let events: AsyncStream<CoreEvent>
    private let out: AsyncStream<CoreEvent>.Continuation

    init() {
        (events, out) = AsyncStream.makeStream()
    }

    func onEvent(event: CoreEvent) {
        out.yield(event)
    }
}

extension Config {
    /// Where this app keeps its files.
    static func thisMac() throws -> Config {
        let files = FileManager.default
        let data = try files.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
        let cache = try files.url(for: .cachesDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
        let key = "deviceId"
        let deviceId = UserDefaults.standard.string(forKey: key) ?? UUID().uuidString
        UserDefaults.standard.set(deviceId, forKey: key)
        return Config(
            dataDir: data.appending(path: "Lyrebird 2").path(percentEncoded: false),
            cacheDir: cache.appending(path: "Lyrebird 2").path(percentEncoded: false),
            cacheBytes: 50_000_000_000,
            deviceId: deviceId,
            // The Mac's own name often holds its owner's.
            deviceName: "Mac"
        )
    }
}
