import Charts
import LyrebirdCore
import SwiftUI

struct SettingsView: View {
    var body: some View {
        TabView {
            Tab("Sound", systemImage: "hifispeaker") { SoundSettingsView() }
            Tab("Equalizer", systemImage: "slider.vertical.3") { EqualizerView() }
            Tab("Library", systemImage: "internaldrive") { LibrarySettingsView() }
        }
        .frame(width: 620, height: 520)
        .preferredColorScheme(.dark)
        .tint(Palette.primary)
    }
}

private struct SoundSettingsView: View {
    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    @State private var devices: [OutputDevice] = []

    var body: some View {
        let settings = player.settings
        Form {
            Section {
                Picker("Output", selection: bind(\.deviceId) { $0.with(deviceId: $1) }) {
                    Text("Automatic").tag(String?.none)
                    ForEach(devices, id: \.id) { Text($0.name).tag(String?.some($0.id)) }
                    if let id = settings.deviceId, !devices.contains(where: { $0.id == id }) {
                        Text("Not connected").tag(String?.some(id))
                    }
                }
                if let chosen = devices.first(where: { $0.id == (settings.deviceId ?? player.signal?.device?.id) }) {
                    LabeledContent("It accepts") {
                        Text(chosen.formats.map { Format.quality(bits: $0.bits, rate: $0.sampleRate) }.joined(separator: ", "))
                            .monospacedDigit()
                    }
                }
            } footer: {
                Text("Automatic uses the HDB 630 when it is connected, by cable first, then the dongle, then Bluetooth. Otherwise it follows the system.")
            }
            Section {
                Picker("Sample rate", selection: bind(\.fixedRate) { $0.with(fixedRate: $1) }) {
                    Text("Follow each track").tag(UInt32?.none)
                    ForEach([UInt32(44100), 48000, 96000], id: \.self) {
                        Text("Always \(Format.kilohertz($0)) kHz").tag(UInt32?.some($0))
                    }
                }
                Toggle("Exclusive use of the output", isOn: bind(\.exclusive) { $0.with(exclusive: $1) })
            } footer: {
                Text("Following each track is the only way to bit-exact output. The switch between rates takes a moment, so an album that mixes them has short gaps. Exclusive use silences every other app while music plays.")
            }
            Section {
                Picker("Loudness", selection: bind(\.loudness) { $0.with(loudness: $1) }) {
                    Text("As recorded").tag(LoudnessMode.off)
                    Text("Even out albums").tag(LoudnessMode.album)
                    Text("Even out songs").tag(LoudnessMode.track)
                }
                LabeledContent("Crossfade") {
                    HStack {
                        Slider(value: bind({ Double($0.crossfadeMs) }) { $0.with(crossfadeMs: UInt32($1)) }, in: 0...12000, step: 500)
                        Text(settings.crossfadeMs == 0 ? "Off" : "\(Double(settings.crossfadeMs) / 1000, specifier: "%.1f") s")
                            .monospacedDigit()
                            .frame(width: 48, alignment: .trailing)
                    }
                }
                LabeledContent("Volume in Lyrebird") {
                    HStack {
                        Slider(value: bind({ Double($0.volume) }) { $0.with(volume: Float($1)) }, in: 0...1)
                        Text(settings.volume, format: .percent.precision(.fractionLength(0)))
                            .monospacedDigit()
                            .frame(width: 48, alignment: .trailing)
                    }
                }
            } footer: {
                Text("Each of these changes the samples, so output is no longer bit-exact. Songs from the same album are never crossfaded. For everyday volume use the Mac’s own keys and leave this at 100%.")
            }
        }
        .formStyle(.grouped)
        .task(id: app.devicesVersion) {
            devices = (try? await app.core.devices()) ?? []
        }
    }

    private func bind<T>(
        _ get: @escaping (SoundSettings) -> T,
        set: @escaping (SoundSettings, T) -> SoundSettings
    ) -> Binding<T> {
        Binding { get(player.settings) } set: { player.update(set(player.settings, $0)) }
    }
}

/// The engine's own equalizer. It starts flat: no published correction fits
/// these headphones, because the way they sit changes the sound more than any
/// preset would.
private struct EqualizerView: View {
    @Environment(PlayerModel.self) private var player

    private static let frequencies: [Double] = (0...120).map { 20 * pow(1000, Double($0) / 120) }

    private struct Point: Identifiable {
        let id: Double
        let gain: Double
    }

