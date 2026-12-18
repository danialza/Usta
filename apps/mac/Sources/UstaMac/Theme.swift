import SwiftUI

/// Usta's look: a master's workshop. Neutral charcoal like a steel bench,
/// bone-white ink, and one signal yellow, the colour of a tool handle or a
/// chalk line. No gradients and no glow: colour is only used to say something.
enum UstaTheme {
    // Surfaces, darkest to lightest: sidebar < bg < panel < cell < raised.
    static let sidebar     = Color(hex: 0x0C0C0B)
    static let bg          = Color(hex: 0x111110)
    static let panel       = Color(hex: 0x181817)
    static let cell        = Color(hex: 0x1F1F1D)
    static let raised      = Color(hex: 0x2A2A27)
    static let terminal    = Color(hex: 0x0A0A09)
    static let border      = Color(hex: 0x30302C)
    static let borderStrong = Color(hex: 0x4A4A44)

    // Ink.
    static let ink         = Color(hex: 0xEDEBE4)
    static let dim         = Color(hex: 0xA3A198)
    static let dim2        = Color(hex: 0x72716A)

    /// The one brand colour. Buttons that move work forward, the selected
    /// thing, the mark. Text on it is `onSignal`, never white.
    static let signal      = Color(hex: 0xFFC400)
    static let onSignal    = Color(hex: 0x161200)

    // Status. Each means one thing everywhere.
    static let ok          = Color(hex: 0x4FB477)   // done, alive, healthy
    static let info        = Color(hex: 0x7AA7D9)   // ready, waiting on you
    static let caution     = Color(hex: 0xD9A441)   // look at this
    static let warn        = Color(hex: 0xF0883E)   // going wrong
    static let danger      = Color(hex: 0xE5534B)   // wrong, destructive

    // Radii: tight, like cut metal. Chips are tags, not pills.
    static let radiusChip:   CGFloat = 3
    static let radiusSmall:  CGFloat = 4
    static let radiusMedium: CGFloat = 6
    static let radiusLarge:  CGFloat = 8

    /// The shape of every chip and tag.
    static var chip: RoundedRectangle { RoundedRectangle(cornerRadius: radiusChip) }

    // MARK: Type

    /// Headings: wide and heavy, like lettering stamped on a tool.
    static func display(_ size: CGFloat, _ weight: Font.Weight = .heavy) -> Font {
        .system(size: size, weight: weight).width(.expanded)
    }

    /// Small labels over a group of things: mono, set in capitals by the caller.
    static func label(_ size: CGFloat = 10) -> Font {
        .system(size: size, weight: .semibold, design: .monospaced)
    }

    // MARK: Roles

    /// A paint-chip colour per role: muted, so a wall of them stays calm.
    static func roleColor(for name: String) -> Color {
        switch name.lowercased() {
        case "frontend", "front":              return Color(hex: 0x6FB3C9)
        case "backend", "back":                return Color(hex: 0x7FB069)
        case "security", "sec":                return Color(hex: 0xD9705F)
        case "ui-ux", "uiux", "design", "ux":  return Color(hex: 0xD98FA8)
        case "devops", "platform", "infra":    return Color(hex: 0xE09A4F)
        case "payments", "billing", "pay":     return Color(hex: 0xC9B458)
        case "pm", "orchestrator", "lead",
             "product-manager":                return signal
        case "data", "dba", "db":              return Color(hex: 0x8C9FD9)
        case "ml", "ai":                       return Color(hex: 0xA99BD1)
        case "qa", "test", "qaengineer":       return Color(hex: 0x6FC2A6)
        case "docs", "documentation":          return Color(hex: 0xB5B2A6)
        default:
            var h: UInt32 = 5381
            for b in name.utf8 { h = (h << 5).addingReportingOverflow(h).0.addingReportingOverflow(UInt32(b)).0 }
            let hue = Double(h % 360) / 360.0
            return Color(hue: hue, saturation: 0.38, brightness: 0.80)
        }
    }

