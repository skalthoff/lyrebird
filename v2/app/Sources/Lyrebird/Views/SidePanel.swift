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
    @State private var selection: Set<UInt64> = []

    var body: some View {
        if player.queue.count == 0 {
            ContentUnavailableView("The queue is empty", systemImage: "list.bullet", description: Text("Play an album, or add songs from their menu."))
        } else {
            ScrollViewReader { scroll in
                List(selection: $selection) {
                    ForEach(0..<player.queue.count, id: \.self) { index in
                        QueueLine(row: player.queue[index], index: index, current: player.queueIndex)
                            .id(index)
                            .listRowSeparator(.hidden)
                            .tag(player.queue[index]?.entry ?? 0)
                    }
                    .onMove(perform: move)
                }
                .listStyle(.plain)
                .scrollContentBackground(.hidden)
                .onDeleteCommand { remove(selection) }
                .contextMenu(forSelectionType: UInt64.self) { entries in
                    Button("Remove") { remove(entries) }
                } primaryAction: { entries in
                    if let entry = entries.first { player.core.jump(entry: entry) }
                }
                .onAppear { show(player.queueIndex, scroll) }
                .onChange(of: player.queueIndex) { withAnimation(Motion.change) { show(player.queueIndex, scroll) } }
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

    private func remove(_ entries: Set<UInt64>) {
        player.core.removeFromQueue(entries: Array(entries))
        selection = []
    }

    private func move(_ from: IndexSet, _ to: Int) {
        let before = to < player.queue.count ? player.queue[to]?.entry : nil
        for index in from {
            if let entry = player.queue[index]?.entry, entry != before {
                player.core.moveInQueue(entry: entry, before: before)
            }
        }
    }
}

private struct QueueLine: View {
    let row: QueueRow?
    let index: Int
    let current: Int?

    var body: some View {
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
        .opacity(current.map { index < $0 } == true ? 0.45 : 1)
        .accessibilityElement(children: .combine)
    }
}

/// Follows the song when the lyrics are timed. Click a line to go there.
struct LyricsPanel: View {
    let size: TypeSize
    @Environment(PlayerModel.self) private var player
    @State private var lines: [LyricLine]?
    @State private var loadedFor: String?
    @State private var line: Int?

    var body: some View {
        Group {
            if player.track?.hasLyrics != true {
                ContentUnavailableView("No lyrics", systemImage: "quote.bubble")
            } else if let lines, loadedFor == player.track?.id {
                if lines.isEmpty {
                    ContentUnavailableView("No lyrics", systemImage: "quote.bubble")
                } else {
                    text(lines)
                }
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task(id: player.track?.id) {
            guard let track = player.track, track.hasLyrics else { return }
            let new = try? await player.core.lyrics(track: track.id)
            guard !Task.isCancelled else { return }
            lines = new ?? []
            loadedFor = track.id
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
                        let now = Self.line(at: player.positionMs(), delay: delay, in: lines)
                        Color.clear.onChange(of: now, initial: true) { line = now }
                    }
                }
            }
            .onChange(of: line) {
                if let line { withAnimation(Motion.artwork) { scroll.scrollTo(line, anchor: .center) } }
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
