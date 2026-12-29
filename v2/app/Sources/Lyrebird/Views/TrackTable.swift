import AppKit
import CoreText
import LyrebirdCore
import SwiftUI

/// Songs in columns, of any number. An AppKit table, because it recycles its
/// rows: 160,000 songs cost the same as forty, and selection, type-ahead and
/// the keyboard work as they do everywhere on the Mac.
struct TrackTable: NSViewRepresentable {
    struct Row {
        let id: String
        let track: Track
    }

    enum Column: String, CaseIterable {
        case number, title, artist, album, year, plays, quality, time

        var title: String {
            switch self {
            case .number: "#"
            case .title: "Title"
            case .artist: "Artist"
            case .album: "Album"
            case .year: "Year"
            case .plays: "Plays"
            case .quality: "Format"
            case .time: "Time"
            }
        }

        var sort: LibrarySort? {
            switch self {
            case .title: .name
            case .artist: .artist
            case .year: .year
            case .plays: .playCount
            case .number, .album, .quality, .time: nil
            }
        }

        /// Smallest and usual width.
        var width: (min: CGFloat, ideal: CGFloat) {
            switch self {
            case .number: (36, 44)
            case .title: (140, 320)
            case .artist, .album: (100, 220)
            case .year, .plays: (44, 56)
            case .quality: (80, 110)
            case .time: (48, 60)
            }
        }
    }

    let rows: Windowed<Row>
    var columns = Column.allCases
    /// Nil when the order is the list's own.
    var sort: Binding<(LibrarySort, Bool)>?
    let playing: String?
    let isPlaying: Bool
    /// The row, and the track that was drawn there.
    let onPlay: (Int, String?) -> Void

    @Environment(AppModel.self) private var app
    @Environment(Navigation.self) private var navigation

    func makeCoordinator() -> Coordinator {
        Coordinator(self)
    }

    func makeNSView(context: Context) -> NSScrollView {
        let table = Table()
        table.coordinator = context.coordinator
        table.doubleAction = #selector(Coordinator.doubleClick)
        table.target = context.coordinator
        table.rowHeight = 32
        table.style = .fullWidth
        table.allowsMultipleSelection = true
        table.usesAlternatingRowBackgroundColors = false
        table.backgroundColor = .clear
        table.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        table.gridStyleMask = []
        for kind in columns {
            let column = NSTableColumn(identifier: .init(kind.rawValue))
            column.title = kind.title
            (column.minWidth, column.width) = kind.width
            column.resizingMask = [.title, .artist, .album].contains(kind)
                ? [.autoresizingMask, .userResizingMask] : .userResizingMask
            if sort != nil, kind.sort != nil {
                column.sortDescriptorPrototype = NSSortDescriptor(key: kind.rawValue, ascending: kind != .plays)
            }
            table.addTableColumn(column)
        }
        // Before the coordinator listens, so that this isn't taken for a click
        // on a header.
        if let (order, descending) = sort?.wrappedValue, let column = columns.first(where: { $0.sort == order }) {
            table.sortDescriptors = [NSSortDescriptor(key: column.rawValue, ascending: !descending)]
        }
        table.delegate = context.coordinator
        table.dataSource = context.coordinator
        table.menu = NSMenu()
        table.menu?.delegate = context.coordinator
        table.setAccessibilityLabel("Songs")
        context.coordinator.table = table

        let scroll = NSScrollView()
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        // In a narrow window the last columns are past the edge.
        scroll.hasHorizontalScroller = true
        scroll.autohidesScrollers = true
        scroll.drawsBackground = false
        scroll.automaticallyAdjustsContentInsets = true
        context.coordinator.watch(rows)
        return scroll
    }

    func updateNSView(_: NSScrollView, context: Context) {
        context.coordinator.update(self)
    }

    static func dismantleNSView(_: NSScrollView, coordinator: Coordinator) {
        coordinator.parent.rows.onChange = nil
    }

    /// Return plays, as double-click does.
    final class Table: NSTableView {
        weak var coordinator: Coordinator?

