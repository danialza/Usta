import Foundation
import AppKit

/// Detects project type in a workspace and spawns the right "run" command,
/// then opens a browser tab if it's a web app. Best-effort — falls back to
/// opening the folder in Finder when nothing obvious is detected.
enum PreviewRunner {
    enum Kind {
        case viteOrNext(port: Int)       // package.json with vite/next/react
        case nodeScript(file: String)    // package.json scripts.start
        case staticSite(file: String)    // index.html, no build tool
        case rustCargo                   // Cargo.toml
        case pythonApp(file: String)     // main.py / app.py
        case dockerCompose               // docker-compose.yml
        case unknown
    }

    /// Inspect `root` and pick the best command to run the project.
    static func detect(at root: String) -> Kind {
        let fm = FileManager.default
        let pkg = root + "/package.json"
        if fm.fileExists(atPath: pkg),
           let data = try? Data(contentsOf: URL(fileURLWithPath: pkg)),
           let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
            let deps = (obj["dependencies"] as? [String: Any]) ?? [:]
            let devDeps = (obj["devDependencies"] as? [String: Any]) ?? [:]
            let all = deps.merging(devDeps) { a, _ in a }
            if all["vite"] != nil { return .viteOrNext(port: 5173) }
            if all["next"] != nil { return .viteOrNext(port: 3000) }
            if let scripts = obj["scripts"] as? [String: String], scripts["dev"] != nil {
                return .viteOrNext(port: 5173)
            }
            if let scripts = obj["scripts"] as? [String: String], scripts["start"] != nil {
                return .nodeScript(file: "npm start")
            }
        }
        if fm.fileExists(atPath: root + "/Cargo.toml") { return .rustCargo }
        if fm.fileExists(atPath: root + "/docker-compose.yml") ||
           fm.fileExists(atPath: root + "/docker-compose.yaml") {
            return .dockerCompose
        }
        for py in ["main.py", "app.py", "server.py"] {
            if fm.fileExists(atPath: root + "/" + py) { return .pythonApp(file: py) }
        }
        if fm.fileExists(atPath: root + "/index.html") {
            return .staticSite(file: "index.html")
        }
        return .unknown
    }

    struct Plan {
        let root: String
        /// What goes to Terminal. Nil = just open the folder.
        let command: String?
        /// The same for the user, with what `npm run` really starts.
        let shown: String
        var opens: (seconds: Double, url: String)? = nil
    }

    static func plan(at root: String) -> Plan {
        func npm(_ script: String, port: Int) -> Plan {
            let cmd = "npm install --silent 2>/dev/null; npm run \(script)"
            return Plan(root: root, command: cmd,
                        shown: "\(cmd)\n\(script): \(npmScript(script, at: root) ?? "(missing)")",
                        opens: (4, "http://localhost:\(port)"))
        }
        func plain(_ cmd: String, opens: (Double, String)? = nil) -> Plan {
            Plan(root: root, command: cmd, shown: cmd, opens: opens.map { (seconds: $0.0, url: $0.1) })
        }
        switch detect(at: root) {
        case .viteOrNext(let port): return npm("dev", port: port)
        case .nodeScript:           return npm("start", port: 3000)
        case .staticSite:           return plain("python3 -m http.server 8000", opens: (1, "http://localhost:8000"))
        case .rustCargo:            return plain("cargo run --release")
        case .pythonApp(let f):     return plain("python3 \(f)")
        case .dockerCompose:        return plain("docker compose up", opens: (6, "http://localhost:8080"))
        case .unknown:              return Plan(root: root, command: nil, shown: "")
        }
    }

    private static func npmScript(_ name: String, at root: String) -> String? {
        guard let data = try? Data(contentsOf: URL(fileURLWithPath: root + "/package.json")),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        return (obj["scripts"] as? [String: Any])?[name] as? String
    }

    // The first run of a command in a project asks; a changed one asks again.
    private static func key(_ workspaceID: String) -> String { "usta.run.\(workspaceID)" }

    static func isAllowed(_ plan: Plan, workspaceID: String) -> Bool {
        plan.command == nil || UserDefaults.standard.string(forKey: key(workspaceID)) == plan.shown
    }

    static func allow(_ plan: Plan, workspaceID: String) {
        UserDefaults.standard.set(plan.shown, forKey: key(workspaceID))
    }

    /// Start the command in Terminal + open the browser after a short delay if
    /// it's a web project. Returns immediately.
    static func run(_ plan: Plan) {
        guard let cmd = plan.command else {
            NSWorkspace.shared.open(URL(fileURLWithPath: plan.root))
            return
        }
        spawnShell(cwd: plan.root, cmd: cmd)
        if let o = plan.opens { openAfter(seconds: o.seconds, url: o.url) }
    }

    private static func spawnShell(cwd: String, cmd: String) {
        // Launch in Terminal.app so the user can see output + Ctrl-C to stop.
        // The folder's name is quoted for the shell, then the whole line is
        // handed over as an argument, so neither can be read as code.
        let line = "cd '\(cwd.replacingOccurrences(of: "'", with: "'\\''"))' && \(cmd)"
        let script = """
        on run argv
            tell application "Terminal"
                activate
                do script (item 1 of argv)
            end tell
        end run
        """
        let task = Process()
        task.executableURL = URL(fileURLWithPath: "/usr/bin/osascript")
        task.arguments = ["-e", script, line]
        try? task.run()
    }

    private static func openAfter(seconds: Double, url: String) {
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds) {
            if let u = URL(string: url) { NSWorkspace.shared.open(u) }
        }
    }
}
