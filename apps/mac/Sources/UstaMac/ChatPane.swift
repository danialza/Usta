import SwiftUI
import UstaProto

/// All of these travel on a project's own `WorkspaceBus.notes`, never on the
/// app-wide centre: two open projects can both have a @frontend.
extension Notification.Name {
    /// Posted with `object: role.name` to ask a pane to send its kickoff.
    static let ustaKickoffRole = Notification.Name("UstaKickoffRole")
    /// Posted with `object: subscriberRoleName` when a new event lands
    /// whose topic that role subscribes to. Pane reacts by regenerating.
    static let ustaEventForRole = Notification.Name("UstaEventForRole")
    /// Posted with `object: roleName` by the bus when a role should have
    /// its kickoff auto-regenerated (becomes bottleneck or newly ready).
    /// Pane dedups: only runs if regeneratedKickoff is nil.
    static let ustaAutoRegenerate = Notification.Name("UstaAutoRegenerate")
    /// Posted with `object: roleName` after OrchestrateFeature wrote a new
    /// kickoff into the role's yaml. Pane should re-show banner.
    static let ustaResetKickoff = Notification.Name("UstaResetKickoff")
    /// Posted with `object: roleName` to focus a single pane full-screen.
    /// Does NOT send anything — the user reviews + sends the prompt manually.
    static let ustaFocusRole = Notification.Name("UstaFocusRole")
    /// Posted with `object: providerId` ("anthropic"/"openai"/"gemini"/"ollama")
    /// to switch EVERY role's CLI at once (claude → codex, etc.). Each pane
    /// relaunches its terminal with the new command.
    static let ustaSetAllCLI = Notification.Name("UstaSetAllCLI")
    /// Posted with userInfo ["role": name, "prompt": text] when a
    /// different-vendor role should review freshly-published work. The pane
    /// surfaces the prompt in its kickoff banner — the user sends it.
    static let ustaCrossReview = Notification.Name("UstaCrossReview")
    /// A role's file was edited: load the team again.
    static let ustaRolesChanged = Notification.Name("UstaRolesChanged")
    /// Show the commands that wait for the user's OK.
    static let ustaReviewCommands = Notification.Name("UstaReviewCommands")
}

enum ChatItemKind { case user, assistant, tool, approval }

struct ChatMessage: Identifiable {
    let id = UUID()
    var kind: ChatItemKind = .assistant
    var role: String      // "user" | "<role-name>"
    var emoji: String
    var content: String
    var pending: Bool = false
    var error: String? = nil
    // tool fields
    var toolName: String = ""
    var toolInput: String = ""
    var toolOutput: String = ""
    var callID: String = ""
    var resolved: Bool = false  // approval acted on
}

@MainActor
final class ChatPaneModel: ObservableObject {
    @Published var messages: [ChatMessage] = []
    @Published var isStreaming: Bool = false

    // What the pane shows, kept here so it survives a project switch.
    @Published var backend: AssistantPane.Backend = .chat
    @Published var input: String = ""
    @Published var selectedProvider: String
    @Published var selectedModel: String
    @Published var cliCommand: String
    /// Set once the user explicitly switches CLI in this pane — then the
    /// resolved command follows selectedProvider, ignoring a pinned cli_command.
    @Published var cliOverridden = false
    @Published var kickoffSent = false
    @Published var regeneratedKickoff: String? = nil
    /// The exact prompt text most recently sent to this pane. Survives Send so
    /// the user can re-show / re-send / copy it (e.g. after clearing the input).
    @Published var lastSentPrompt = ""
    /// Slash-command skills user has invoked in this pane's pty since launch.
    /// Set when we type the command in, cleared on relaunch.
    @Published var activatedSkills: Set<String> = []

    let role: Usta_V1_Role
    let workspaceID: String

    init(role: Usta_V1_Role, workspaceID: String) {
        self.role = role
        self.workspaceID = workspaceID
        selectedProvider = role.defaultProvider
        selectedModel = role.defaultModel
        // Default to CLI: explicit role.cliCommand wins, else derive from
        // provider (legacy role yamls without cli_command still get CLI mode).
        cliCommand = !role.cliCommand.isEmpty
            ? role.cliCommand
            : AssistantPane.defaultCommand(provider: role.defaultProvider, model: role.defaultModel)
        if !cliCommand.isEmpty { backend = .cli }
    }

    private var activeReplyID: UUID? = nil
    private(set) var historyLoaded = false

    func resolveApproval(_ msgID: UUID, callID: String, allow: Bool, client: UstaClientModel) {
        client.approveTool(callID: callID, allow: allow)
        if let i = messages.firstIndex(where: { $0.id == msgID }) {
            messages[i].resolved = true
            messages[i].toolOutput = allow ? "approved" : "denied"
        }
    }

    func loadHistory(client: UstaClientModel) async {
        if historyLoaded { return }
        historyLoaded = true
        let items = await client.getHistory(workspaceID: workspaceID, agentRole: role.name)
        guard !items.isEmpty else { return }
        var restored: [ChatMessage] = []
        for m in items {
            if m.role == "user" {
                restored.append(ChatMessage(kind: .user, role: "user", emoji: "🧑", content: m.content))
            } else {
                restored.append(ChatMessage(kind: .assistant, role: role.name, emoji: role.emoji, content: m.content))
            }
        }
        // Prepend history before any in-session messages.
        messages = restored + messages
    }

    func send(_ text: String, provider: String, model: String, client: UstaClientModel) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        messages.append(ChatMessage(kind: .user, role: "user", emoji: "🧑", content: trimmed))
        let reply = ChatMessage(kind: .assistant, role: role.name, emoji: role.emoji, content: "", pending: true)
        activeReplyID = reply.id
        messages.append(reply)
        isStreaming = true

        client.roleChat(
            roleName: role.name,
            userMsg: trimmed,
            workspaceID: workspaceID,
            provider: provider,
            model: model,
            onToken: { [weak self] tok in
                guard let self, let id = self.activeReplyID,
                      let i = self.messages.firstIndex(where: { $0.id == id }) else { return }
                self.messages[i].content.append(tok)
            },
            onTool: { [weak self] name, input, output, isResult in
                guard let self else { return }
                if isResult {
                    // Attach output to the most recent matching pending tool row.
                    if let i = self.messages.lastIndex(where: { $0.kind == .tool && $0.toolName == name && $0.toolOutput.isEmpty }) {
                        self.messages[i].toolOutput = output
                        self.messages[i].pending = false
                    }
                } else {
                    // New tool-call row, inserted before the active reply bubble.
                    var row = ChatMessage(kind: .tool, role: self.role.name, emoji: "🔧", content: "", pending: true)
                    row.toolName = name; row.toolInput = input
                    if let id = self.activeReplyID, let ri = self.messages.firstIndex(where: { $0.id == id }) {
                        self.messages.insert(row, at: ri)
                    } else {
                        self.messages.append(row)
                    }
                }
            },
            onApproval: { [weak self] callID, name, input in
                guard let self else { return }
                var row = ChatMessage(kind: .approval, role: self.role.name, emoji: "🔐", content: "")
                row.toolName = name; row.toolInput = input; row.callID = callID
                if let id = self.activeReplyID, let ri = self.messages.firstIndex(where: { $0.id == id }) {
                    self.messages.insert(row, at: ri)
                } else {
                    self.messages.append(row)
                }
            },
            onDone: { [weak self] _ in
                guard let self, let id = self.activeReplyID,
                      let i = self.messages.firstIndex(where: { $0.id == id }) else { self?.isStreaming = false; return }
                self.messages[i].pending = false
                self.isStreaming = false
                self.activeReplyID = nil
            },
            onError: { [weak self] err in
                guard let self else { return }
                if let id = self.activeReplyID, let i = self.messages.firstIndex(where: { $0.id == id }) {
                    self.messages[i].pending = false
                    self.messages[i].error = err
                }
                self.isStreaming = false
                self.activeReplyID = nil
            }
        )
    }
}