    var body: some View {
        let settings = player.settings
        let bands = settings.eq
        let gains = eqResponse(bands: bands, frequencies: Self.frequencies)
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Toggle("Use the equalizer", isOn: Binding { settings.eqEnabled } set: { player.update(settings.with(eqEnabled: $0)) })
                    .toggleStyle(.switch)
                Spacer()
                Button("Add Band") {
                    player.update(settings.with(eq: bands + [EqBand(shape: .peak, hz: 1000, gainDb: 0, q: 1)]))
                }
                .disabled(bands.count >= 10)
            }
            Chart(Array(zip(Self.frequencies, gains)).map { Point(id: $0, gain: $1) }) { point in
                LineMark(x: .value("Frequency", point.id), y: .value("Gain", point.gain))
                    .foregroundStyle(settings.eqEnabled ? Palette.primary : Palette.ink3)
            }
            .chartXScale(domain: 20...20000, type: .log)
            .chartYScale(domain: -12...12)
            // Two bands together can go past the scale.
            .chartPlotStyle { $0.clipped() }
            .chartXAxis {
                AxisMarks(values: [20.0, 100, 1000, 10000, 20000]) { mark in
                    AxisGridLine()
                    AxisValueLabel { if let hz = mark.as(Double.self) { Text(Self.label(hz)) } }
                }
            }
            .chartYAxis {
                AxisMarks(values: [-12, -6, 0, 6, 12]) { mark in
                    AxisGridLine()
                    AxisValueLabel { if let db = mark.as(Int.self) { Text("\(db) dB") } }
                }
            }
            .frame(height: 170)
            .accessibilityLabel("Equalizer curve")
            ScrollView {
                VStack(spacing: 10) {
                    ForEach(bands.indices, id: \.self) { index in
                        BandRow(band: bands[index]) { new in
                            var changed = bands
                            if let new { changed[index] = new } else { changed.remove(at: index) }
                            player.update(settings.with(eq: changed))
                        }
                    }
                }
            }
            Text("The level drops by as much as the curve’s highest point, so a boost can’t clip.")
                .font(.callout)
                .foregroundStyle(.secondary)
        }
        .padding(20)
    }

    private static func label(_ hz: Double) -> String {
        hz >= 1000 ? "\(Int(hz / 1000)) kHz" : "\(Int(hz)) Hz"
    }

    private struct BandRow: View {
        let band: EqBand
        /// Nil removes the band.
        let change: (EqBand?) -> Void

        var body: some View {
            HStack(spacing: 12) {
                Picker("Shape", selection: Binding { band.shape } set: { change(band.with(shape: $0)) }) {
                    Text("Peak").tag(FilterShape.peak)
                    Text("Low shelf").tag(FilterShape.lowShelf)
                    Text("High shelf").tag(FilterShape.highShelf)
                }
                .labelsHidden()
                .frame(width: 110)
                number("Hz", value: band.hz, in: 20...20000, width: 64) { change(band.with(hz: $0)) }
                Slider(value: Binding { band.gainDb } set: { change(band.with(gainDb: $0)) }, in: -12...12)
                    .accessibilityLabel("Gain")
                Text("\(band.gainDb, specifier: "%+.1f") dB").monospacedDigit().frame(width: 60, alignment: .trailing)
                number("Q", value: band.q, in: 0.1...10, width: 44) { change(band.with(q: $0)) }
                Button("Remove Band", systemImage: "minus.circle") { change(nil) }
                    .labelStyle(.iconOnly)
                    .buttonStyle(.plain)
            }
        }

        private func number(
            _ name: String, value: Double, in range: ClosedRange<Double>, width: CGFloat,
            set: @escaping (Double) -> Void
        ) -> some View {
            HStack(spacing: 4) {
                TextField(
                    name,
                    value: Binding { value } set: { set(min(max($0, range.lowerBound), range.upperBound)) },
                    format: .number.precision(.fractionLength(0...2))
                )
                .labelsHidden()
                .multilineTextAlignment(.trailing)
                .frame(width: width)
                Text(name).foregroundStyle(.secondary)
            }
        }
    }
}

private struct LibrarySettingsView: View {
    @Environment(AppModel.self) private var app
    @State private var cached: UInt64 = 0

    var body: some View {
        Form {
            Section {
                LabeledContent("Signed in as", value: app.userName)
                Button("Sign Out", role: .destructive) { Task { await app.signOut() } }
            }
            Section {
                LabeledContent("Library") { Text(status) }
                Button("Check for Changes Now") { app.core.refresh() }
            }
            Section {
                LabeledContent("Songs kept on this Mac") {
                    Text(Int64(clamping: cached), format: .byteCount(style: .file))
                }
                Button("Remove Them") {
                    app.attempt { [core = app.core] in
                        try await core.clearCachedAudio()
                        cached = core.cachedAudioBytes()
                    }
                }
            } footer: {
                Text("Songs you play are kept, up to 50 GB, so they start at once and play without a connection.")
            }
        }
        .formStyle(.grouped)
        .onAppear { cached = app.core.cachedAudioBytes() }
        .disabled(app.phase != .ready)
    }

    private var status: String {
        switch app.sync {
        case .upToDate: "Up to date"
        case .checking: "Checking for changes"
        case let .importing(done, total): "Reading \(done.formatted()) of \(total.formatted())"
        case let .offline(reason): "Offline. \(reason.sentence)"
        case .signedOut: "Signed out"
        }
    }
}

// The generated records are immutable, so a change is a new one.

extension SoundSettings {
    nonisolated func with(
        deviceId: String?? = nil, fixedRate: UInt32?? = nil, exclusive: Bool? = nil, loudness: LoudnessMode? = nil,
        eqEnabled: Bool? = nil, eq: [EqBand]? = nil, crossfadeMs: UInt32? = nil, volume: Float? = nil
    ) -> SoundSettings {
        SoundSettings(
            deviceId: deviceId ?? self.deviceId,
            fixedRate: fixedRate ?? self.fixedRate,
            exclusive: exclusive ?? self.exclusive,
            loudness: loudness ?? self.loudness,
            eqEnabled: eqEnabled ?? self.eqEnabled,
            eq: eq ?? self.eq,
            crossfadeMs: crossfadeMs ?? self.crossfadeMs,
            volume: volume ?? self.volume
        )
    }
}

extension EqBand {
    nonisolated func with(shape: FilterShape? = nil, hz: Double? = nil, gainDb: Double? = nil, q: Double? = nil) -> EqBand {
        EqBand(shape: shape ?? self.shape, hz: hz ?? self.hz, gainDb: gainDb ?? self.gainDb, q: q ?? self.q)
    }
}
