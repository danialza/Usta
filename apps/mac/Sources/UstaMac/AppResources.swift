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

    /// The ready-made teams: in the app, or in the repo under `swift run`.
    static func teamFiles() -> [URL] {
        var places = [Bundle.main.resourceURL].compactMap { $0 }
        var dir = Bundle.main.executableURL?.resolvingSymlinksInPath().deletingLastPathComponent()
        for _ in 0..<6 {
            guard let d = dir else { break }
            places.append(d)
            dir = d.deletingLastPathComponent()
        }
        for place in places {
            let files = (try? FileManager.default.contentsOfDirectory(
                at: place.appendingPathComponent("templates"), includingPropertiesForKeys: nil)) ?? []
            let teams = files.filter { $0.lastPathComponent.hasSuffix(".ustateam.yaml") }
            if !teams.isEmpty { return teams.sorted { $0.lastPathComponent > $1.lastPathComponent } }
        }
        return []
    }

    static func image(_ name: String) -> NSImage? {
        url(name, "png").flatMap { NSImage(contentsOf: $0) }
    }
}