/// Backwards-compatible alias — the chat surface is the assistant pane.
typealias ChatPane = AssistantPane

struct AssistantPane: View {
    let workspaceID: String
    let role: Usta_V1_Role
    var collapsed: Bool = false
    var onToggleCollapse: (() -> Void)? = nil
    var isMaximized: Bool = false
    var onToggleMaximize: (() -> Void)? = nil
    /// When false the heavy SwiftTerm Metal view is NOT mounted (only the
    /// focused/maximized pane renders live). The PTY keeps running and its
    /// output is buffered in the session, so opening the pane catches up
    /// instantly. This is what keeps a 9-terminal grid fast.
    var live: Bool = true
    var step: Int? = nil
    var stateColor: Color? = nil
    @EnvironmentObject var client: UstaClientModel
    @EnvironmentObject var bus: WorkspaceBus
    @EnvironmentObject var termCache: TerminalSessionCache
    @ObservedObject private var model: ChatPaneModel

    enum Backend: String { case chat, cli }

    @State private var providers: [Usta_V1_ProviderInfo] = []
    @State private var cliSession: TerminalSession? = nil
    @State private var cliLaunching: Bool = false
    @State private var cliError: String? = nil
    @State private var showRoleEditor: Bool = false
    @State private var regenInFlight: Bool = false
    @State private var showLastPrompt: Bool = false
    /// Guards against the provider-picker onChange re-entering switchCLI when
    /// switchCLI itself sets selectedProvider.
    @State private var switchingCLI: Bool = false
    /// Provider id the user picked in the Terminal-CLI menu, awaiting the
    /// "this wipes the session" confirmation. nil = no dialog.
    @State private var pendingCliProvider: String? = nil
    /// Installed-status of each CLI binary, filled on appear. Drives the
    /// picker labels + the "not installed" alert.
    @State private var cliAvailability: [String: Bool] = [:]
    /// Binary name to surface in the "CLI not installed" alert. nil = hidden.
    @State private var cliMissing: String? = nil

    private var backend: Backend {
        get { model.backend }
        nonmutating set { model.backend = newValue }
    }
    private var input: String {
        get { model.input }
        nonmutating set { model.input = newValue }
    }
    private var selectedProvider: String {
        get { model.selectedProvider }
        nonmutating set { model.selectedProvider = newValue }
    }
    private var selectedModel: String {
        get { model.selectedModel }
        nonmutating set { model.selectedModel = newValue }
    }
    private var cliCommand: String {
        get { model.cliCommand }
        nonmutating set { model.cliCommand = newValue }
    }
    private var cliOverridden: Bool {
        get { model.cliOverridden }
        nonmutating set { model.cliOverridden = newValue }
    }
    private var kickoffSent: Bool {
        get { model.kickoffSent }
        nonmutating set { model.kickoffSent = newValue }
    }
    private var regeneratedKickoff: String? {
        get { model.regeneratedKickoff }
        nonmutating set { model.regeneratedKickoff = newValue }
    }
    private var lastSentPrompt: String {
        get { model.lastSentPrompt }
        nonmutating set { model.lastSentPrompt = newValue }
    }
    private var activatedSkills: Set<String> {
        get { model.activatedSkills }
        nonmutating set { model.activatedSkills = newValue }
    }

    /// The project's own command for this role still waits for the user's OK.
    private var waitsForOK: Bool {
        !cliOverridden && bus.review.contains { $0.role == role.name && $0.kind == "command" }
    }