        override func keyDown(with event: NSEvent) {
            if event.keyCode == 36 || event.keyCode == 76 {
                coordinator?.play(selectedRow)
            } else {
                super.keyDown(with: event)
            }
        }
    }

    final class Coordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate, NSMenuDelegate {
        fileprivate(set) var parent: TrackTable
        fileprivate weak var table: NSTableView?

        init(_ parent: TrackTable) {
            self.parent = parent
        }

        func watch(_ rows: Windowed<Row>) {
            rows.onChange = { [weak self] range in
                guard let table = self?.table else { return }
                if let range {
                    let shown = IndexSet(integersIn: range.clamped(to: 0..<table.numberOfRows))
                    table.reloadData(forRowIndexes: shown, columnIndexes: IndexSet(table.tableColumns.indices))
                } else {
                    let selected = table.selectedRowIndexes
                    table.reloadData()
                    table.selectRowIndexes(selected.filteredIndexSet { $0 < table.numberOfRows }, byExtendingSelection: false)
                }
            }
        }

        func update(_ new: TrackTable) {
            let old = parent
            parent = new
            if old.rows !== new.rows {
                old.rows.onChange = nil
                watch(new.rows)
                table?.reloadData()
                table?.scrollRowToVisible(0)
            } else if old.playing != new.playing || old.isPlaying != new.isPlaying, let table {
                // Only the rows on screen can show the marker.
                let shown = table.rows(in: table.visibleRect)
                guard shown.length > 0 else { return }
                table.reloadData(
                    forRowIndexes: IndexSet(integersIn: shown.location..<shown.location + shown.length),
                    columnIndexes: [0, 1]
                )
            }
        }

        // Rows

        func numberOfRows(in _: NSTableView) -> Int {
            parent.rows.count
        }

        func tableView(_ table: NSTableView, viewFor column: NSTableColumn?, row: Int) -> NSView? {
            guard let column, let kind = Column(rawValue: column.identifier.rawValue) else { return nil }
            let cell = table.makeView(withIdentifier: column.identifier, owner: nil) as? Cell
                ?? Cell(kind, identifier: column.identifier)
            let item = parent.rows[row]
            cell.show(item?.track, kind: kind, row: row, current: item?.id == parent.playing && parent.playing != nil, playing: parent.isPlaying)
            return cell
        }

        func tableView(_: NSTableView, typeSelectStringFor column: NSTableColumn?, row: Int) -> String? {
            // Type-ahead over rows that aren't loaded would read the library
            // one page at a time.
            column?.identifier.rawValue == Column.title.rawValue && parent.rows.count < 5000
                ? parent.rows[row]?.track.title : nil
        }

        func tableView(_ table: NSTableView, sortDescriptorsDidChange _: [NSSortDescriptor]) {
            guard let first = table.sortDescriptors.first, let key = first.key,
                  let sort = Column(rawValue: key)?.sort
            else { return }
            parent.sort?.wrappedValue = (sort, !first.ascending)
        }

        // Actions

        /// Column headers send this too, without a row.
        @objc func doubleClick() {
            play(table?.clickedRow ?? -1)
        }

        func play(_ row: Int) {
            if row >= 0 { parent.onPlay(row, parent.rows[row]?.id) }
        }

        func menuNeedsUpdate(_ menu: NSMenu) {
            menu.removeAllItems()
            guard let table else { return }
            let clicked = table.clickedRow >= 0 ? table.clickedRow : table.selectedRow
            guard clicked >= 0, let first = parent.rows[clicked]?.track else { return }
            let chosen = table.selectedRowIndexes.contains(clicked) ? table.selectedRowIndexes : [clicked]
            let (app, navigation, rows) = (parent.app, parent.navigation, parent.rows)
            // Read when an item is picked, because most of a long selection
            // isn't in memory.
            func onChosen(_ act: @escaping ([String]) async throws -> Void) -> () -> Void {
                { app.attempt { try await act(rows.items(at: chosen).map(\.id)) } }
            }
            menu.addItem(item("Play Next", run: onChosen { app.enqueue(.tracks(ids: $0), next: true) }))
            menu.addItem(item("Add to Queue", run: onChosen { app.enqueue(.tracks(ids: $0), next: false) }))
            if chosen.count == 1 {
                menu.addItem(item("Start a Mix") { app.play(.mix(id: first.id)) })
                menu.addItem(.separator())
                if let album = first.albumId {
                    menu.addItem(item("Go to Album") { navigation.open(.album(id: album, title: first.album)) })
                }
                for artist in first.artists where artist.id != nil {
                    menu.addItem(item("Go to \(artist.name)") { navigation.open(artist) })
                }
            }
            // Each one is a message to the server.
            guard chosen.count <= 1000 else { return }
            menu.addItem(.separator())
            let add = !first.favorite
            menu.addItem(item(add ? "Add to Favourites" : "Remove from Favourites", run: onChosen { ids in
                for id in ids { try await app.core.setFavorite(id: id, favorite: add) }
            }))
        }
    }

