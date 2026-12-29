import Foundation
import LyrebirdCore
import Testing

@testable import Lyrebird

@Suite struct ModelTests {
    @Test func timesAndFormatsReadAsOnASleeve() {
        #expect(Format.time(0) == "0:00")
        #expect(Format.time(65999) == "1:05")
        #expect(Format.time(3_661_000) == "1:01:01")
        #expect(Format.quality(bits: 24, rate: 96000) == "24/96")
        #expect(Format.quality(bits: 16, rate: 44100) == "16/44.1")
        #expect(Format.quality(bits: nil, rate: 48000) == "48 kHz")
        #expect(Format.quality(bits: 24, rate: 0) == "")
    }

    @Test func aLongListReadsOnlyThePagesItShows() async {
        let asked = Asked()
        let list = Windowed<Int>(pageSize: 100, count: { 160_000 }) { offset, limit in
            await asked.add(offset)
            return Array(offset..<offset + limit)
        }
        await list.reload()
        #expect(list.count == 160_000)
        #expect(list[150_042] == nil)
        while list[150_042] == nil {
            await Task.yield()
        }
        #expect(list[150_042] == 150_042)
        #expect(await asked.offsets == [150_000])
    }

    @Test func aListForgetsPagesNobodyLooksAt() async {
        let asked = Asked()
        let list = Windowed<Int>(pageSize: 10, pagesKept: 3, count: { 1000 }) { offset, limit in
            await asked.add(offset)
            return Array(offset..<offset + limit)
        }
        await list.reload()
        for index in [0, 10, 20, 30, 0] {
            while list[index] == nil {
                await Task.yield()
            }
        }
        #expect(await asked.offsets == [0, 10, 20, 30, 0])
    }

    @Test func theCurrentLyricAllowsForTheRadioLink() {
        let lines = [
            LyricLine(startMs: 1000, text: "one"), LyricLine(startMs: 2000, text: "two"), LyricLine(startMs: 3000, text: "three"),
        ]
        #expect(LyricsPanel.line(at: 500, delay: 0, in: lines) == nil)
        #expect(LyricsPanel.line(at: 2000, delay: 0, in: lines) == 1)
        #expect(LyricsPanel.line(at: 2050, delay: 80, in: lines) == 0)
        #expect(LyricsPanel.line(at: 9000, delay: 80, in: lines) == 2)
    }

    @Test func aBlurhashGivesItsAverageColour() {
        // The standard example, whose average is a greyish blue.
        let tint = ArtworkStore.tint(blurhash: "LEHV6nWB2yk8pyo0adR*.7kCMdnj")
        #expect(tint != nil)
        #expect(ArtworkStore.tint(blurhash: "short") == nil)
        #expect(ArtworkStore.tint(blurhash: "LE\"\"\"\"WB2yk8") == nil)
    }

    @Test func aChangedSettingLeavesTheOthersAlone() {
        let settings = SoundSettings(
            deviceId: "a", fixedRate: 96000, exclusive: true, loudness: .album, eqEnabled: false, eq: [], crossfadeMs: 0,
            volume: 1
        )
        #expect(settings.with(deviceId: .some(nil)).deviceId == nil)
        #expect(settings.with(volume: 0.5).deviceId == "a")
        #expect(settings.with(fixedRate: .some(nil)).fixedRate == nil)
    }

    @Test func leavingAPlaceForgetsItsPath() {
        let navigation = Navigation()
        navigation.go(to: .albums)
        navigation.open(.album(id: "1", title: "One"))
        navigation.open(.album(id: "1", title: "One"))
        #expect(navigation.path.count == 1)
        navigation.back()
        #expect(navigation.path.isEmpty)
        navigation.open(.artist(id: "2", name: "Two"))
        navigation.go(to: .songs)
        #expect(navigation.path.isEmpty)
    }
}

private actor Asked {
    private(set) var offsets: [Int] = []

    func add(_ offset: Int) {
        offsets.append(offset)
    }
}
