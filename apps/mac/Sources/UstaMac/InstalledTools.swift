import SwiftUI
import AppKit

/// A command-line tool Usta works with, and how it is on this Mac.
struct InstalledTool: Identifiable, Sendable {
    let command: String
    let name: String
    let what: String
    /// Puts it on this Mac, run in Terminal.
    let install: String
    var path: String? = nil
    var version = ""
    /// Nil when it has no account, or we could not tell.
    var signedIn: Bool? = nil
    var account = ""
    var id: String { command }

    static let known: [InstalledTool] = [
        .init(command: "claude", name: "Claude Code", what: "Plans teams and runs Claude roles on your Claude plan",
              install: "curl -fsSL https://claude.ai/install.sh | bash"),
        .init(command: "codex", name: "Codex", what: "Runs OpenAI roles on your ChatGPT plan",
              install: "npm i -g @openai/codex"),
        .init(command: "gemini", name: "Gemini CLI", what: "Runs Gemini roles",
              install: "npm i -g @google/gemini-cli"),
        .init(command: "aider", name: "Aider", what: "Runs roles on a model on this Mac, with Ollama",
              install: "pipx install aider-chat"),
        .init(command: "ollama", name: "Ollama", what: "Keeps models on this Mac, free",
              install: "brew install ollama"),
        .init(command: "git", name: "Git", what: "Gives each role its own copy of the project",
              install: "xcode-select --install"),
    ]

    /// Look at this Mac. Runs the tools, so never on the main thread.
    func checked() -> InstalledTool {
        var t = self
        t.path = LoginShell.find(command)
        guard let path = t.path else { return t }
        let said = Self.run(path, ["--version"]).text
        t.version = said.split(whereSeparator: \.isNewline).first
            .flatMap { $0.firstMatch(of: /[0-9]+(\.[0-9]+)+/) }.map { String($0.0) } ?? ""
        switch command {
        case "claude":
            let out = Self.run(path, ["auth", "status"]).text
            if let d = out.data(using: .utf8),
               let o = try? JSONSerialization.jsonObject(with: d) as? [String: Any] {
                t.signedIn = o["loggedIn"] as? Bool
                if let plan = o["subscriptionType"] as? String { t.account = "\(plan.capitalized) plan" }
            }
        case "codex":
            let out = Self.run(path, ["login", "status"])
            if out.status >= 0 { t.signedIn = out.status == 0 }
        default: break
        }
        return t
    }

    /// Run a tool for a few seconds at most. Status is -1 if it didn't finish.
    private static func run(_ path: String, _ args: [String]) -> (status: Int32, text: String) {
        // Into a file: a child left behind could keep a pipe open for good.
        let out = FileManager.default.temporaryDirectory.appendingPathComponent("usta-tool-\(UUID().uuidString)")
        guard FileManager.default.createFile(atPath: out.path, contents: nil),
              let handle = try? FileHandle(forWritingTo: out) else { return (-1, "") }
        defer { try? handle.close(); try? FileManager.default.removeItem(at: out) }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: path)
        p.arguments = args
        // Scripts such as codex look for node on the PATH.
        var env = ProcessInfo.processInfo.environment
        env["PATH"] = LoginShell.path
        p.environment = env
        p.currentDirectoryURL = FileManager.default.temporaryDirectory
        p.standardInput = FileHandle.nullDevice
        p.standardOutput = handle
        p.standardError = FileHandle.nullDevice
        let done = DispatchSemaphore(value: 0)
        p.terminationHandler = { _ in done.signal() }
        do { try p.run() } catch { return (-1, "") }
        if done.wait(timeout: .now() + 8) == .timedOut { p.terminate(); return (-1, "") }
        return (p.terminationStatus, (try? String(contentsOf: out, encoding: .utf8)) ?? "")
    }
}

/// What Usta found on this Mac, and how to get the rest.
struct InstalledToolsBox: View {
    @State private var tools: [InstalledTool] = []
    @State private var checking = false
    @State private var copied: String? = nil

    var body: some View {
        GroupBox("On this Mac") {
            VStack(alignment: .leading, spacing: 10) {
                Text("One of the first four is enough. Claude Code with a Claude plan needs no API key.")
                    .font(.caption2).foregroundStyle(.secondary)
                ForEach(tools) { row($0) }
                HStack(spacing: 8) {
                    Button("Check again") { Task { await check() } }.disabled(checking)
                    if checking { ProgressView().controlSize(.small) }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.vertical, 4)
        }
        .task { await check() }
    }

    private func row(_ t: InstalledTool) -> some View {
        HStack(alignment: .top, spacing: 8) {
            let ready = t.path != nil && t.signedIn != false
            Image(systemName: t.path == nil ? "circle.dashed" : ready ? "checkmark.circle.fill" : "exclamationmark.circle.fill")
                .foregroundStyle(t.path == nil ? Color.secondary : ready ? UstaTheme.ok : UstaTheme.warn)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(t.name).font(.callout.weight(.medium))
                    Text(t.version).font(.caption2).foregroundStyle(.tertiary)
                }
                Text(t.what).font(.caption2).foregroundStyle(.secondary)
                if t.path != nil, t.signedIn == false {
                    Text("Not signed in: run `\(t.command)\(t.command == "codex" ? " login" : "")` in Terminal.")
                        .font(.caption2).foregroundStyle(UstaTheme.warn)
                }
            }
            .help(t.path ?? "Not found on your PATH")
            Spacer(minLength: 8)
            if t.path != nil {
                Text(t.account.isEmpty ? (t.signedIn == true ? "signed in" : "installed") : t.account)
                    .font(.caption2).foregroundStyle(.secondary)
            } else if !checking {
                Button(copied == t.id ? "Copied" : "Copy install command") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(t.install, forType: .string)
                    copied = t.id
                }
                .controlSize(.small)
                .help(t.install)
            }
        }
    }

    private func check() async {
        if tools.isEmpty { tools = InstalledTool.known }
        checking = true
        await withTaskGroup(of: InstalledTool.self) { group in
            for t in InstalledTool.known {
                group.addTask { await Task.detached { t.checked() }.value }
            }
            for await t in group {
                if let i = tools.firstIndex(where: { $0.id == t.id }) { tools[i] = t }
            }
        }
        checking = false
    }
}