    /// What a menu item does. Not a subclass of NSMenuItem, whose initializers
    /// aren't on the main actor, so ones that are can't override them.
    private final class Action: NSObject {
        private let run: () -> Void

        init(_ run: @escaping () -> Void) {
            self.run = run
        }

        @objc func act() {
            run()
        }
    }

    private static func item(_ title: String, run: @escaping () -> Void) -> NSMenuItem {
        let action = Action(run)
        let item = NSMenuItem(title: title, action: #selector(Action.act), keyEquivalent: "")
        item.target = action
        // An item doesn't keep its target alive.
        item.representedObject = action
        return item
    }

    private final class Cell: NSTableCellView {
        private let label = NSTextField(labelWithString: "")
        private let mark = NSImageView()

        init(_ kind: Column, identifier: NSUserInterfaceItemIdentifier) {
            super.init(frame: .zero)
            self.identifier = identifier
            textField = label
            label.lineBreakMode = .byTruncatingTail
            label.font = NSFont(name: kind == .title ? Weight.medium.rawValue : Weight.regular.rawValue, size: 13)
                ?? .systemFont(ofSize: 13)
            if kind != .title, kind != .artist, kind != .album {
                label.font = label.font.map { NSFont(descriptor: $0.fontDescriptor.addingAttributes([
                    .featureSettings: [[
                        NSFontDescriptor.FeatureKey.typeIdentifier: kNumberSpacingType,
                        NSFontDescriptor.FeatureKey.selectorIdentifier: kMonospacedNumbersSelector,
                    ]],
                ]), size: 12) ?? $0 }
                label.alignment = kind == .quality ? .left : .right
            }
            for view in [label, mark] {
                view.translatesAutoresizingMaskIntoConstraints = false
                addSubview(view)
            }
            mark.isHidden = true
            mark.contentTintColor = NSColor(Palette.primary)
            NSLayoutConstraint.activate([
                label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 2),
                label.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -2),
                label.centerYAnchor.constraint(equalTo: centerYAnchor),
                mark.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -2),
                mark.centerYAnchor.constraint(equalTo: centerYAnchor),
            ])
        }

        @available(*, unavailable)
        required init?(coder _: NSCoder) {
            fatalError("not used")
        }

        func show(_ track: Track?, kind: Column, row: Int, current: Bool, playing: Bool) {
            let marked = kind == .number && current
            mark.isHidden = !marked
            label.isHidden = marked
            if marked {
                mark.image = NSImage(systemSymbolName: playing ? "speaker.wave.2.fill" : "speaker.fill", accessibilityDescription: "Playing")
            }
            label.textColor = NSColor(current && kind == .title ? Palette.primary : kind == .title ? Palette.ink : Palette.ink2)
            guard let track else {
                label.stringValue = kind == .title ? "…" : ""
                return
            }
            label.stringValue = switch kind {
            case .number: "\(row + 1)"
            case .title: track.title
            case .artist: track.artists.names
            case .album: track.album
            case .year: track.year.map(String.init) ?? ""
            case .plays: track.playCount > 0 ? "\(track.playCount)" : ""
            case .quality: track.quality
            case .time: Format.time(track.durationMs)
            }
        }
    }
}
