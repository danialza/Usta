import Foundation

/// The PATH the user has in their own terminal.
///
/// An app opened from Finder gets only `/usr/bin:/bin:/usr/sbin:/sbin`, so
/// CLIs such as `claude` (often in `~/.local/bin`, added in `.zshrc`) are not
/// found. We ask the user's shell once, as a login *and* interactive shell so
/// both `.zprofile` and `.zshrc` are read.
enum LoginShell {
    /// Worked out once per launch. The first read can take a second or more
    /// (it runs the user's shell setup), so never read it on the main thread.
    static let path: String = merge([
        askShell() ?? "",
        ProcessInfo.processInfo.environment["PATH"] ?? "",
        fallback,
    ])

    /// Usual install places, for when the shell can't be asked.
    private static var fallback: String {
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        return ["\(home)/.local/bin", "/opt/homebrew/bin", "/opt/homebrew/sbin",
                "/usr/local/bin", "\(home)/.cargo/bin", "\(home)/.bun/bin",
                "/usr/bin", "/bin", "/usr/sbin", "/sbin"].joined(separator: ":")
    }

    /// Full path of a command, or nil when it isn't installed.
    static func find(_ command: String) -> String? {
        for dir in path.split(separator: ":") {
            let file = "\(dir)/\(command)"
            if FileManager.default.isExecutableFile(atPath: file) { return file }
        }
        return nil
    }

    /// Join PATH lists, keeping the first of each folder.
    static func merge(_ lists: [String]) -> String {
        var seen = Set<Substring>()
        return lists.flatMap { $0.split(separator: ":") }
            .filter { $0.hasPrefix("/") && seen.insert($0).inserted }
            .joined(separator: ":")
    }

    private static let marker = "__USTA_PATH__"

    private static func askShell(timeout: TimeInterval = 5) -> String? {
        let shell = ProcessInfo.processInfo.environment["SHELL"]
            ?? getpwuid(getuid()).map { String(cString: $0.pointee.pw_shell) }
            ?? "/bin/zsh"
        // Written to a file, not a pipe: something started by the user's
        // shell setup could keep a pipe open and block us for good.
        let out = FileManager.default.temporaryDirectory
            .appendingPathComponent("usta-path-\(UUID().uuidString)")
        guard FileManager.default.createFile(atPath: out.path, contents: nil),
              let handle = try? FileHandle(forWritingTo: out) else { return nil }
        defer {
            try? handle.close()
            try? FileManager.default.removeItem(at: out)
        }

        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: shell)
        // printenv rather than "$PATH": the same in zsh, bash and fish.
        proc.arguments = ["-l", "-i", "-c", "echo \(marker); /usr/bin/printenv PATH; echo \(marker)"]
        proc.standardInput = FileHandle.nullDevice
        proc.standardOutput = handle
        proc.standardError = FileHandle.nullDevice
        let done = DispatchSemaphore(value: 0)
        proc.terminationHandler = { _ in done.signal() }
        do { try proc.run() } catch { return nil }
        if done.wait(timeout: .now() + timeout) == .timedOut {
            kill(proc.processIdentifier, SIGKILL)   // interactive shells ignore SIGTERM
            return nil
        }
        guard let text = try? String(contentsOf: out, encoding: .utf8) else { return nil }
        // The setup files may print things of their own; keep what is ours.
        let parts = text.components(separatedBy: marker)
        guard parts.count >= 3 else { return nil }
        let path = parts[1].trimmingCharacters(in: .whitespacesAndNewlines)
        return path.isEmpty ? nil : path
    }
}
