import LyrebirdCore
import SwiftUI

struct SidePanel: View {
    @Environment(Navigation.self) private var navigation

    var body: some View {
        VStack(spacing: 0) {
            Picker("Panel", selection: Binding { navigation.panel ?? .queue } set: { navigation.panel = $0 }) {
                ForEach(Panel.allCases) { Text($0.title).tag($0) }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .padding(12)
            switch navigation.panel ?? .queue {
            case .queue: QueuePanel()
            case .lyrics: LyricsPanel(size: .lead)
            case .signal: SignalPanel()
            }
        }
        .frame(maxHeight: .infinity, alignment: .top)
    }
}

/// The real queue, in the order it will play.
struct QueuePanel: View {
    @Environment(PlayerModel.self) private var player
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    /// Places in the queue, not entries: a row that isn't loaded has no entry.
    @State private var selection: Set<Int> = []
    @State private var more = 0

    /// A queue can hold the whole library, and a List may build every row it
    /// is given.
    private var shown: Range<Int> {
        let (count, current) = (player.queue.count, player.queueIndex ?? 0)
        return max(0, min(current, count) - 50 - more)..<min(count, current + 500 + more)
    }

    var body: some View {
        let shown = shown
        if player.queue.count == 0 {
            ContentUnavailableView("The queue is empty", systemImage: "list.bullet", description: Text("Play an album, or add songs from their menu."))
        } else {
            ScrollViewReader { scroll in
                List(selection: $selection) {
                    if shown.lowerBound > 0 { showMore("Show Earlier Songs") }
                    ForEach(shown, id: \.self) { index in
                        QueueLine(rows: player.queue, index: index, current: player.queueIndex)
                            .listRowSeparator(.hidden)
                    }
                    .onMove { from, to in
                        move(IndexSet(from.map { $0 + shown.lowerBound }), to + shown.lowerBound)
                    }
                    if shown.upperBound < player.queue.count { showMore("Show More Songs") }
                }
                .listStyle(.plain)
                .scrollContentBackground(.hidden)
                .onDeleteCommand { remove(selection) }
                .contextMenu(forSelectionType: Int.self) { places in
                    Button("Remove") { remove(places) }
                } primaryAction: { places in
                    withEntries(places) { if let entry = $0.first { player.core.jump(entry: entry) } }
                }
                .onAppear { show(player.queueIndex, scroll) }
                .onChange(of: player.queueIndex) {
                    withAnimation(reduceMotion ? nil : Motion.change) { show(player.queueIndex, scroll) }
                }
            }
            HStack {
                Text(Format.count(UInt64(player.queue.count), "song", "songs"))
                    .font(.figtree(.small))
                    .foregroundStyle(Palette.ink3)
                Spacer()
                Button("Clear Upcoming") { player.core.clearUpcoming() }
                    .buttonStyle(.plain)
                    .font(.figtree(.small, .medium))
                    .foregroundStyle(Palette.primary)
            }
            .padding(12)
        }
    }

    private func show(_ index: Int?, _ scroll: ScrollViewProxy) {
        if let index { scroll.scrollTo(index, anchor: .center) }
    }

    private func showMore(_ title: String) -> some View {
        Button(title) { more += 500 }
            .buttonStyle(.plain)
            .font(.figtree(.small, .medium))
            .foregroundStyle(Palette.primary)
            .listRowSeparator(.hidden)
            .selectionDisabled()
    }

    private func remove(_ places: Set<Int>) {
        withEntries(places) { player.core.removeFromQueue(entries: $0) }
        selection = []
    }

    private func move(_ from: IndexSet, _ to: Int) {
        // Nil is the end of the queue.
        withEntries(to < player.queue.count ? [to] : []) { target in
            withEntries(Set(from)) { moved in
                for entry in moved where entry != target.first {
                    player.core.moveInQueue(entry: entry, before: target.first)
                }
            }
        }
    }

    private func withEntries(_ places: Set<Int>, _ act: @escaping ([UInt64]) -> Void) {
        Task {
            guard let rows = try? await player.queue.items(at: IndexSet(places)) else { return }
            act(rows.map(\.entry))
        }
    }
}

private struct QueueLine: View {
    let rows: Windowed<QueueRow>
    let index: Int
    let current: Int?

