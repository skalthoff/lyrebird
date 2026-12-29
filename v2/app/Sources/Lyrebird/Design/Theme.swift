import SwiftUI

/// v1's palette, minus the purple-to-pink wash. Colour in this app comes from
/// the artwork.
enum Palette {
    static let bg = Color(hex: 0x0C0622)
    /// `bg` for working out a mix with it.
    static let bgTint = Tint(red: 12 / 255, green: 6 / 255, blue: 34 / 255)
    static let raised = Color(hex: 0x140B30)
    static let surface = Color(hex: 0x7E72AF).opacity(0.12)
    static let surfaceHover = Color(hex: 0x7E72AF).opacity(0.20)
    static let line = Color(hex: 0x7E72AF).opacity(0.24)

    static let ink = Color.white
    /// 9:1 on `bg`.
    static let ink2 = Color(hex: 0xB3A9D6)
    /// 6:1 on `bg`, so it still passes at the smallest size.
    static let ink3 = Color(hex: 0x9488C4)

    static let primary = Color(hex: 0x887BFF)
    static let accent = Color(hex: 0xFF066F)
    /// Kept for one meaning: nothing was lost on the way.
    static let exact = Color(hex: 0x57E9C9)
    static let warning = Color(hex: 0xF5A623)
    static let danger = Color(hex: 0xFF4757)
}

extension Color {
    init(hex: UInt32) {
        self.init(
            .sRGB,
            red: Double(hex >> 16 & 0xFF) / 255,
            green: Double(hex >> 8 & 0xFF) / 255,
            blue: Double(hex & 0xFF) / 255
        )
    }
}

/// The eight sizes this app uses.
enum TypeSize: CGFloat {
    case caption = 11, small = 12, body = 13, lead = 15
    case title = 18, heading = 24, display = 34, hero = 56

    var style: Font.TextStyle {
        switch self {
        case .caption: .caption
        case .small: .callout
        case .body: .body
        case .lead: .headline
        case .title: .title3
        case .heading: .title2
        case .display: .title
        case .hero: .largeTitle
        }
    }
}

enum Weight: String {
    case regular = "Figtree-Regular"
    case medium = "Figtree-Medium"
    case semibold = "Figtree-SemiBold"
    case bold = "Figtree-Bold"
    /// Titles of records and artists, and nothing else.
    case display = "Figtree-BlackItalic"
}

extension Font {
    static func figtree(_ size: TypeSize, _ weight: Lyrebird.Weight = .regular) -> Font {
        .custom(weight.rawValue, size: size.rawValue, relativeTo: size.style)
    }
}

enum Radius {
    static let small: CGFloat = 6
    static let medium: CGFloat = 10
    static let large: CGFloat = 16
    static let panel: CGFloat = 26
}

enum Motion {
    static let hover = Animation.easeOut(duration: 0.12)
    static let change = Animation.easeOut(duration: 0.2)
    static let artwork = Animation.easeInOut(duration: 0.45)
    static let entrance = Animation.timingCurve(0.22, 1, 0.36, 1, duration: 0.4)
}

/// A small tracked label above a title.
struct Eyebrow: View {
    let text: String

    init(_ text: String) {
        self.text = text
    }

    var body: some View {
        Text(text.uppercased())
            .font(.figtree(.caption, .bold))
            .tracking(1.6)
            .foregroundStyle(Palette.ink3)
            .accessibilityLabel(text)
    }
}
