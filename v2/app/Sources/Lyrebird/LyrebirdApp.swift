import AppKit
import CoreText
import LyrebirdCore
import SwiftUI

@main
struct LyrebirdApp: App {
    @NSApplicationDelegateAdaptor private var delegate: AppDelegate
    private let model: Result<AppModel, Error>

    init() {
        Self.registerFonts()
        model = Result { try AppModel() }
        delegate.model = try? model.get()
    }

    var body: some Scene {
        Window("Lyrebird", id: "main") {
            switch model {
            case let .success(app):
                RootView()
                    .environment(app)
                    .environment(app.player)
                    .environment(app.navigation)
                    .task { await app.start() }
            case let .failure(error):
                ContentUnavailableView(
                    "Lyrebird can’t open its files",
                    systemImage: "externaldrive.badge.xmark",
                    description: Text(error.localizedDescription)
                )
            }
        }
        .defaultSize(width: 1280, height: 820)
        .windowToolbarStyle(.unified(showsTitle: false))
        .commands {
            if let app = try? model.get() {
                AppCommands(app: app, player: app.player, navigation: app.navigation)
            }
        }

        Settings {
            if let app = try? model.get() {
                SettingsView()
                    .environment(app)
                    .environment(app.player)
            }
        }
    }

    /// The fonts travel inside the app bundle.
    private static func registerFonts() {
        guard let folder = Bundle.main.resourceURL?.appending(path: "Fonts"),
              let files = try? FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)
        else { return }
        CTFontManagerRegisterFontURLs(files as CFArray, .process, true, nil)
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    var model: AppModel?
    private var spaceBar: Any?

    func applicationDidFinishLaunching(_: Notification) {
        // A menu shortcut without a modifier would take the space bar away
        // from text fields.
        spaceBar = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            let bare = event.modifierFlags.intersection([.command, .option, .control, .shift]).isEmpty
            guard event.keyCode == 49, bare, let model = self?.model, model.phase == .ready,
                  !(NSApp.keyWindow?.firstResponder is NSText)
            else { return event }
            if !event.isARepeat { model.player.toggle() }
            return nil
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_: NSApplication) -> Bool {
        false
    }

    /// Saves the queue and reports the end of the current listen.
    func applicationWillTerminate(_: Notification) {
        model?.core.close()
    }
}

struct AppCommands: Commands {
    let app: AppModel
    let player: PlayerModel
    let navigation: Navigation

    var body: some Commands {
        CommandGroup(replacing: .newItem) {}
        CommandGroup(after: .textEditing) {
            Button("Find in Library") { navigation.searching = true }
                .keyboardShortcut("f")
        }
        CommandGroup(after: .toolbar) {
            Button("Reload Library") { app.core.refresh() }
                .keyboardShortcut("r", modifiers: [.command, .shift])
        }
        CommandMenu("Playback") {
            Button(player.isPlaying ? "Pause" : "Play") { player.toggle() }
            Button("Next") { player.core.skipNext() }
                .keyboardShortcut(.rightArrow)
            Button("Previous") { player.core.skipPrevious() }
                .keyboardShortcut(.leftArrow)
            Divider()
            Button("Skip Forward 10 Seconds") { player.skip(seconds: 10) }
                .keyboardShortcut(.rightArrow, modifiers: [.command, .option])
            Button("Skip Back 10 Seconds") { player.skip(seconds: -10) }
                .keyboardShortcut(.leftArrow, modifiers: [.command, .option])
            Divider()
            Toggle("Shuffle", isOn: Binding { player.shuffle } set: { player.core.setShuffle(on: $0) })
                .keyboardShortcut("s", modifiers: [.command, .option])
            Picker("Repeat", selection: Binding { player.repeatMode } set: { player.core.setRepeat(repeat: $0) }) {
                Text("Off").tag(RepeatMode.off)
                Text("All").tag(RepeatMode.all)
                Text("One").tag(RepeatMode.one)
            }
            Divider()
            Button(player.track?.favorite == true ? "Remove from Favourites" : "Add to Favourites") {
                if let track = player.track { app.setFavorite(track.id, !track.favorite) }
            }
            .keyboardShortcut("l")
            .disabled(player.track == nil)
        }
        CommandMenu("Go") {
            Button("Back") { navigation.back() }
                .keyboardShortcut("[")
            Divider()
            ForEach(Array([Place.home, .albums, .artists, .songs, .genres].enumerated()), id: \.element) { index, place in
                Button(place.title) { navigation.go(to: place) }
                    .keyboardShortcut(KeyEquivalent(Character("\(index + 1)")))
            }
            Divider()
            Button("Now Playing") { navigation.showsNowPlaying.toggle() }
                .keyboardShortcut("n", modifiers: [.command, .shift])
            ForEach(Panel.allCases) { panel in
                Button(panel.title) { navigation.toggle(panel) }
                    .keyboardShortcut(KeyEquivalent(panel.key), modifiers: [.command, .option])
            }
        }
    }
}

extension Panel {
    fileprivate var key: Character {
        switch self {
        case .queue: "q"
        case .lyrics: "l"
        case .signal: "i"
        }
    }
}