    var body: some View {
        // Looked up here and not by the list, so that a row that is only made
        // and never drawn reads nothing.
        let row = rows[index]
        let isCurrent = index == current
        HStack(spacing: 10) {
            Artwork(id: row?.track?.pictureId, tag: row?.track?.imageTag, side: 36)
            VStack(alignment: .leading, spacing: 2) {
                Text(row?.track?.title ?? (row == nil ? "…" : "No longer in the library"))
                    .font(.figtree(.body, isCurrent ? .bold : .medium))
                    .foregroundStyle(isCurrent ? Palette.primary : Palette.ink)
                Text(row?.track?.artists.names ?? "").font(.figtree(.small)).foregroundStyle(Palette.ink2)
            }
            .lineLimit(1)
            Spacer(minLength: 4)
            if row?.byHand == true {
                Image(systemName: "hand.point.up.left").foregroundStyle(Palette.ink3).help("You added this")
            }
        }
        .opacity(current.map { index < $0 } == true ? 0.7 : 1)
        .accessibilityElement(children: .combine)
    }
}

/// Follows the song when the lyrics are timed. Click a line to go there.
struct LyricsPanel: View {
    let size: TypeSize
    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var found: (track: String, lines: Result<[LyricLine], Error>)?
    @State private var line: Int?
    @State private var attempt = 0

    private struct Key: Hashable {
        let track: String?
        /// They come from the server, so a failure is worth another try when
        /// the connection returns.
        let offline: Bool
        let attempt: Int
    }

    var body: some View {
        let track = player.track
        Group {
            if track?.hasLyrics != true {
                ContentUnavailableView("No lyrics", systemImage: "quote.bubble")
            } else if let found, found.track == track?.id {
                switch found.lines {
                case let .success(lines) where lines.isEmpty:
                    ContentUnavailableView("No lyrics", systemImage: "quote.bubble")
                case let .success(lines):
                    text(lines)
                case let .failure(error):
                    ContentUnavailableView {
                        Label("The lyrics didn’t load", systemImage: "quote.bubble")
                    } description: {
                        Text(error.localizedDescription)
                    } actions: {
                        Button("Try Again") { attempt += 1 }
                    }
                }
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task(id: Key(track: track?.id, offline: app.isOffline, attempt: attempt)) {
            guard let track, track.hasLyrics else { return }
            if let found, found.track == track.id, case .success = found.lines { return }
            let new: Result<[LyricLine], Error>
            do {
                new = try await .success(player.core.lyrics(track: track.id) ?? [])
            } catch {
                new = .failure(error)
            }
            guard !Task.isCancelled else { return }
            found = (track.id, new)
            line = nil
        }
    }

    private func text(_ lines: [LyricLine]) -> some View {
        let timed = lines.contains { $0.startMs != nil }
        return ScrollViewReader { scroll in
            ScrollView {
                VStack(alignment: .leading, spacing: size == .lead ? 12 : 22) {
                    ForEach(Array(lines.enumerated()), id: \.offset) { index, lyric in
                        Text(lyric.text.isEmpty ? " " : lyric.text)
                            .font(.figtree(size, .semibold))
                            .foregroundStyle(!timed || line == index ? Palette.ink : Palette.ink3)
                            .fixedSize(horizontal: false, vertical: true)
                            .id(index)
                            .onTapGesture { if let start = lyric.startMs { player.seek(toMs: start) } }
                            .accessibilityAddTraits(lyric.startMs == nil ? [] : .isButton)
                    }
                }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .scrollIndicators(.never)
            .background {
                if timed {
                    TimelineView(.animation(minimumInterval: 0.1, paused: player.status != .playing)) { _ in
                        let _ = player.version
                        let now = Self.line(at: player.positionMs(), delay: delay, in: lines)
                        Color.clear.onChange(of: now, initial: true) { line = now }
                    }
                }
            }
            .onChange(of: line) {
                guard let line else { return }
                withAnimation(reduceMotion ? nil : Motion.artwork) { scroll.scrollTo(line, anchor: .center) }
            }
        }
    }

    /// What the radio link adds after the delay macOS knows about.
    private var delay: UInt64 {
        UInt64(player.signal?.device?.extraLatencyMs ?? 0)
    }

    nonisolated static func line(at position: UInt64, delay: UInt64, in lines: [LyricLine]) -> Int? {
        let heard = position > delay ? position - delay : 0
        return lines.lastIndex { $0.startMs.map { $0 <= heard } ?? false }
    }
}
