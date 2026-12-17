import AppKit

/// Finds files shipped with the app.
///
/// SwiftPM's generated `Bundle.module` is not used on purpose: it only looks
/// at the root of the .app (where a signed app may not keep files) and at the
/// build folder of the Mac that compiled it, and crashes when neither exists.
enum AppResources {
    private static let bundleName = "UstaMac_UstaMac.bundle"

    static func url(_ name: String, _ ext: String) -> URL? {
        let places = [
            // Usta.app/Contents/Resources (release builds)
            Bundle.main.resourceURL,
            // Next to the binary (`swift run`)
            Bundle.main.executableURL?.deletingLastPathComponent(),
        ]
        for place in places.compactMap({ $0 }) {
            if let bundle = Bundle(url: place.appendingPathComponent(bundleName)),
               let url = bundle.url(forResource: name, withExtension: ext) {
                return url
            }
        }
        return Bundle.main.url(forResource: name, withExtension: ext)
    }

    static func image(_ name: String) -> NSImage? {
        url(name, "png").flatMap { NSImage(contentsOf: $0) }
    }
}