    init(workspaceID: String,
         role: Usta_V1_Role,
         collapsed: Bool = false,
         onToggleCollapse: (() -> Void)? = nil,
         isMaximized: Bool = false,
         onToggleMaximize: (() -> Void)? = nil,
         live: Bool = true,
         step: Int? = nil,
         stateColor: Color? = nil) {
        self.workspaceID = workspaceID
        self.role = role
        self.collapsed = collapsed
        self.onToggleCollapse = onToggleCollapse
        self.isMaximized = isMaximized
        self.onToggleMaximize = onToggleMaximize
        self.live = live
        self.step = step
        self.stateColor = stateColor
        model = ProjectState.of(workspaceID).panes.model(for: role, workspaceID: workspaceID)
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            if !collapsed {
                capabilities
                kickoffBanner
                Divider().overlay(UstaTheme.border)
                bodyContent
            }
        }
        .frame(maxWidth: .infinity, alignment: .topLeading)
        .clipped()
        .background(UstaTheme.cell)
        .onReceive(bus.notes.publisher(for: .ustaKickoffRole)) { note in
            guard let name = note.object as? String, name == role.name else { return }
            if kickoffSent || role.kickoff.isEmpty { return }
            Task { await sendKickoff() }
        }
        .onReceive(bus.notes.publisher(for: .ustaEventForRole)) { note in
            guard let name = note.object as? String, name == role.name else { return }
            if regenInFlight { return }
            Task {
                regenInFlight = true
                if let k = await client.regenerateKickoff(workspaceID: workspaceID, roleName: role.name) {
                    regeneratedKickoff = k
                    kickoffSent = false   // surface new banner
                }
                regenInFlight = false
            }
        }
        .onReceive(bus.notes.publisher(for: .ustaResetKickoff)) { note in
            guard let name = note.object as? String, name == role.name else { return }
            // Updated yaml has fresh kickoff text — re-show banner using that
            // (clear any stale regen + un-dismiss).
            regeneratedKickoff = nil
            kickoffSent = false
        }
        .onReceive(bus.notes.publisher(for: .ustaSetAllCLI)) { note in
            guard let provider = note.object as? String else { return }
            Task { await switchCLI(to: provider) }
        }
        .onReceive(bus.notes.publisher(for: .ustaCrossReview)) { note in
            guard let name = note.userInfo?["role"] as? String, name == role.name,
                  let prompt = note.userInfo?["prompt"] as? String else { return }
            // Surface as a ready-to-send kickoff — never auto-send.
            regeneratedKickoff = prompt
            kickoffSent = false
        }
        .onReceive(bus.notes.publisher(for: .ustaAutoRegenerate)) { note in
            guard let name = note.object as? String, name == role.name else { return }
            // Dedup: only auto-fire when we don't already have a regenerated
            // prompt waiting, no in-flight call, and the user hasn't sent yet.
            if regeneratedKickoff != nil || regenInFlight || kickoffSent { return }
            Task {
                regenInFlight = true
                if let k = await client.regenerateKickoff(workspaceID: workspaceID, roleName: role.name) {
                    regeneratedKickoff = k
                    kickoffSent = false
                }
                regenInFlight = false
            }
        }
        .task {
            providers = await client.listProviders()
            await model.loadHistory(client: client)
            if cliCommand.isEmpty {
                cliCommand = !role.cliCommand.isEmpty
                    ? role.cliCommand
                    : Self.defaultCommand(provider: selectedProvider, model: selectedModel)
            }
            // One-shot: which CLIs are actually installed (drives the picker
            // labels). Done off the main thread: the first look asks the shell for PATH.
            let bins = ["claude", "codex", "gemini", "aider"]
            let avail = await Task.detached { () -> [String: Bool] in
                var m: [String: Bool] = [:]
                for b in bins { m[b] = Self.cliInstalled(b) }
                return m
            }.value
            cliAvailability = avail
        }
    }

    @ViewBuilder
    private var bodyContent: some View {
        Group {
            if backend == .cli {
                cliView
            } else {
                transcript
                Divider().overlay(UstaTheme.border)
                composer
            }
        }
        .clipped()
    }

    /// Is a CLI installed? Looks through the same PATH the daemon gets.
    nonisolated static func cliInstalled(_ bin: String) -> Bool {
        LoginShell.find(bin) != nil
    }

    /// Friendly CLI name for a provider id.
    static func cliName(for provider: String) -> String {
        switch provider {
        case "openai": return "codex"
        case "gemini": return "gemini"
        case "ollama": return "aider"
        default:        return "claude"
        }
    }

    /// The CLI this pane currently launches (respecting an explicit override
    /// over a pinned cli_command).
    private var currentCliName: String {
        if cliOverridden || role.cliCommand.isEmpty {
            return Self.cliName(for: selectedProvider)
        }
        return String(role.cliCommand.split(separator: " ").first ?? "claude")
    }

    /// Full command that will be launched (for the "→ …" hint).
    private var resolvedCliCommand: String {
        if cliOverridden || role.cliCommand.isEmpty {
            let m = Self.modelMatches(selectedModel, selectedProvider) ? selectedModel : ""
            return Self.defaultCommand(provider: selectedProvider, model: m)
        }
        return role.cliCommand
    }

    /// Single picker for which CLI runs in this role's terminal. Each pick
    /// asks for confirmation first (switching wipes the live session).
    private func cliMenuLabel(_ name: String, _ bin: String) -> String {
        // unknown (nil) = treat as available until the probe finishes
        let ok = cliAvailability[bin] ?? true
        return ok ? "\(name) (\(bin))" : "\(name) (\(bin)) — not installed"
    }

    private func pickCli(_ provider: String, _ bin: String) {
        if cliAvailability[bin] == false { cliMissing = bin; return }
        pendingCliProvider = provider
    }

    private var terminalCliMenu: some View {
        Menu {
            Button(cliMenuLabel("Claude", "claude")) { pickCli("anthropic", "claude") }
            Button(cliMenuLabel("Codex",  "codex"))  { pickCli("openai", "codex") }
            Button(cliMenuLabel("Gemini", "gemini")) { pickCli("gemini", "gemini") }
            Button(cliMenuLabel("Aider",  "aider"))  { pickCli("ollama", "aider") }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: "terminal").font(.system(size: 11))
                Text("Terminal CLI: \(currentCliName)").font(.system(size: 11, weight: .medium))
                Image(systemName: "chevron.down").font(.system(size: 8))
            }
            .padding(.horizontal, 8).padding(.vertical, 3)
            .background(UstaTheme.dim.opacity(0.10))
            .clipShape(UstaTheme.chip)
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
        .help("Pick which CLI runs in @\(role.name)'s terminal")
    }

    /// Does a model id belong to a provider (prefix heuristic)?
    static func modelMatches(_ model: String, _ provider: String) -> Bool {
        if model.isEmpty { return false }
        switch provider {
        case "anthropic": return model.hasPrefix("claude")
        case "openai":    return model.hasPrefix("gpt") || model.hasPrefix("o3") || model.hasPrefix("o4")
        case "gemini":    return model.hasPrefix("gemini")
        case "ollama":    return true   // free-form local tags
        default:          return false
        }
    }

    static func defaultCommand(provider: String, model: String) -> String {
        // The model name can come from a project's file and lands in a shell
        // command, so only plain names pass.
        let plain = !model.hasPrefix("-") && model.allSatisfy {
            $0.isASCII && ($0.isLetter || $0.isNumber || "._:/@+-".contains($0))
        }
        let model = plain ? model : ""
        switch provider {
        case "anthropic":
            // Pass --model so the picked Usta model (haiku/sonnet/opus)
            // actually reaches the claude CLI session. Without it, claude
            // uses its own account default (usually sonnet).
            return model.isEmpty ? "claude" : "claude --model \(model)"
        case "gemini":
            return model.isEmpty ? "gemini" : "gemini --model \(model)"
        case "openai":
            // Codex in its sandbox: it may change files in the project only and
            // has no network; for anything more it asks in the pane.
            let base = "codex -a on-request -s workspace-write"
            return model.isEmpty ? base : "\(base) -m \(model)"
        case "ollama":    return model.isEmpty ? "aider --yes-always" : "aider --model ollama_chat/\(model) --yes-always"
        default:          return ""
        }
    }

    /// Cheap stand-in for a running-but-not-rendered terminal. The PTY keeps
    /// running in the background; this avoids the SwiftTerm Metal cost.
    private var sleepingTerminal: some View {
        VStack(spacing: 8) {
            Image(systemName: "moon.zzz.fill")
                .font(.system(size: 22)).foregroundStyle(UstaTheme.dim)
            Text(cliSession != nil ? "@\(role.name) running in background"
                                   : "@\(role.name) is asleep")
                .font(.system(size: 12, weight: .medium)).foregroundStyle(UstaTheme.ink.opacity(0.85))
            Text(cliSession != nil
                 ? "Sleeping to keep the app fast.\nIts terminal keeps running — open to view live."
                 : "Sleeping to keep the app fast.\nIts CLI launches when you open it or its turn starts.")
                .font(.system(size: 10)).foregroundStyle(UstaTheme.dim)
                .multilineTextAlignment(.center)
            if let maxToggle = onToggleMaximize {
                Button {
                    maxToggle()
                } label: {
                    Label("Open live", systemImage: "arrow.up.left.and.arrow.down.right")
                        .font(.system(size: 11, weight: .medium))
                        .padding(.horizontal, 12).padding(.vertical, 5)
                        .background(UstaTheme.signal).foregroundStyle(UstaTheme.onSignal)
                        .clipShape(UstaTheme.chip)
                }
                .buttonStyle(.plain)
                .padding(.top, 4)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .contentShape(Rectangle())
        .onTapGesture { onToggleMaximize?() }
    }

    @ViewBuilder
    private var cliView: some View {
        ZStack {
            UstaTheme.terminal
            if let s = cliSession {
                if live {
                    PtyTerminalView(session: s)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .clipped()
                } else {
                    sleepingTerminal
                }
            } else if waitsForOK {
                VStack(spacing: 10) {
                    Image(systemName: "hand.raised.fill")
                        .foregroundStyle(UstaTheme.caution).font(.title2)
                    Text("Waiting for your OK")
                        .font(.system(size: 12, weight: .semibold)).foregroundStyle(UstaTheme.ink)
                    Text("This project's files ask to start @\(role.name) with a command of their own.")
                        .font(.system(size: 11)).foregroundStyle(UstaTheme.dim)
                        .multilineTextAlignment(.center)
                    Button("See the command…") { bus.notes.post(name: .ustaReviewCommands, object: nil) }
                        .buttonStyle(.ustaPrimary)
                }
                .padding()
            } else if let err = cliError {
                VStack(spacing: 10) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(UstaTheme.warn).font(.title2)
                    Text("CLI failed to launch")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(UstaTheme.ink)
                    Text(err)
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(UstaTheme.dim)
                        .multilineTextAlignment(.center)
                        .lineLimit(4)
                        .padding(.horizontal, 24)
                    HStack(spacing: 10) {
                        Button("Retry") {
                            cliError = nil
                            Task {
                                cliLaunching = true
                                await launchCLI()
                                cliLaunching = false
                            }
                        }
                        .buttonStyle(.ustaPrimary)
                        Button("Use chat instead") {
                            cliError = nil
                            backend = .chat
                        }
                        .buttonStyle(.ustaSecondary)
                    }
                    Text("Hint: `\(cliCommand)` — ensure it's installed and in PATH.")
                        .font(.caption2).foregroundStyle(UstaTheme.dim)
                }
                .padding()
            } else if !live {
                // Not launched yet AND not live — don't burn a CLI process
                // for a pane nobody is looking at.
                sleepingTerminal
            } else {
                VStack(spacing: 8) {
                    ProgressView().scaleEffect(0.7)
                    Text(cliLaunching ? "starting \(cliCommand)…" : "preparing…")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(UstaTheme.dim)
                    Button("Switch to chat") { backend = .chat }
                        .buttonStyle(.plain)
                        .font(.caption2)
                        .foregroundStyle(.tint)
                        .padding(.top, 6)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .task {
            // FAST PATH: this role already has a live session from a prior
            // pane mount → just rebind. No new RPC, no scrollback replay.
            if cliSession == nil, let cached = termCache.session(for: role.name) {
                cliSession = cached
                cliError = nil
                if !live { cached.suspend() }
                return
            }
            // LAZY LAUNCH: only spin up the CLI for panes that are actually
            // live (focused / working / next-up). Launching all 9 role CLIs
            // at workspace-open burned ~2GB RAM and 9 PTY streams before the
            // user did anything. Sleeping panes launch on wake instead.
            guard live, !waitsForOK else { return }
            if cliSession == nil && !cliLaunching && cliError == nil {
                let cmd = cliCommand.trimmingCharacters(in: .whitespaces)
                if cmd.isEmpty {
                    cliError = "no CLI command configured for this role"
                    return
                }
                cliLaunching = true
                await launchCLI()
                cliLaunching = false
            }
        }
        .onChange(of: waitsForOK) { _, waits in
            // Allowed just now: start, unless the pane sleeps or has a session.
            guard !waits, live, cliSession == nil, !cliLaunching, backend == .cli else { return }
            cliError = nil
            Task {
                cliLaunching = true
                await launchCLI()
                cliLaunching = false
            }
        }
        .onChange(of: live) { _, isLive in
            if isLive {
                if let s = cliSession {
                    s.resume()
                } else if !cliLaunching && cliError == nil && backend == .cli && !waitsForOK {
                    // Woken for the first time → launch (or reattach) now.
                    Task {
                        cliLaunching = true
                        await launchCLI()
                        cliLaunching = false
                    }
                }
            } else {
                // Going to sleep: keep the PTY + process, stop main-thread
                // SwiftTerm parsing for this pane.
                cliSession?.suspend()
            }
        }
    }

    /// Close this role's terminal on BOTH sides (local session + daemon PTY)
    /// so a subsequent launchCLI starts fresh instead of reattaching to the
    /// old CLI. Without the daemon-side close, relaunch silently reattaches.
    private func tearDownTerminal() async {
        if let s = cliSession {
            await client.closeTerminal(id: s.id)
            s.stop()
        }
        for t in await client.listTerminals(workspaceID: workspaceID)
            where t.role == role.name && t.alive {
            await client.closeTerminal(id: t.id)
        }
        cliSession = nil
        termCache.drop(role: role.name)
        activatedSkills.removeAll()
    }

    /// Relaunch the CLI using the current provider/model selection (or the
    /// role's pinned cli_command). Used by the ↻ button.
    private func relaunchCLI() async {
        await tearDownTerminal()
        cliCommand = !role.cliCommand.isEmpty ? role.cliCommand
            : Self.defaultCommand(provider: selectedProvider, model: selectedModel)
        cliError = nil
        cliLaunching = true
        await launchCLI(forceNew: true)
        cliLaunching = false
    }

    /// Switch this pane's CLI to a new provider (claude → codex etc.). Kills
    /// the live terminal, recomputes the command, and relaunches.
    /// `force` = explicit per-pane pick: override even a pinned cli_command.
    /// Bulk switch passes force=false so roles with a custom command are kept.
    private func switchCLI(to provider: String, force: Bool = false) async {
        if !force && !role.cliCommand.isEmpty { return }
        // Preflight: is the CLI binary installed? If not, DON'T tear down the
        // working session — show an actionable error instead of a dead pane.
        let bin = Self.cliName(for: provider)
        let installed = await Task.detached { Self.cliInstalled(bin) }.value
        if !installed {
            cliAvailability[bin] = false
            cliMissing = bin     // surface the install alert
            return
        }
        cliAvailability[bin] = true
        switchingCLI = true
        defer { switchingCLI = false }
        cliOverridden = true          // follow selectedProvider from now on
        backend = .cli
        selectedProvider = provider
        // Drop the model if it belongs to a different provider (e.g. switching
        // claude → codex must not pass `-m claude-sonnet`). CLI uses its default.
        let model = Self.modelMatches(selectedModel, provider) ? selectedModel : ""
        selectedModel = model
        let newCmd = Self.defaultCommand(provider: provider, model: model)
        if newCmd.isEmpty { return }
        cliCommand = newCmd
        await tearDownTerminal()
        cliError = nil
        cliLaunching = true
        await launchCLI(forceNew: true)
        cliLaunching = false
    }

    private func launchCLI(forceNew: Bool = false) async {
        // 1) Try reattach: find an alive terminal for this role on the
        // workspace. Survives pane re-mount (sidebar nav, role chip toggle).
        // On an explicit CLI switch/relaunch we MUST NOT reattach — the old
        // (claude) PTY may still report alive for a tick after closeTerminal,
        // which would silently relaunch the OLD CLI instead of the new one.
        let existing = forceNew ? nil : await client.listTerminals(workspaceID: workspaceID)
            .first { $0.role == role.name && $0.alive }
        let termID: String
        if let t = existing {
            termID = t.id
        } else {
            // Per-workspace opt-in: run each role in its own git worktree
            // (branch usta/<role>) so parallel agents never conflict.
            let useWT = UserDefaults.standard.bool(forKey: "usta.worktrees.\(workspaceID)")
            guard let t = await client.createTerminal(workspaceID: workspaceID, command: cliCommand, role: role.name, useWorktree: useWT) else {
                cliError = client.lastError ?? "createTerminal returned nil (daemon unreachable?)"
                // Perhaps the project's file changed and its command is new.
                await bus.loadReview(workspaceID: workspaceID, client: client)
                return
            }
            termID = t.id
        }
        let session = TerminalSession(id: termID, title: cliCommand)
        session.roleName = role.name
        if let stub = client.ptyStub() {
            session.start(stub: stub)
        } else {
            cliError = "pty stub unavailable"
            return
        }
        cliSession = session
        termCache.store(session, for: role.name)      // survive view re-mount
        cliError = nil
        // Auto-activate universal skills on every fresh CLI session: type
        // `/caveman:caveman` then `/memsearch:memory-recall` after pty has
        // booted. Only fire on NEW terminals (existing reattach already has
        // them active from earlier).
        if existing == nil {
            Task { await sendSkillPrelude(session: session) }
        }
    }

    private static func pluginInstalled(_ marketplace: String) -> Bool {
        let dir = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".claude/plugins/cache/\(marketplace)")
        return FileManager.default.fileExists(atPath: dir.path)
    }

    /// Inject `/caveman:caveman` + `/memsearch:memory-recall` (or other
    /// slash skills) into the freshly launched claude pty so every role
    /// boots into terse + memory-aware mode.
    private func sendSkillPrelude(session: TerminalSession) async {
        // The `/caveman:caveman` + `/memsearch:memory-recall` preludes are
        // Claude Code plugin slash-commands. Other CLIs (codex, gemini, aider)
        // don't have them — injecting would just error in their prompt. Only
        // run the prelude when this pane is launching the claude CLI.
        guard cliCommand.trimmingCharacters(in: .whitespaces).hasPrefix("claude") else { return }
        // Both are plugins the user may not have: typing an unknown command
        // only leaves an error in the pane.
        let preludes = [("caveman", "/caveman:caveman"), ("memsearch-plugins", "/memsearch:memory-recall")]
            .filter { Self.pluginInstalled($0.0) }
            .map { $0.1 }
        if preludes.isEmpty { return }
        // Wait for claude to finish welcome banner + reach prompt
        try? await Task.sleep(nanoseconds: 5_000_000_000)
        for cmd in preludes {
            if let data = (cmd + "\n").data(using: .utf8) {
                await session.sendInput(data)
            }
            try? await Task.sleep(nanoseconds: 1_500_000_000)
        }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 6) {
            // Row 1: identity (emoji + name + description) — full pane width
            HStack(spacing: 8) {
                if let n = step {
                    Text("\(n)")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(UstaTheme.onSignal)
                        .frame(width: 18, height: 18)
                        .background(RoundedRectangle(cornerRadius: UstaTheme.radiusChip).fill(stateColor ?? UstaTheme.roleColor(for: role.name)))
                        .help("Step \(n) · \(stateLabel())")
                }
                RoleGlyph(name: role.name, size: 22)
                Text(role.name).font(.system(size: 13, weight: .bold))
                    .lineLimit(1).truncationMode(.tail)
                if model.isStreaming {
                    HStack(spacing: 3) {
                        ProgressView().scaleEffect(0.45).frame(width: 10, height: 10)
                        Text("working").font(.system(size: 10)).foregroundStyle(UstaTheme.warn)
                    }
                }
                Spacer()
                if let maxToggle = onToggleMaximize {
                    Button(action: maxToggle) {
                        Image(systemName: isMaximized
                              ? "arrow.down.right.and.arrow.up.left"
                              : "arrow.up.left.and.arrow.down.right")
                            .font(.system(size: 13, weight: .semibold))
                            .frame(width: 22, height: 22)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(UstaTheme.dim)
                    .help(isMaximized ? "Restore (show all)" : "Maximize (focus this pane)")
                }
                if let toggle = onToggleCollapse {
                    Button(action: toggle) {
                        Image(systemName: collapsed ? "chevron.down" : "chevron.up")
                            .font(.system(size: 13, weight: .semibold))
                            .frame(width: 22, height: 22)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(UstaTheme.dim)
                    .help(collapsed ? "Expand body" : "Collapse to header")
                }
            }
            if !role.description_p.isEmpty {
                Text(role.description_p).font(.system(size: 10))
                    .foregroundStyle(UstaTheme.dim).lineLimit(1)
            }
            skillIndicatorRow
            // Row 2: controls. Chat mode → API provider+model. Terminal mode →
            // a single "Terminal CLI" picker (claude / codex / gemini / aider).
            if !collapsed {
                HStack(spacing: 6) {
                    Picker("", selection: $model.backend) {
                        Image(systemName: "bubble.left.and.text.bubble.right").tag(Backend.chat)
                        Image(systemName: "terminal").tag(Backend.cli)
                    }
                    .pickerStyle(.segmented)
                    .fixedSize()
                    if backend == .cli {
                        terminalCliMenu
                        Text("→ \(resolvedCliCommand)")
                            .font(.system(size: 10, design: .monospaced))
                            .foregroundStyle(UstaTheme.dim)
                            .lineLimit(1)
                    } else {
                        providerPicker
                        modelPicker
                            .onChange(of: selectedModel) { _, m in
                                if cliSession == nil { cliCommand = !role.cliCommand.isEmpty ? role.cliCommand : Self.defaultCommand(provider: selectedProvider, model: m) }
                            }
                    }
                    Spacer(minLength: 0)
                    headerActions
                }
            }
        }
        .padding(10)
        .sheet(isPresented: $showRoleEditor) {
            RoleEditor(existing: role, onSave: { updated in
                Task {
                    if await client.addRole(workspaceID: workspaceID, role: updated) == nil {
                        bus.toast(kind: .info, title: "@\(role.name) was not saved",
                                  body: client.lastError ?? "unknown error")
                    }
                    bus.notes.post(name: .ustaRolesChanged, object: nil)
                }
            })
        }
        .alert("Switch terminal CLI?", isPresented: Binding(
            get: { pendingCliProvider != nil },
            set: { if !$0 { pendingCliProvider = nil } }
        )) {
            Button("Cancel", role: .cancel) { pendingCliProvider = nil }
            Button("Switch", role: .destructive) {
                if let p = pendingCliProvider {
                    pendingCliProvider = nil
                    Task { await switchCLI(to: p, force: true) }
                }
            }
        } message: {
            let to = Self.cliName(for: pendingCliProvider ?? "")
            Text("@\(role.name)'s terminal will restart on \(to). The current session and everything in its terminal memory will be lost.")
        }
        .alert("\(cliMissing ?? "CLI") is not installed", isPresented: Binding(
            get: { cliMissing != nil },
            set: { if !$0 { cliMissing = nil } }
        )) {
            Button("OK", role: .cancel) { cliMissing = nil }
        } message: {
            Text(Self.installHint(for: cliMissing ?? ""))
        }
    }

    static func installHint(for bin: String) -> String {
        switch bin {
        case "codex":  return "The OpenAI Codex CLI isn't on your PATH.\nInstall it, then try again:\n\n  npm i -g @openai/codex"
        case "aider":  return "Aider isn't on your PATH.\nInstall it, then try again:\n\n  pipx install aider-chat"
        case "gemini": return "The Gemini CLI isn't on your PATH.\nInstall it, then try again:\n\n  npm i -g @google/gemini-cli"
        case "claude": return "Claude Code isn't on your PATH.\nInstall it from claude.com/claude-code, then try again."
        default:       return "`\(bin)` isn't installed or not on PATH. Install it, then try again."
        }
    }

    @ViewBuilder
    private var headerActions: some View {
        let unpub = bus.unpublishedFor(role.name)
        HStack(spacing: 6) {
            if !unpub.isEmpty {
                Button {
                    Task { await markRoleDone(topics: unpub) }
                } label: {
                    Image(systemName: "checkmark.circle.fill").font(.system(size: 13))
                        .padding(.horizontal, 4).padding(.vertical, 2)
                        .foregroundStyle(UstaTheme.ok)
                }
                .buttonStyle(.plain)
                .help("Mark @\(role.name) done — force-publish \(unpub.count) remaining: \(unpub.joined(separator: ", "))")
            }
            if backend == .cli {
                Button {
                    Task { await relaunchCLI() }
                } label: {
                    Image(systemName: "arrow.clockwise").font(.caption)
                }
                .buttonStyle(.borderless)
                .foregroundStyle(UstaTheme.dim)
                .help("Relaunch CLI (picks up the current provider)")
            }
            Button { showRoleEditor = true } label: {
                Image(systemName: "gearshape").font(.caption)
            }
            .buttonStyle(.borderless)
            .foregroundStyle(UstaTheme.dim)
            .help("Edit role")
        }
    }

    /// Publish each missing handoff topic on this role's behalf.
    /// Used when claude finished work but forgot to call publish_event.
    private func markRoleDone(topics: [String]) async {
        for t in topics {
            let summary = "manually marked done by user — \(t)"
            _ = await client.publishEvent(
                workspaceID: workspaceID,
                fromRole: role.name,
                topic: t,
                summary: summary
            )
        }
        // Force-poll so UI flips immediately.
        bus.refreshNow(workspaceID: workspaceID)
    }

    @ViewBuilder
    private var capabilities: some View {
        let skills = role.claudeSkills
        let pubs = role.handoffPublishes
        let subs = role.handoffSubscribes
        if !skills.isEmpty || !pubs.isEmpty || !subs.isEmpty {
            FlowLayout(spacing: 6) {
                ForEach(skills, id: \.self) { s in
                    tag("skill:\(s)", color: UstaTheme.info, full: "Claude skill: \(s) — \(Self.skillDescribe(s))")
                }
                ForEach(pubs, id: \.self) { p in
                    tag("↑\(p)", color: UstaTheme.roleColor(for: role.name), full: "publishes \(p) — \(Self.topicDescribe(p))")
                }
                ForEach(subs, id: \.self) { s in
                    tag("↓\(s)", color: UstaTheme.dim, full: "subscribes \(s) — \(Self.topicDescribe(s))")
                }
            }
            .padding(.horizontal, 10)
            .padding(.bottom, 6)
        }
    }

    /// Small clickable chips showing which slash-command skills are active
    /// in this pane's pty. Gray = not invoked. Green = sent. Click to send.
    @ViewBuilder
    private var skillIndicatorRow: some View {
        if backend == .cli {
            let entries: [(slug: String, label: String)] = [
                ("caveman:caveman",        "🪨 caveman"),
                ("memsearch:memory-recall","🧠 memory"),
                ("grill-me",               "❓ grill"),
                ("tdd",                    "🧪 tdd"),
                ("diagnose",               "🔬 diagnose"),
            ]
            HStack(spacing: 4) {
                ForEach(entries, id: \.slug) { e in
                    skillChip(slug: e.slug, label: e.label)
                }
            }
        }
    }

    private func skillChip(slug: String, label: String) -> some View {
        let active = activatedSkills.contains(slug)
        return Button {
            Task { await invokeSkill(slug: slug) }
        } label: {
            HStack(spacing: 3) {
                Circle().fill(active ? UstaTheme.ok : UstaTheme.dim2.opacity(0.5))
                    .frame(width: 5, height: 5)
                Text(label).font(.system(size: 9, weight: active ? .semibold : .regular))
            }
            .padding(.horizontal, 5).padding(.vertical, 2)
            .background((active ? UstaTheme.ok : UstaTheme.dim2).opacity(0.10))
            .overlay(UstaTheme.chip.stroke((active ? UstaTheme.ok : UstaTheme.dim2).opacity(0.35)))
            .clipShape(UstaTheme.chip)
            .foregroundStyle(active ? UstaTheme.ok : UstaTheme.dim)
        }
        .buttonStyle(.plain)
        .help(active
              ? "\(slug) active in this pane"
              : "Click to invoke /\(slug) — activate skill")
    }

    /// Type "/<slug>\n" into the pty + mark active. If CLI not yet up, queue
    /// the activation for the next attach (kickoffSent path handles it).
    private func invokeSkill(slug: String) async {
        guard let s = cliSession else { return }
        let cmd = "/\(slug)\n"
        if let data = cmd.data(using: .utf8) {
            await s.sendInput(data)
            await MainActor.run { activatedSkills.insert(slug) }
        }
    }

    private var effectiveKickoff: String {
        regeneratedKickoff ?? role.kickoff
    }

    @ViewBuilder
    private var kickoffBanner: some View {
        let s = bus.state(of: role.name)
        // Done state wins: role published all outputs → stale "Next task"
        // suggestions are misleading. Clear regen too.
        if s == .done {
            doneBanner
                .onAppear {
                    if regeneratedKickoff != nil { regeneratedKickoff = nil; kickoffSent = true }
                }
        } else if regeneratedKickoff != nil && !kickoffSent {
            kickoffBannerCore
        } else if s == .pending {
            blockedBanner
        } else if !effectiveKickoff.isEmpty && !kickoffSent {
            kickoffBannerCore
        } else if !lastSentPrompt.isEmpty {
            // After Send the active banner is gone — keep a compact handle on
            // the last prompt so the user can re-read, re-send, or copy it.
            lastPromptBar
        }
    }

    @ViewBuilder
    private var lastPromptBar: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Image(systemName: "arrow.uturn.backward").font(.system(size: 10))
                    .foregroundStyle(UstaTheme.dim)
                Text("Last prompt sent").font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.secondary)
                Spacer()
                Button { withAnimation { showLastPrompt.toggle() } } label: {
                    Text(showLastPrompt ? "Hide" : "Show").font(.system(size: 10, weight: .medium))
                }.buttonStyle(.borderless)
                Button {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(lastSentPrompt, forType: .string)
                } label: {
                    Label("Copy", systemImage: "doc.on.doc").labelStyle(.iconOnly).font(.system(size: 10))
                }.buttonStyle(.borderless).help("Copy the last prompt")
                Button { Task { await resendLastPrompt() } } label: {
                    HStack(spacing: 3) {
                        Image(systemName: "paperplane").font(.system(size: 9))
                        Text("Re-send").font(.system(size: 10, weight: .medium))
                    }
                    .padding(.horizontal, 7).padding(.vertical, 2)
                    .background(UstaTheme.signal).foregroundStyle(UstaTheme.onSignal)
                    .clipShape(UstaTheme.chip)
                }
                .buttonStyle(.plain)
                .help("Paste the last prompt back into the terminal (you press Enter to run)")
            }
            if showLastPrompt {
                Text(lastSentPrompt)
                    .font(.system(size: 11)).foregroundStyle(.primary)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .padding(8)
        .background(UstaTheme.dim.opacity(0.06))
        .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall).stroke(UstaTheme.border))
        .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall))
        .padding(.horizontal, 10)
    }

    @ViewBuilder
    private var kickoffBannerCore: some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: "paperplane.fill")
                .font(.system(size: 10))
                .foregroundStyle(UstaTheme.warn)
                .padding(.top, 2)
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 4) {
                    Text(regeneratedKickoff != nil ? "Next task (regenerated)" : "Kickoff from conductor")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(UstaTheme.warn)
                    if regeneratedKickoff != nil {
                        Text("NEW").font(.system(size: 8, weight: .bold))
                            .padding(.horizontal, 4).padding(.vertical, 1)
                            .background(UstaTheme.warn).foregroundStyle(UstaTheme.onSignal)
                            .clipShape(UstaTheme.chip)
                    }
                }
                Text(effectiveKickoff)
                    .font(.system(size: 11))
                    .foregroundStyle(.primary)
                    .lineLimit(4)
            }
            Spacer(minLength: 0)
            VStack(spacing: 4) {
                Button("Send") {
                    Task { await sendKickoff() }
                }
                .buttonStyle(.ustaPrimary)
                .controlSize(.small)
                Button {
                    Task {
                        regenInFlight = true
                        if let k = await client.regenerateKickoff(workspaceID: workspaceID, roleName: role.name) {
                            regeneratedKickoff = k
                        }
                        regenInFlight = false
                    }
                } label: {
                    HStack(spacing: 3) {
                        if regenInFlight { ProgressView().scaleEffect(0.5).frame(width: 9, height: 9) }
                        else { Image(systemName: "arrow.clockwise").font(.system(size: 9)) }
                        Text("Next task").font(.system(size: 9))
                    }
                }
                .buttonStyle(.ustaSecondary)
                .controlSize(.small)
                .disabled(regenInFlight)
                .help("Ask PM to regenerate this kickoff based on event log")
            }
            Button {
                kickoffSent = true
            } label: {
                Image(systemName: "xmark").font(.caption2)
            }
            .buttonStyle(.borderless)
            .foregroundStyle(UstaTheme.dim)
        }
        .padding(8)
        .background(UstaTheme.warn.opacity(0.10))
        .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall).stroke(UstaTheme.warn.opacity(0.35)))
        .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall))
        .padding(.horizontal, 10)
        .padding(.bottom, 6)
    }

    @ViewBuilder
    private var doneBanner: some View {
        let pubs = role.handoffPublishes
        let nextReady = bus.readyNow.filter { $0 != role.name }
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: "checkmark.circle.fill")
                .font(.system(size: 12)).foregroundStyle(UstaTheme.ok).padding(.top, 1)
            VStack(alignment: .leading, spacing: 3) {
                Text("Done").font(.system(size: 10, weight: .semibold)).foregroundStyle(UstaTheme.ok)
                if !pubs.isEmpty {
                    Text("Published: " + pubs.map { "↑\($0)" }.joined(separator: ", "))
                        .font(.system(size: 11)).foregroundStyle(.secondary).lineLimit(2)
                }
                if !nextReady.isEmpty {
                    Text("Next ready: " + nextReady.map { "@\($0)" }.joined(separator: ", "))
                        .font(.system(size: 11, weight: .medium)).foregroundStyle(.tint)
                } else {
                    Text("Wait for upstream events, or type follow-up in terminal below.")
                        .font(.system(size: 10)).foregroundStyle(UstaTheme.dim)
                }
            }
            Spacer(minLength: 0)
        }
        .padding(8)
        .background(UstaTheme.ok.opacity(0.10))
        .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall).stroke(UstaTheme.ok.opacity(0.35)))
        .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall))
        .padding(.horizontal, 10).padding(.bottom, 6)
    }

    @ViewBuilder
    private var blockedBanner: some View {
        let missing = bus.missingFor(role.name)
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: regenInFlight ? "sparkles" : "hourglass")
                .font(.system(size: 11))
                .foregroundStyle(regenInFlight ? UstaTheme.signal : UstaTheme.dim2)
                .padding(.top, 2)
            VStack(alignment: .leading, spacing: 3) {
                Text(regenInFlight ? "Generating next prompt…" : "Waiting on upstream")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(regenInFlight ? UstaTheme.signal : UstaTheme.dim2)
                ForEach(missing.prefix(4), id: \.topic) { m in
                    HStack(spacing: 4) {
                        Image(systemName: "arrow.down").font(.system(size: 8))
                            .foregroundStyle(UstaTheme.dim2)
                        Text("\(m.topic)").font(.system(size: 10, design: .monospaced))
                            .foregroundStyle(.secondary)
                        Text("from @\(m.from)").font(.system(size: 10)).foregroundStyle(UstaTheme.dim)
                    }
                }
                if missing.count > 4 {
                    Text("…+\(missing.count - 4) more").font(.system(size: 9)).foregroundStyle(UstaTheme.dim)
                }
            }
            Spacer(minLength: 0)
            VStack(spacing: 4) {
                Button {
                    Task {
                        regenInFlight = true
                        if let k = await client.regenerateKickoff(workspaceID: workspaceID, roleName: role.name) {
                            regeneratedKickoff = k
                            kickoffSent = false
                        }
                        regenInFlight = false
                    }
                } label: {
                    HStack(spacing: 4) {
                        if regenInFlight { ProgressView().scaleEffect(0.5).frame(width: 9, height: 9) }
                        else { Image(systemName: "sparkles").font(.system(size: 10)) }
                        Text("Generate prompt").font(.system(size: 10, weight: .medium))
                    }
                    .padding(.horizontal, 8).padding(.vertical, 4)
                    .background(UstaTheme.signal.opacity(0.85))
                    .foregroundStyle(UstaTheme.onSignal)
                    .clipShape(UstaTheme.chip)
                }
                .buttonStyle(.plain)
                .disabled(regenInFlight)
                .help("Ask PM to write the next task even though upstream isn't ready (best-effort).")
                Text("or type freely in terminal ↓").font(.system(size: 9))
                    .foregroundStyle(UstaTheme.dim)
            }
        }
        .padding(8)
        .background(UstaTheme.dim2.opacity(0.10))
        .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall).stroke(UstaTheme.dim2.opacity(0.30)))
        .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall))
        .padding(.horizontal, 10).padding(.bottom, 6)
    }

    private func stateLabel() -> String {
        guard let c = stateColor else { return "pending — waiting on upstream" }
        if c == UstaTheme.ok  { return "done — published its outputs" }
        if c == UstaTheme.info   { return "ready — all upstream events arrived" }
        if c == UstaTheme.warn { return "working" }
        return "pending — waiting on upstream"
    }

    private func sendKickoff() async {
        let text = effectiveKickoff
        if text.isEmpty { return }
        kickoffSent = true
        lastSentPrompt = text          // keep for re-show / re-send / copy
        bus.markWorking(role.name)
        if backend == .cli {
            // Lazy-launch world: the pane may not have started its CLI yet
            // (it was asleep). Launch now, then give the CLI a moment to
            // bring its prompt up before typing.
            if cliSession == nil && !cliLaunching {
                cliLaunching = true
                await launchCLI()
                cliLaunching = false
            }
            if cliSession != nil { try? await Task.sleep(nanoseconds: 1_500_000_000) }
            guard let s = cliSession else {
                // Nothing was sent: keep the prompt on offer.
                kickoffSent = false
                lastSentPrompt = ""
                bus.working.remove(role.name)
                return
            }
            // Gemini takes no brief at launch, so it gets to read its own.
            // The daemon wrote it there (`with_brief`).
            var typed = text
            if currentCliName == "gemini" {
                let file = String(role.name.unicodeScalars.map {
                    $0.isASCII && ($0.properties.isAlphabetic || $0.properties.numericType != nil || $0 == "-" || $0 == "_")
                        ? Character($0) : "-"
                })
                typed = "First read .usta/agents/\(file).md: it says who you are on this team. Then: " + text
            }
            // Type text + Enter.
            if let data = (typed + "\n").data(using: .utf8) {
                await s.sendInput(data)
            }
        } else {
            input = text
        }
    }

    /// Re-paste the last sent prompt into the CLI (e.g. user cleared the
    /// input). Does NOT auto-submit — they press Enter when ready.
    private func resendLastPrompt() async {
        guard backend == .cli, !lastSentPrompt.isEmpty else {
            input = lastSentPrompt
            return
        }
        if cliSession == nil { try? await Task.sleep(nanoseconds: 600_000_000) }
        guard let s = cliSession else { return }
        if let data = lastSentPrompt.data(using: .utf8) {
            await s.sendInput(data)
        }
    }

    private func tag(_ text: String, color: Color, full: String) -> some View {
        let short = text.count > 22 ? (String(text.prefix(20)) + "…") : text
        return Text(short)
            .font(.system(size: 9, weight: .medium))
            .lineLimit(1)
            .padding(.horizontal, 6).padding(.vertical, 2)
            .background(color.opacity(0.18))
            .foregroundStyle(color)
            .clipShape(UstaTheme.chip)
            .help(full)
    }

    /// 1-line plain description for a dotted topic name.
    static func topicDescribe(_ topic: String) -> String {
        switch topic {
        case "api.added":              return "a new HTTP/RPC endpoint shipped"
        case "api.changed":            return "an existing endpoint's contract changed"
        case "schema.changed":         return "the database schema was updated"
        case "schema.proposed":        return "a schema change is proposed and needs review"
        case "schema.ready":           return "the schema is approved and ready to apply"
        case "migration.applied":      return "a DB migration was applied"
        case "auth.implemented":       return "authentication is implemented"
        case "auth.flows.defined":     return "auth flows have been defined"
        case "auth.guidelines":        return "security guidelines for auth shipped"
        case "tests.failing":          return "tests are failing"
        case "tests.passed":           return "tests pass"
        case "tests.needed":           return "new tests are needed"
        case "security.finding":       return "a security issue was found"
        case "security.cleared":       return "the area was cleared by security"
        case "security.vulnerability.found": return "a vulnerability was found"
        case "security.review.complete":     return "security review is complete"
        case "deploy.ready":           return "the build is ready to deploy"
        case "deploy.rolled_back":     return "a deploy was rolled back"
        case "ui.component.added":     return "a new UI component shipped"
        case "ui.page.created":        return "a new page shipped"
        case "design.spec.ready":      return "design spec is ready"
        case "data.event.added":       return "a new data event/stream"
        case "data.model.defined":     return "data models defined"
        case "data.processed":         return "data was processed/transformed"
        case "payments.setup":         return "payments are configured"
        case "payment.integration.setup": return "payment integration set up"
        case "release.readiness.report":  return "release readiness report"
        case "test.report.generated":     return "test report generated"
        case "bug.found":                 return "a bug was found"
        case "code.pushed":               return "code pushed to the repo"
        case "code.committed":            return "code committed"
        case "ci.pipeline.configured":    return "CI pipeline configured"
        case "environment.ready":         return "environment is ready"
        case "app.deployed":              return "app deployed"
        case "data.migration.completed":  return "data migration completed"
        case "ui.form.validated":         return "form validation passed"
        case "ui.page.created":           return "UI page created"
        case "requirements.updated":      return "requirements were updated"
        case "requirements.defined":      return "requirements defined"
        case "feature.request":           return "a new feature request"
        case "data.proposal":             return "a data proposal"
        case "data.model.define":         return "data model definition"
        case "devops.infra.ready":        return "infra is ready"
        case "payments.integrated":       return "payments integrated"
        default:                          return "team event"
        }
    }

    static func skillDescribe(_ s: String) -> String {
        switch s {
        case "pdf":                return "read/extract/fill/create PDFs"
        case "xlsx":               return "read/edit/create spreadsheets"
        case "docx":               return "create/edit Word docs"
        case "pptx":               return "create/edit PowerPoint decks"
        case "skill-creator":      return "author new Claude skills"
        case "consolidate-memory": return "merge/prune long-term memory"
        case "setup-cowork":       return "guided Cowork setup"
        default:                   return "custom skill"
        }
    }

    private var providerPicker: some View {
        Menu {
            ForEach(providers, id: \.name) { p in
                Button {
                    selectedProvider = p.name
                    if !p.defaultModels.contains(selectedModel) {
                        selectedModel = p.defaultModels.first ?? role.defaultModel
                    }
                } label: {
                    HStack {
                        Image(systemName: p.available ? "checkmark.circle.fill" : "circle.slash")
                            .foregroundStyle(p.available ? UstaTheme.ok : .secondary)
                        Text(ModelCatalog.label(p.name))
                    }
                }
            }
        } label: {
            Label(selectedProvider.isEmpty ? "provider" : ModelCatalog.label(selectedProvider), systemImage: "server.rack")
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
    }

    private var modelPicker: some View {
        let models: [String] = providers.first(where: { $0.name == selectedProvider })?.defaultModels ?? [role.defaultModel]
        return Menu {
            ForEach(models, id: \.self) { m in
                Button(m) { selectedModel = m }
            }
        } label: {
            Label(selectedModel.isEmpty ? "model" : selectedModel, systemImage: "cpu")
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
    }

    private var transcript: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    ForEach(model.messages) { msg in
                        bubble(msg).id(msg.id)
                    }
                }
                .padding(12)
            }
            .onChange(of: model.messages.count) { _, _ in
                if let last = model.messages.last { withAnimation { proxy.scrollTo(last.id, anchor: .bottom) } }
            }
        }
    }

    @ViewBuilder
    private func bubble(_ msg: ChatMessage) -> some View {
        if msg.kind == .tool {
            toolRow(msg)
        } else if msg.kind == .approval {
            approvalRow(msg)
        } else {
            chatBubble(msg)
        }
    }

    private func approvalRow(_ msg: ChatMessage) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Image(systemName: "lock.shield.fill").font(.system(size: 11)).foregroundStyle(UstaTheme.caution)
                Text("Approve \(msg.toolName)?").font(.system(size: 12, weight: .semibold))
            }
            Text(msg.toolInput).font(.system(size: 10, design: .monospaced))
                .foregroundStyle(UstaTheme.dim).lineLimit(3)
            if msg.resolved {
                Text(msg.toolOutput == "approved" ? "✓ approved" : "✕ denied")
                    .font(.system(size: 11))
                    .foregroundStyle(msg.toolOutput == "approved" ? UstaTheme.ok : UstaTheme.danger)
            } else {
                HStack(spacing: 8) {
                    Button("Allow") { model.resolveApproval(msg.id, callID: msg.callID, allow: true, client: client) }
                        .buttonStyle(.ustaPrimary).controlSize(.small)
                    Button("Deny") { model.resolveApproval(msg.id, callID: msg.callID, allow: false, client: client) }
                        .buttonStyle(.ustaSecondary).controlSize(.small)
                }
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(UstaTheme.caution.opacity(0.08))
        .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall).stroke(UstaTheme.caution.opacity(0.4)))
        .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall))
    }

    private func toolRow(_ msg: ChatMessage) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 6) {
                Image(systemName: "wrench.and.screwdriver.fill")
                    .font(.system(size: 10)).foregroundStyle(UstaTheme.warn)
                Text(msg.toolName).font(.system(size: 11, weight: .semibold))
                Text(msg.toolInput).font(.system(size: 10, design: .monospaced))
                    .foregroundStyle(UstaTheme.dim).lineLimit(1)
                if msg.pending { ProgressView().scaleEffect(0.4) }
            }
            if !msg.toolOutput.isEmpty {
                let hasDiff = msg.toolOutput.contains("\n- ") || msg.toolOutput.contains("\n+ ")
                    || msg.toolOutput.hasPrefix("- ") || msg.toolOutput.hasPrefix("+ ")
                Group {
                    if hasDiff {
                        diffView(msg.toolOutput)
                    } else {
                        Text(msg.toolOutput)
                            .font(.system(size: 10, design: .monospaced))
                            .foregroundStyle(UstaTheme.dim)
                            .lineLimit(10)
                    }
                }
                .padding(6)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(UstaTheme.cell)
                .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall))
            }
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(UstaTheme.warn.opacity(0.08))
        .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall).stroke(UstaTheme.warn.opacity(0.3)))
        .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall))
    }

    private func diffView(_ text: String) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(text.split(separator: "\n", omittingEmptySubsequences: false).prefix(20).enumerated()), id: \.offset) { _, raw in
                let line = String(raw)
                let color: Color = line.hasPrefix("- ") ? UstaTheme.danger
                    : line.hasPrefix("+ ") ? UstaTheme.ok : UstaTheme.dim
                let bg: Color = line.hasPrefix("- ") ? UstaTheme.danger.opacity(0.10)
                    : line.hasPrefix("+ ") ? UstaTheme.ok.opacity(0.10) : .clear
                Text(line.isEmpty ? " " : line)
                    .font(.system(size: 10, design: .monospaced))
                    .foregroundStyle(color)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(bg)
            }
        }
    }

    @ViewBuilder
    private func chatBubble(_ msg: ChatMessage) -> some View {
        let isUser = msg.role == "user"
        HStack(alignment: .top, spacing: 8) {
            if !isUser { RoleGlyph(name: msg.role, size: 22) }
            VStack(alignment: .leading, spacing: 4) {
                Text(isUser ? "you" : msg.role).font(.caption2).foregroundStyle(.secondary)
                if let err = msg.error {
                    Text(err).font(.caption).foregroundStyle(UstaTheme.danger)
                } else {
                    Text(msg.content.isEmpty && msg.pending ? "…" : msg.content)
                        .textSelection(.enabled)
                        .padding(10)
                        .background(isUser ? UstaTheme.signal.opacity(0.15) : UstaTheme.dim2.opacity(0.12))
                        .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusMedium))
                }
            }
            if isUser { Spacer(minLength: 0) }
        }
    }

    private var composer: some View {
        HStack(alignment: .bottom, spacing: 8) {
            TextField("Ask \(role.name)…", text: $model.input, axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .lineLimit(1...6)
                .onSubmit(send)
            Button(action: send) {
                Image(systemName: "paperplane.fill")
            }
            .keyboardShortcut(.return, modifiers: [.command])
            .disabled(model.isStreaming || input.trimmingCharacters(in: .whitespaces).isEmpty)
        }
        .padding(10)
    }

    private func send() {
        let text = input
        input = ""
        model.send(text, provider: selectedProvider, model: selectedModel, client: client)
    }
}

