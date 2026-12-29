import LyrebirdCore
import SwiftUI

extension Verdict {
    var title: String {
        switch self {
        case .bitExact: "Bit-exact"
        case .bitExactToDevice: "Bit-exact to the output"
        case .processed: "Processed"
        case .converted: "Converted"
        case .lossySource: "Lossy file"
        case .lossyLink: "Lossy link"
        }
    }

    var explanation: String {
        switch self {
        case .bitExact: "Every sample in the file reaches the headphones unchanged."
        case .bitExactToDevice: "The output device gets every sample unchanged. What it does next isn’t known."
        case .processed: "Same rate as the file, with your equalizer, loudness or volume applied."
        case .converted: "The output can’t take this file’s format, so it is converted to the closest one that keeps all of it."
        case .lossySource: "The file itself was compressed with loss before it got here."
        case .lossyLink: "The Mac sends lossless audio, but the last step to the headphones compresses it again."
        }
    }

    var color: Color {
        switch self {
        case .bitExact: Palette.exact
        case .bitExactToDevice, .processed: Palette.ink
        case .converted, .lossySource, .lossyLink: Palette.warning
        }
    }
}

/// What the ear is getting, in the player bar. The dot is the verdict and the
/// numbers are the file's own.
struct SignalBadge: View {
    let action: () -> Void
    @Environment(PlayerModel.self) private var player
    @Environment(Navigation.self) private var navigation

    var body: some View {
        if let signal = player.signal {
            Button(action: action) {
                HStack(spacing: 7) {
                    Circle().fill(signal.verdict.color).frame(width: 7, height: 7)
                    Text(Format.quality(bits: signal.sourceBits, rate: signal.sourceRate))
                        .font(.figtree(.small, .semibold).monospacedDigit())
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(navigation.panel == .signal ? Palette.surfaceHover : Palette.surface, in: .capsule)
            }
            .buttonStyle(.plain)
            .help("\(signal.verdict.title). \(signal.verdict.explanation)")
            .accessibilityLabel("Signal path: \(signal.verdict.title)")
        }
    }
}

/// The whole way from the file to the ear, one step per line.
struct SignalPanel: View {
    @Environment(PlayerModel.self) private var player

    var body: some View {
        if let signal = player.signal, let track = player.track {
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    Text(signal.verdict.title)
                        .font(.figtree(.heading, .display))
                        .foregroundStyle(signal.verdict.color)
                    Text(signal.verdict.explanation)
                        .font(.figtree(.body))
                        .foregroundStyle(Palette.ink2)
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(.top, 6)
                        .padding(.bottom, 24)
                    let steps = steps(signal, track)
                    ForEach(Array(steps.enumerated()), id: \.offset) { index, step in
                        StepRow(step: step, isLast: index == steps.count - 1)
                    }
                    if player.underruns > 0 {
                        Text("The sound broke up \(player.underruns) times since Lyrebird opened.")
                            .font(.figtree(.small))
                            .foregroundStyle(Palette.warning)
                            .padding(.top, 20)
                    }
                }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        } else {
            ContentUnavailableView("No signal", systemImage: "waveform.slash", description: Text("Play something to see its path."))
        }
    }

    private struct Step {
        let title: String
        let detail: String
        var isExact = true
    }

    private func steps(_ signal: SignalPath, _ track: Track) -> [Step] {
        var steps = [Step(
            title: "File",
            detail: [track.codec, Format.quality(bits: signal.sourceBits, rate: signal.sourceRate)].joined(separator: " "),
            isExact: signal.sourceBits != nil
        )]
        let settings = player.settings
        // A flat band or a song without a measured loudness is switched on
        // and still changes nothing.
        if signal.verdict != .bitExact, signal.verdict != .bitExactToDevice {
            if settings.eqEnabled, !settings.eq.isEmpty {
                steps.append(Step(title: "Equalizer", detail: Format.count(UInt64(settings.eq.count), "band", "bands"), isExact: false))
            }
            if settings.loudness != .off {
                steps.append(Step(title: "Loudness", detail: settings.loudness == .album ? "Matched by album" : "Matched by track", isExact: false))
            }
            if settings.volume < 1 {
                steps.append(Step(title: "Volume in Lyrebird", detail: settings.volume.formatted(.percent.precision(.fractionLength(0))), isExact: false))
            }
        }
        if signal.resampled {
            let (from, to) = (Format.kilohertz(signal.sourceRate), Format.kilohertz(signal.output.sampleRate))
            steps.append(Step(title: "Converter", detail: "\(from) to \(to) kHz", isExact: false))
        }
        if let bits = signal.ditheredTo {
            steps.append(Step(title: "Dither", detail: "to \(bits)-bit", isExact: false))
        }
        steps.append(Step(
            title: signal.device?.name ?? "Output",
            detail: Format.quality(bits: signal.output.bits, rate: signal.output.sampleRate)
        ))
        if let device = signal.device {
            steps.append(contentsOf: lastHop(device))
        }
        return steps
    }

    private func lastHop(_ device: OutputDevice) -> [Step] {
        switch device.route {
        case .hdbUsb: [Step(title: "Headphones", detail: "Over the cable, unchanged")]
        case .hdbDongle: [Step(title: "Bluetooth", detail: radio, isExact: false)]
        case .hdbBluetooth: [Step(title: "Bluetooth", detail: "AAC, from the Mac", isExact: false)]
        case .headphoneJack: [Step(title: "Analog cable", detail: "The HDB 630 digitises this again", isExact: false)]
        case .speakers, .other: []
        }
    }

    /// The dongle knows what it really sends; macOS doesn't.
    private var radio: String {
        guard let dongle = player.dongle else { return "Compressed by the dongle" }
        if dongle.inCall { return "Call quality: the microphone is in use" }
        let numbers = dongle.sampleRate.map { Format.quality(bits: dongle.bits, rate: $0) }
        return [dongle.codec, numbers].compactMap(\.self).joined(separator: " ")
    }

    private struct StepRow: View {
        let step: Step
        let isLast: Bool

        var body: some View {
            HStack(alignment: .top, spacing: 14) {
                VStack(spacing: 0) {
                    Circle()
                        .strokeBorder(step.isExact ? Palette.exact : Palette.warning, lineWidth: 2)
                        .frame(width: 11, height: 11)
                        .padding(.top, 3)
                    if !isLast {
                        Rectangle().fill(Palette.line).frame(width: 2).frame(maxHeight: .infinity)
                    }
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text(step.title).font(.figtree(.body, .semibold))
                    Text(step.detail).font(.figtree(.small).monospacedDigit()).foregroundStyle(Palette.ink2)
                }
                .padding(.bottom, isLast ? 0 : 22)
            }
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityElement(children: .combine)
        }
    }
}
