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

    @Test func aSelectionIncludesRowsThatWereNeverShown() async throws {
        let list = Windowed<Int>(pageSize: 100, count: { 5000 }) { offset, limit in
            Array(offset..<min(5000, offset + limit))
        }
        await list.reload()
        while list[250] == nil {
            await Task.yield()
        }
        #expect(try await list.items(at: IndexSet(integersIn: 0..<5000)) == Array(0..<5000))
        #expect(try await list.items(at: [3, 199, 200, 299, 300, 4999]) == [3, 199, 200, 299, 300, 4999])
        #expect(try await list.items(at: []) == [])
    }

    @Test func aListReadAgainKeepsItsPagesAndTheirRows() async {
        let numbers = Numbers()
        let list = Windowed<Int>(pageSize: 10, count: { await numbers.all.count }) { offset, limit in
            await Array(numbers.all.dropFirst(offset).prefix(limit))
        }
        await list.reload()
        while list[5] == nil {
            await Task.yield()
        }
        await numbers.set(Array(100..<104))
        await list.reload()
        // At once, without a moment in which the old row is shown.
        #expect(list.count == 4)
        #expect(list[0] == 100)
        #expect(list[5] == nil)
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

    @Test func smallPrintCanBeReadOverAnyCover() {
        let small = Tint(red: 179 / 255, green: 169 / 255, blue: 214 / 255).luminance
        for cover in [Tint(red: 1, green: 1, blue: 1), Tint(red: 1, green: 0.9, blue: 0), Tint(red: 0, green: 0, blue: 0)] {
            let behind = cover.over(Palette.bgTint, share: 0.55).luminance
            #expect((small + 0.05) / (behind + 0.05) >= 4.5)
        }
        // A cover that is dark already keeps its own colour.
        let dark = Tint(red: 0.3, green: 0.05, blue: 0.05).over(Tint(red: 0, green: 0, blue: 0), share: 0.5)
        #expect(dark == Tint(red: 0.15, green: 0.025, blue: 0.025))
    }

    @Test func aReasonFromTheCoreReadsAsASentence() {
        #expect("the disk is full".sentence == "The disk is full.")
        #expect("“Song”: it broke.".sentence == "“Song”: it broke.")
        #expect("".sentence == "")
        #expect(LyrebirdError.Failed(reason: "it broke").localizedDescription == "It broke.")
    }

    @Test func searchingShowsItsResultsAndNotThePageOnTop() {
        let navigation = Navigation()
        navigation.open(.album(id: "1", title: "One"))
        navigation.search = " "
        #expect(navigation.path.count == 1)
        navigation.search = "bj"
        #expect(navigation.path.isEmpty)
        navigation.open(.album(id: "2", title: "Two"))
        #expect(navigation.path == [.album(id: "2", title: "Two")])
        #expect(!navigation.isSearching)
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

private actor Numbers {
    private(set) var all = Array(0..<30)

    func set(_ new: [Int]) {
        all = new
    }
}

private actor Asked {
    private(set) var offsets: [Int] = []

    func add(_ offset: Int) {
        offsets.append(offset)
    }
}
