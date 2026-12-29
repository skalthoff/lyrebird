import Foundation
import LyrebirdCore
import Observation

/// What is playing. Each part changes on its own, so a view that shows the
/// title isn't redrawn because the time moved. The time isn't stored at all:
/// views that show it ask `positionMs()` while they are drawn.
@Observable
final class PlayerModel {
    private(set) var track: Track?
    private(set) var entry: UInt64?
    private(set) var status = PlayStatus.stopped
    private(set) var durationMs: UInt64 = 0
    private(set) var shuffle = false
    private(set) var repeatMode = RepeatMode.off
    private(set) var underruns: UInt64 = 0
    private(set) var signal: SignalPath?
    private(set) var dongle: DongleStatus?
    private(set) var settings: SoundSettings
    /// Goes up with every change, a seek included. Views that show the time
    /// read it, because a seek while paused changes nothing else they see.
    private(set) var version = 0

    let queue: Windowed<QueueRow>
    /// Position of the current track in the whole queue.
    private(set) var queueIndex: Int?

    @ObservationIgnored let core: MusicCore
    @ObservationIgnored var onFailure: (Error) -> Void = { _ in }
    @ObservationIgnored private var mediaKeys: MediaKeys?
    @ObservationIgnored private var saving: Task<Void, Never>?
    @ObservationIgnored private var reading: Task<Void, Never>?

    var isPlaying: Bool {
        status == .playing || status == .buffering
    }

    init(core: MusicCore) {
        self.core = core
        settings = core.settings()
        queue = Windowed(
            pageSize: 50,
            pagesKept: 200,
            count: { Int(try await core.queue(offset: 0, limit: 0).total) },
            fetch: { offset, limit in
                try await core.queue(offset: UInt32(offset), limit: UInt32(limit)).rows
            }
        )
    }

    func start() {
        mediaKeys = MediaKeys(player: self)
        refresh()
        queueChanged()
    }

    func stop() {
        mediaKeys = nil
        track = nil
        entry = nil
        status = .stopped
        signal = nil
    }

    func positionMs() -> UInt64 {
        core.playback()?.positionMs ?? 0
    }

    func refresh() {
        guard let now = core.playback() else { return }
        let changedTrack = now.entry != entry || now.track != track
        if changedTrack {
            track = now.track
            entry = now.entry
        }
        if status != now.status { status = now.status }
        if durationMs != now.durationMs { durationMs = now.durationMs }
        if shuffle != now.shuffle { shuffle = now.shuffle }
        if repeatMode != now.repeat { repeatMode = now.repeat }
        if underruns != now.underruns { underruns = now.underruns }
        version += 1
        mediaKeys?.show(now)
        refreshSignal()
    }

    func refreshSignal() {
        Task {
            let path = try? await core.signalPath()
            if signal != path { signal = path }
            let radio = core.dongleStatus()
            if dongle != radio { dongle = radio }
        }
    }

    func queueChanged() {
        reading?.cancel()
        reading = Task {
            let page = try? await core.queue(offset: 0, limit: 0)
            // The rows first, or the marker moves while the old ones are shown.
            await queue.reload()
            if !Task.isCancelled { queueIndex = page?.current.map(Int.init) }
        }
        refresh()
    }

    func toggle() {
        core.toggle()
    }

    func seek(toMs position: UInt64) {
        core.seek(positionMs: min(position, durationMs))
    }

    func skip(seconds: Int) {
        let to = Int64(positionMs()) + Int64(seconds) * 1000
        seek(toMs: UInt64(max(0, to)))
    }

    func toggleShuffle() {
        core.setShuffle(on: !shuffle)
    }

    func cycleRepeat() {
        let next: RepeatMode = switch repeatMode {
        case .off: .all
        case .all: .one
        case .one: .off
        }
        core.setRepeat(repeat: next)
    }

    /// Shown at once and saved shortly after, so dragging a slider doesn't
    /// write a file for every step.
    func update(_ settings: SoundSettings) {
        self.settings = settings
        saving?.cancel()
        saving = Task {
            try? await Task.sleep(for: .milliseconds(60))
            guard !Task.isCancelled else { return }
            do {
                try await core.setSettings(settings: settings)
            } catch {
                onFailure(error)
            }
            refreshSignal()
        }
    }
}
