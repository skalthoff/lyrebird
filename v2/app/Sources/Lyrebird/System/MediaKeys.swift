import AppKit
import LyrebirdCore
import MediaPlayer

/// The keyboard's media keys, Control Center and the headphones' own touch
/// controls, which all arrive as remote commands.
final class MediaKeys {
    private weak var player: PlayerModel?
    private var targets: [(MPRemoteCommand, Any)] = []
    private var shown: (entry: UInt64?, art: Bool)?

    init(player: PlayerModel) {
        self.player = player
        let center = MPRemoteCommandCenter.shared()
        on(center.playCommand) { player, _ in player.core.resume() }
        on(center.pauseCommand) { player, _ in player.core.pause() }
        on(center.togglePlayPauseCommand) { player, _ in player.toggle() }
        on(center.nextTrackCommand) { player, _ in player.core.skipNext() }
        on(center.previousTrackCommand) { player, _ in player.core.skipPrevious() }
        on(center.changePlaybackPositionCommand) { player, seconds in
            player.seek(toMs: UInt64(max(0, seconds ?? 0) * 1000))
        }
    }

    isolated deinit {
        for (command, target) in targets {
            command.removeTarget(target)
        }
        MPNowPlayingInfoCenter.default().nowPlayingInfo = nil
        MPNowPlayingInfoCenter.default().playbackState = .stopped
    }

    private func on(_ command: MPRemoteCommand, _ act: @escaping @MainActor @Sendable (PlayerModel, Double?) -> Void) {
        // The system doesn't promise a thread for these.
        let target = command.addTarget { @Sendable [weak self] event in
            let seconds = (event as? MPChangePlaybackPositionCommandEvent)?.positionTime
            Task { @MainActor in
                if let player = self?.player { act(player, seconds) }
            }
            return .success
        }
        targets.append((command, target))
    }

    /// Called when something changes, not on a timer: the system runs the
    /// clock itself from the position and the rate.
    func show(_ now: PlaybackState) {
        let center = MPNowPlayingInfoCenter.default()
        guard let track = now.track else {
            center.nowPlayingInfo = nil
            center.playbackState = .stopped
            return
        }
        var info: [String: Any] = [
            MPMediaItemPropertyTitle: track.title,
            MPMediaItemPropertyArtist: track.artists.names,
            MPMediaItemPropertyAlbumTitle: track.album,
            MPMediaItemPropertyPlaybackDuration: Double(now.durationMs) / 1000,
            MPNowPlayingInfoPropertyElapsedPlaybackTime: Double(now.positionMs) / 1000,
            MPNowPlayingInfoPropertyPlaybackRate: now.status == .playing ? 1.0 : 0.0,
            MPNowPlayingInfoPropertyMediaType: MPNowPlayingInfoMediaType.audio.rawValue,
        ]
        if shown?.entry == now.entry, shown?.art == true {
            info[MPMediaItemPropertyArtwork] = center.nowPlayingInfo?[MPMediaItemPropertyArtwork]
        } else {
            shown = (now.entry, false)
            loadArtwork(track, entry: now.entry)
        }
        center.nowPlayingInfo = info
        // macOS doesn't work this out from the audio, as iOS does.
        center.playbackState = switch now.status {
        case .playing, .buffering: .playing
        case .paused: .paused
        case .stopped: .stopped
        }
    }

    private func loadArtwork(_ track: Track, entry: UInt64?) {
        guard let tag = track.imageTag,
              let text = player?.core.imageUrl(id: track.pictureId, tag: tag, pixels: 640),
              let url = URL(string: text)
        else { return }
        Task { [weak self] in
            guard let picture = await ArtworkStore.shared.picture(url, pixels: 640),
                  let self, shown?.entry == entry
            else { return }
            shown?.art = true
            let size = CGSize(width: picture.image.width, height: picture.image.height)
            // Called on a queue of the system's choosing.
            let artwork = MPMediaItemArtwork(boundsSize: size) { @Sendable _ in
                NSImage(cgImage: picture.image, size: size)
            }
            MPNowPlayingInfoCenter.default().nowPlayingInfo?[MPMediaItemPropertyArtwork] = artwork
        }
    }
}