    /// The line icon that stands for a role. Roles the app doesn't know get
    /// nil, and `RoleGlyph` shows their initials instead.
    static func roleSymbol(for name: String) -> String? {
        switch name.lowercased() {
        case "frontend", "front":              return "macwindow"
        case "backend", "back":                return "server.rack"
        case "security", "sec":                return "lock.shield"
        case "ui-ux", "uiux", "design", "ux":  return "ruler"
        case "devops", "platform", "infra":    return "shippingbox"
        case "payments", "billing", "pay":     return "creditcard"
        case "pm", "orchestrator", "lead",
             "product-manager":                return "list.bullet.clipboard"
        case "data", "dba", "db":              return "cylinder.split.1x2"
        case "ml", "ai":                       return "cpu"
        case "qa", "test", "qaengineer":       return "checklist"
        case "docs", "documentation":          return "book.closed"
        default:                               return nil
        }
    }
}

extension Color {
    init(hex: UInt32) {
        self.init(red: Double((hex >> 16) & 0xFF) / 255,
                  green: Double((hex >> 8) & 0xFF) / 255,
                  blue: Double(hex & 0xFF) / 255)
    }
}

/// A role's badge: its line icon (or its initials) on a tile in its colour.
/// Replaces the emoji the role files carry, so every role looks like part of
/// one set whatever its file says.
struct RoleGlyph: View {
    let name: String
    var size: CGFloat = 18

    var body: some View {
        let color = UstaTheme.roleColor(for: name)
        ZStack {
            RoundedRectangle(cornerRadius: size * 0.22)
                .fill(color.opacity(0.16))
            RoundedRectangle(cornerRadius: size * 0.22)
                .strokeBorder(color.opacity(0.55), lineWidth: 1)
            if let symbol = UstaTheme.roleSymbol(for: name) {
                Image(systemName: symbol)
                    .font(.system(size: size * 0.5, weight: .semibold))
                    .foregroundStyle(color)
            } else {
                Text(Self.initials(name))
                    .font(.system(size: size * 0.42, weight: .bold, design: .monospaced))
                    .foregroundStyle(color)
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }

    /// "ui-ux" → "UU", "copywriter" → "CO".
    static func initials(_ name: String) -> String {
        let parts = name.split(whereSeparator: { !$0.isLetter && !$0.isNumber })
        if parts.count >= 2, let a = parts[0].first, let b = parts[1].first {
            return "\(a)\(b)".uppercased()
        }
        return String(name.prefix(2)).uppercased()
    }
}

// MARK: Buttons

/// The button that moves work forward: solid signal yellow, dark lettering.
struct UstaPrimaryButtonStyle: ButtonStyle {
    @Environment(\.controlSize) private var controlSize
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        let small = controlSize == .small || controlSize == .mini
        configuration.label
            .font(.system(size: small ? 11 : 13, weight: .bold))
            .foregroundStyle(enabled ? UstaTheme.onSignal : UstaTheme.dim2)
            .padding(.horizontal, small ? 10 : 14)
            .padding(.vertical, small ? 4 : 7)
            .background(enabled ? UstaTheme.signal : UstaTheme.raised,
                        in: RoundedRectangle(cornerRadius: UstaTheme.radiusSmall))
            .brightness(configuration.isPressed ? -0.12 : 0)
            .contentShape(Rectangle())
    }
}

/// Everything else: an outlined plate.
struct UstaSecondaryButtonStyle: ButtonStyle {
    @Environment(\.controlSize) private var controlSize
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        let small = controlSize == .small || controlSize == .mini
        configuration.label
            .font(.system(size: small ? 11 : 13, weight: .semibold))
            .foregroundStyle(enabled ? UstaTheme.ink : UstaTheme.dim2)
            .padding(.horizontal, small ? 10 : 14)
            .padding(.vertical, small ? 4 : 7)
            .background(configuration.isPressed ? UstaTheme.raised : UstaTheme.cell,
                        in: RoundedRectangle(cornerRadius: UstaTheme.radiusSmall))
            .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall)
                .strokeBorder(UstaTheme.borderStrong, lineWidth: 1))
            .contentShape(Rectangle())
    }
}

extension ButtonStyle where Self == UstaPrimaryButtonStyle {
    static var ustaPrimary: UstaPrimaryButtonStyle { .init() }
}

extension ButtonStyle where Self == UstaSecondaryButtonStyle {
    static var ustaSecondary: UstaSecondaryButtonStyle { .init() }
}
