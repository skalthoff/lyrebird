import Foundation
import Observation

/// A list of any length, read from the local library a page at a time.
///
/// Its length is known from the start, so a list of 160,000 songs has a true
/// scroll bar and can jump anywhere. A row reads only the page it is on, so a
/// page arriving redraws that page and nothing else.
@Observable
final class Windowed<Item: Sendable> {
    @Observable
    final class Page {
        fileprivate(set) var items: [Item] = []
        fileprivate(set) var loaded = false
        @ObservationIgnored fileprivate var lastUse = 0
        @ObservationIgnored fileprivate var task: Task<Void, Never>?
    }

    typealias Fetch = @Sendable (_ offset: Int, _ limit: Int) async throws -> [Item]
    typealias Count = @Sendable () async throws -> Int

    private(set) var count = 0
    /// False until the length is known, so an empty library isn't shown while
    /// it is still being read.
    private(set) var ready = false

    /// For AppKit views, which don't observe.
    @ObservationIgnored var onChange: ((Range<Int>?) -> Void)?

    @ObservationIgnored private let pageSize: Int
    @ObservationIgnored private let pagesKept: Int
    @ObservationIgnored private let fetch: Fetch
    @ObservationIgnored private let countAll: Count
    @ObservationIgnored private var pages: [Int: Page] = [:]
    @ObservationIgnored private var clock = 0

    init(pageSize: Int = 100, pagesKept: Int = 40, count: @escaping Count, fetch: @escaping Fetch) {
        self.pageSize = pageSize
        self.pagesKept = pagesKept
        self.countAll = count
        self.fetch = fetch
    }

    /// Nil while the row's page is on its way.
    subscript(index: Int) -> Item? {
        let page = page(index / pageSize)
        let offset = index % pageSize
        return offset < page.items.count ? page.items[offset] : nil
    }

    /// The rows at these places, in order. Reads those that aren't in memory,
    /// so an action on a selection never leaves out a row that wasn't on
    /// screen.
    func items(at indexes: IndexSet) async throws -> [Item] {
        var found: [Item] = []
        for range in indexes.rangeView {
            var next = range.lowerBound
            while next < range.upperBound {
                let number = next / pageSize
                if let page = pages[number], page.loaded {
                    let end = min(range.upperBound, (number + 1) * pageSize)
                    found += page.items.dropFirst(next - number * pageSize).prefix(end - next)
                    next = end
                } else {
                    let end = min(range.upperBound, next + 2000)
                    found += try await fetch(next, end - next)
                    next = end
                }
            }
        }
        return found
    }

    /// Reads the length and every page in use again. Rows keep showing what
    /// they had until the new ones are there.
    func reload() async {
        let new = try? await countAll()
        if let new, new != count {
            count = new
            onChange?(nil)
        }
        ready = true
        for (number, page) in pages {
            load(page, number: number)
        }
        for task in pages.values.map(\.task) {
            await task?.value
        }
    }

    private func page(_ number: Int) -> Page {
        clock += 1
        if let page = pages[number] {
            page.lastUse = clock
            return page
        }
        let page = Page()
        page.lastUse = clock
        pages[number] = page
        load(page, number: number)
        if pages.count > pagesKept, let oldest = pages.min(by: { $0.value.lastUse < $1.value.lastUse }) {
            oldest.value.task?.cancel()
            pages[oldest.key] = nil
        }
        return page
    }

    private func load(_ page: Page, number: Int) {
        page.task?.cancel()
        let (fetch, start, size) = (fetch, number * pageSize, pageSize)
        page.task = Task { [weak self] in
            guard let items = try? await fetch(start, size), !Task.isCancelled else { return }
            page.items = items
            page.loaded = true
            self?.onChange?(start..<start + items.count)
        }
    }
}
