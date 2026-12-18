import SwiftUI

/// The Usta mark, drawn as shapes so it is sharp at any size: an isometric U,
/// two folded panes standing on a diamond base. The corners and colours come
/// from brand/build.py (run it and copy `MARK` here if the mark changes), on
/// a 64 grid.
struct UstaLogo: View {
    var size: CGFloat = 24

    /// (top colour, bottom colour, corners).
    private static let parts: [(UInt32, UInt32, [(CGFloat, CGFloat)])] = [
        (0x2FF3DD, 0x3FA6FF, [(3.0, 11.402), (8.963, 14.546), (8.963, 45.443), (3.0, 41.974)]),
        (0x2FF3DD, 0x3FA6FF, [(8.854, 4.355), (24.682, 13.679), (24.682, 39.697), (15.901, 44.576), (15.901, 18.015), (8.854, 14.221)]),
        (0xFF5F9E, 0xC44DFF, [(61.0, 11.402), (55.037, 14.546), (55.037, 45.443), (61.0, 41.974)]),
        (0xFF5F9E, 0xC44DFF, [(55.146, 4.355), (39.318, 13.679), (39.318, 39.697), (48.099, 44.576), (48.099, 18.015), (55.146, 14.221)]),
        (0x5560F0, 0x7C4AE2, [(11.781, 47.611), (24.682, 40.348), (32.0, 44.684), (32.0, 59.645)]),
        (0xB650FF, 0x9A45F0, [(32.0, 44.684), (39.318, 40.348), (52.219, 47.611), (32.0, 59.645)]),
    ]

    var body: some View {
        Canvas { ctx, sz in
            let k = sz.width / 64
            for (top, bottom, pts) in Self.parts {
                var path = Path()
                path.addLines(pts.map { CGPoint(x: $0.0 * k, y: $0.1 * k) })
                path.closeSubpath()
                let box = path.boundingRect
                ctx.fill(path, with: .linearGradient(
                    Gradient(colors: [Color(hex: top), Color(hex: bottom)]),
                    startPoint: CGPoint(x: box.midX, y: box.minY),
                    endPoint: CGPoint(x: box.midX, y: box.maxY)))
            }
        }
        .frame(width: size, height: size)
        .accessibilityLabel("Usta")
    }
}
