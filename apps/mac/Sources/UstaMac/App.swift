import SwiftUI

@main
struct UstaApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @StateObject private var client = UstaClientModel()
    @StateObject private var settings = AppSettings()

    private var daemonIsStale: Bool {
        if let mtime = DaemonSpawner.binaryMtimeMs(), mtime > client.daemonStartedMs + 1000 {
            return true
        }
        guard DaemonSpawner.usesBundledBinary(),
              let app = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String,
              let daemon = client.daemonVersion else { return false }
        return app != daemon
    }

    var body: some Scene {
        WindowGroup("Usta") {
            ContentView()
                .environmentObject(client)
                .environmentObject(settings)
                .frame(minWidth: 900, minHeight: 600)
                .task {
                    delegate.client = client
                    delegate.settings = settings
                    // Nothing here may wait on the Keychain. On an ad-hoc
                    // signed build every rebuild re-prompts for access, and
                    // that dialog can sit unnoticed behind other windows —
                    // so start the daemon with whatever we already have and
                    // let the stored keys arrive later.
                    client.applySocket(settings.socketPath)
                    if settings.autoSpawnDaemon {
                        // Off the main thread: spawning asks the user's shell for
                        // its PATH, which can take a moment.
                        let sock = settings.socketPath
                        let aKey = settings.anthropicKey, gKey = settings.geminiKey
                        let oaKey = settings.openaiKey, oHost = settings.ollamaHost
                        await Task.detached(priority: .userInitiated) {
                            _ = DaemonSpawner.spawn(socket: sock, anthropicKey: aKey,
                                                    geminiKey: gKey, openaiKey: oaKey, ollamaHost: oHost)
                        }.value
                        try? await Task.sleep(nanoseconds: 600_000_000)
                    }
                    await client.ensureConnected()
                    // Auto-restart a STALE daemon: if a daemon from a previous
                    // launch is still holding the socket but its binary has
                    // since been rebuilt, it won't have the latest code. Detect
                    // by comparing the running daemon's start time to the
                    // bundled binary's mtime, and restart if the binary is newer.
                    // An update can be built before the old daemon started, so
                    // a different version counts too.
                    if settings.autoSpawnDaemon, client.connected, client.daemonStartedMs > 0,
                       daemonIsStale {
                        let sock = settings.socketPath
                        let aKey = settings.anthropicKey, gKey = settings.geminiKey
                        let oaKey = settings.openaiKey, oHost = settings.ollamaHost
                        await Task.detached(priority: .userInitiated) {
                            DaemonSpawner.stopByProbe(socket: sock)
                            _ = DaemonSpawner.spawn(socket: sock, anthropicKey: aKey,
                                                    geminiKey: gKey, openaiKey: oaKey, ollamaHost: oHost)
                        }.value
                        try? await Task.sleep(nanoseconds: 800_000_000)
                        await client.connect()
                    }

                    // Now the UI is live, fetch the stored API keys. If they
                    // differ from what the daemon was started with, restart it
                    // so the providers actually have credentials.
                    let before = settings.snapshotKey
                    await settings.loadKeys()
                    // Agents the user kept running through a quit stay: their
                    // daemon was started with these keys already.
                    let kept = await client.listTerminals(workspaceID: "").contains(where: \.alive)
                    if settings.autoSpawnDaemon, settings.snapshotKey != before, !kept {
                        let sock = settings.socketPath
                        let aKey = settings.anthropicKey, gKey = settings.geminiKey
                        let oaKey = settings.openaiKey, oHost = settings.ollamaHost
                        await Task.detached(priority: .userInitiated) {
                            DaemonSpawner.stopByProbe(socket: sock)
                            _ = DaemonSpawner.spawn(socket: sock, anthropicKey: aKey,
                                                    geminiKey: gKey, openaiKey: oaKey, ollamaHost: oHost)
                        }.value
                        try? await Task.sleep(nanoseconds: 800_000_000)
                        await client.connect()
                    }
                }
        }
        .defaultSize(width: 1200, height: 760)
        // Hide the title bar — keep traffic lights, drop the "Usta" text
        // strip. Sidebar header has our brand mark already.
        .windowStyle(.hiddenTitleBar)

        Settings {
            SettingsView()
                .environmentObject(client)
                .environmentObject(settings)
        }
    }
}
