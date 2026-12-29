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
    private var keys: Any?

    func applicationDidFinishLaunching(_: Notification) {
        keys = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            self?.take(event) == true ? nil : event
        }
    }

    /// Keys that a menu shortcut can't share with text fields and buttons.
    private func take(_ event: NSEvent) -> Bool {
        let held = event.modifierFlags.intersection([.command, .option, .control, .shift])
        let focus = event.window?.firstResponder
        switch event.keyCode {
        case 123, 124: // The left and right arrows.
            // With Command they are Previous and Next, and the menu would get
            // them first. In a text field they move the cursor.
            guard held == .command, let text = focus as? NSText else { return false }
            text.keyDown(with: event)
            return true
        case 49: // The space bar.
            guard held.isEmpty, let model, model.phase == .ready, !(focus is NSText), !presses(focus),
                  event.window?.identifier?.rawValue.contains("Settings") != true
            else { return false }
            if !event.isARepeat { model.player.toggle() }
            return true
        default:
            return false
        }
    }

    /// Buttons and switches only have the keyboard when the listener has
    /// turned that on, and then the space bar is how they are pressed.
    private func presses(_ focus: NSResponder?) -> Bool {
        NSApp.isFullKeyboardAccessEnabled && !(focus is NSWindow) && !(focus is NSTableView)
    }

    func applicationDidBecomeActive(_: Notification) {
        model?.becameActive()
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
        // Not Q: with Option, that quits every app on the Mac.
        case .queue: "u"
        case .lyrics: "l"
        case .signal: "i"
        }
    }
}
