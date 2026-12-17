import AppKit
import UstaProto

/// Quitting Usta must not leave agents working, and spending tokens, where
/// nobody can see them. The user may still choose to let them finish.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    var client: UstaClientModel?
    var settings: AppSettings?

    private static let alwaysStopKey = "usta.quitStopsAgents"

    func applicationShouldTerminateAfterLastWindowClosed(_ app: NSApplication) -> Bool { true }

    func applicationShouldTerminate(_ app: NSApplication) -> NSApplication.TerminateReply {
        guard let client, let settings, client.connected else { return .terminateNow }
        Task {
            app.reply(toApplicationShouldTerminate: await finish(client, settings))
        }
        return .terminateLater
    }

    /// False = the user changed their mind.
    private func finish(_ client: UstaClientModel, _ settings: AppSettings) async -> Bool {
        let running = await client.listTerminals(workspaceID: "").filter(\.alive)
        if !running.isEmpty && !UserDefaults.standard.bool(forKey: Self.alwaysStopKey) {
            let alert = NSAlert()
            alert.messageText = running.count == 1
                ? "One terminal is still running" : "\(running.count) terminals are still running"
            let names = Set(running.map(\.role)).filter { !$0.isEmpty }.sorted().map { "@\($0)" }
            alert.informativeText = (names.isEmpty ? "" : names.joined(separator: ", ") + ".\n\n")
                + "If you keep them running, they go on working and using tokens in the background until you open Usta again and stop them."
            alert.addButton(withTitle: "Stop and Quit")
            alert.addButton(withTitle: "Cancel")
            alert.addButton(withTitle: "Keep Running")
            alert.showsSuppressionButton = true
            alert.suppressionButton?.title = "Always stop them, don't ask"
            NSApp.activate()
            switch alert.runModal() {
            case .alertFirstButtonReturn:
                if alert.suppressionButton?.state == .on {
                    UserDefaults.standard.set(true, forKey: Self.alwaysStopKey)
                }
            case .alertThirdButtonReturn: return true
            default: return false
            }
        }
        if settings.autoSpawnDaemon {
            // Ours to stop, and with it every agent.
            let socket = settings.socketPath
            await Task.detached { DaemonSpawner.stopByProbe(socket: socket) }.value
        } else {
            for t in running { await client.closeTerminal(id: t.id) }
        }
        return true
    }
}
