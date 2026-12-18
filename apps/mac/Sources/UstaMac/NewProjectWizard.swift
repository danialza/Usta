import SwiftUI
import AppKit
import UstaProto

struct NewProjectWizard: View {
    @EnvironmentObject var client: UstaClientModel
    @Environment(\.dismiss) private var dismiss

    enum Step { case describe, review, grill, scaffolding, done }

    @State private var step: Step = .describe
    @State private var idea: String = ""
    @State private var provider: String = ""
    @State private var model: String = ""
    @State private var providers: [Usta_V1_ProviderInfo] = []
    @State private var proposal: Usta_V1_ProjectProposal? = nil
    @State private var showAddRole: Bool = false
    @State private var working: Bool = false
    @State private var errorMsg: String? = nil
    @State private var openedWS: Usta_V1_Workspace? = nil
    // Grill flow
    @State private var grillQuestions: [Usta_V1_GrillQuestion] = []
    @State private var grillAnswers: [String: String] = [:]
    @State private var grillStatus: String = ""
    /// Mockups, specs, clips the user dropped in. Carried through the whole
    /// wizard so scaffold can land them inside the new project too.
    @State private var attachments: [UstaAttachment] = []

    var onOpened: (Usta_V1_Workspace) -> Void = { _ in }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider().overlay(UstaTheme.border)
            content
        }
        .frame(minWidth: 640, minHeight: 520)
        .background(UstaTheme.panel)
        .task {
            providers = await client.listProviders()
            provider = ModelCatalog.planner(among: providers)
            model = ModelCatalog.defaultModel(provider)
        }
    }

    private var header: some View {
        HStack(spacing: 10) {
            Image(systemName: "sparkles").foregroundStyle(.tint)
            Text("New Project").font(UstaTheme.display(13))
            Spacer()
            Button("Close") { dismiss() }
                .buttonStyle(.borderless)
        }
        .padding(14)
    }

    @ViewBuilder
    private var content: some View {
        switch step {
        case .describe:    describeStep
        case .review:      reviewStep
        case .grill:       grillStep
        case .scaffolding: scaffoldingStep
        case .done:        doneStep
        }
    }

    // MARK: describe

    private var describeStep: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("What do you want to build?")
                .font(UstaTheme.display(15))
            Text("Describe the project in 1–3 sentences — or drop in a mockup, spec or screen recording and let the team read it.")
                .font(.callout).foregroundStyle(UstaTheme.dim)
            ZStack(alignment: .topTrailing) {
                TextEditor(text: $idea)
                    .scrollContentBackground(.hidden)
                    .padding(8)
                    .background(UstaTheme.cell)
                    .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall).stroke(UstaTheme.border))
                    .frame(minHeight: 140)
                    .font(.system(size: 13))
                DictationButton(text: $idea)
                    .padding(10)
            }
            AttachmentBar(attachments: $attachments)

            HStack(spacing: 12) {
                providerPicker
                modelPicker
                Spacer()
                if working { ProgressView().scaleEffect(0.7) }
                Button {
                    Task { await propose() }
                } label: {
                    Label("Propose Team", systemImage: "wand.and.stars")
                }
                .keyboardShortcut(.return, modifiers: [.command])
                .disabled(working || idea.trimmingCharacters(in: .whitespaces).isEmpty)
                .buttonStyle(.ustaPrimary)
            }
            if working {
                Text("Planning the team. This can take a minute or two.")
                    .font(.caption).foregroundStyle(UstaTheme.dim)
            }
            if let e = errorMsg {
                Text(e).font(.caption).foregroundStyle(UstaTheme.danger).textSelection(.enabled)
            }
            Spacer()
        }
        .padding(18)
    }

    private var providerPicker: some View {
        Menu {
            ForEach(providers, id: \.name) { p in
                Button {
                    provider = p.name
                    if !p.defaultModels.contains(model) {
                        model = p.defaultModels.first ?? model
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
            Label(ModelCatalog.label(provider), systemImage: "server.rack")
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
    }

    private var modelPicker: some View {
        let models = providers.first(where: { $0.name == provider })?.defaultModels ?? [model]
        return Menu {
            ForEach(models, id: \.self) { m in
                Button(m) { model = m }
            }
        } label: {
            Label(model, systemImage: "cpu")
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
    }

    // MARK: review

    @ViewBuilder
    private var reviewStep: some View {
        if let p = proposal {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    HStack(alignment: .top, spacing: 14) {
                        VStack(alignment: .leading) {
                            Text(p.projectName).font(UstaTheme.display(19))
                            Text(p.projectSlug).font(.caption).foregroundStyle(UstaTheme.dim)
                        }
                        Spacer()
                    }
                    Text(p.summary).foregroundStyle(.primary)

                    if !p.stack.isEmpty {
                        sectionLabel("Stack")
                        wrappingTags(p.stack.map { tag in (tag.name, tag.category) })
                    }
                    if !p.firstSteps.isEmpty {
                        sectionLabel("First steps")
                        Text(p.firstSteps).foregroundStyle(.primary).font(.callout)
                    }

                    HStack {
                        sectionLabel("Team")
                        Spacer()
                        Menu {
                            Text("Set ALL roles to:").font(.caption)
                            Button("Claude (anthropic)") { setAllProviders("anthropic") }
                            Button("Codex (openai)")     { setAllProviders("openai") }
                            Button("Gemini")             { setAllProviders("gemini") }
                            Button("Ollama")             { setAllProviders("ollama") }
                        } label: { Label("Set all", systemImage: "wand.and.stars") }
                            .menuStyle(.borderlessButton).fixedSize()
                            .help("Switch every role's provider/CLI at once")
                        Button {
                            showAddRole = true
                        } label: { Label("Add Role", systemImage: "plus") }
                            .buttonStyle(.ustaSecondary).controlSize(.small)
                    }
                    VStack(spacing: 8) {
                        ForEach(p.team.indices, id: \.self) { i in
                            ProposedRoleCard(
                                role: Binding(
                                    get: { proposal?.team[i] ?? p.team[i] },
                                    set: { newVal in proposal?.team[i] = newVal }
                                ),
                                onDelete: {
                                    let name = p.team[i].name
                                    proposal?.team.removeAll { $0.name == name }
                                }
                            )
                        }
                    }
                }
                .padding(18)
            }
            Divider().overlay(UstaTheme.border)
            HStack {
                Button("Back") { step = .describe }
                Spacer()
                if working { ProgressView().scaleEffect(0.7).padding(.trailing, 6) }
                Button {
                    Task { await startGrill() }
                } label: {
                    Label("Refine with Grill", systemImage: "questionmark.bubble")
                }
                .buttonStyle(.ustaSecondary)
                .disabled(working)
                .help("PM asks 6-8 targeted questions to fill gaps before scaffolding")
                Button("Create Project…") { Task { await scaffold() } }
                    .keyboardShortcut(.defaultAction)
                    .buttonStyle(.ustaPrimary)
                    .disabled(working)
            }
            .padding(14)
            .sheet(isPresented: $showAddRole) {
                RoleEditor(onSave: { newRole in
                    proposal?.team.append(newRole)
                })
            }
        } else {
            Text("(no proposal)").padding()
        }
    }

    private func sectionLabel(_ s: String) -> some View {
        Text(s.uppercased())
            .font(UstaTheme.label(10))
            .foregroundStyle(UstaTheme.dim2)
            .tracking(1)
    }

    private func wrappingTags(_ tags: [(String, String)]) -> some View {
        FlowLayout(spacing: 6) {
            ForEach(Array(tags.enumerated()), id: \.offset) { _, t in
                HStack(spacing: 4) {
                    Text(t.0).font(.caption)
                    if !t.1.isEmpty {
                        Text(t.1).font(.system(size: 9)).foregroundStyle(UstaTheme.dim)
                    }
                }
                .padding(.horizontal, 8).padding(.vertical, 3)
                .background(UstaTheme.cell)
                .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall).stroke(UstaTheme.border))
                .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall))
            }
        }
    }

    // MARK: grill

    private var grillStep: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    HStack(spacing: 8) {
                        Image(systemName: "questionmark.bubble.fill").foregroundStyle(.tint)
                        Text("Refine the plan").font(UstaTheme.display(15))
                    }
                    Text("PM has a few targeted questions before we scaffold. Tap an option or type your own. Skip questions you don't care about.")
                        .font(.callout).foregroundStyle(UstaTheme.dim)
                    if grillQuestions.isEmpty {
                        HStack(spacing: 10) {
                            ProgressView().scaleEffect(0.7)
                            Text(grillStatus.isEmpty ? "Generating questions…" : grillStatus)
                                .foregroundStyle(UstaTheme.dim)
                        }
                        .padding(.vertical, 24)
                    } else {
                        ForEach(Array(grillQuestions.enumerated()), id: \.offset) { idx, q in
                            grillQuestionCard(index: idx, q: q)
                        }
                    }
                    if let e = errorMsg {
                        Text(e).font(.caption).foregroundStyle(UstaTheme.danger)
                    }
                }
                .padding(18)
            }
            Divider().overlay(UstaTheme.border)
            HStack {
                Button("Cancel") { step = .review; errorMsg = nil }
                Spacer()
                if working { ProgressView().scaleEffect(0.7).padding(.trailing, 6) }
                Button {
                    Task { await applyGrill() }
                } label: {
                    Label("Apply Answers & Re-propose", systemImage: "sparkles")
                }
                .buttonStyle(.ustaPrimary)
                .disabled(working || grillQuestions.isEmpty || grillAnswers.values.allSatisfy { $0.trimmingCharacters(in: .whitespaces).isEmpty })
            }
            .padding(14)
        }
    }

    private func grillQuestionCard(index: Int, q: Usta_V1_GrillQuestion) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .top, spacing: 6) {
                Text("\(index + 1).").font(.body.bold()).foregroundStyle(UstaTheme.dim)
                Text(q.question).font(.body.bold())
            }
            if !q.rationale.isEmpty {
                Text(q.rationale).font(.caption).foregroundStyle(UstaTheme.dim)
            }
            if !q.options.isEmpty {
                FlowLayout(spacing: 6) {
                    ForEach(q.options, id: \.self) { opt in
                        let selected = grillAnswers[q.id] == opt
                        Button {
                            grillAnswers[q.id] = selected ? "" : opt
                        } label: {
                            Text(opt).font(.caption)
                                .padding(.horizontal, 10).padding(.vertical, 4)
                                .background(selected ? UstaTheme.signal.opacity(0.25) : UstaTheme.cell)
                                .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusLarge).stroke(selected ? UstaTheme.signal : UstaTheme.border))
                                .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusLarge))
                                .foregroundStyle(.primary)
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
            if q.allowFreeText {
                TextField("Or type your own answer…",
                          text: Binding(
                            get: { grillAnswers[q.id] ?? "" },
                            set: { grillAnswers[q.id] = $0 }
                          ))
                    .textFieldStyle(.plain)
                    .font(.system(size: 12))
                    .padding(8)
                    .background(UstaTheme.cell)
                    .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusSmall).stroke(UstaTheme.border))
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(UstaTheme.cell.opacity(0.5))
        .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusMedium).stroke(UstaTheme.border))
        .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusMedium))
    }

    // MARK: scaffolding / done

    private var scaffoldingStep: some View {
        VStack(spacing: 16) {
            ProgressView()
            Text("Creating project + writing roles…").foregroundStyle(UstaTheme.dim)
            if let e = errorMsg { Text(e).font(.caption).foregroundStyle(UstaTheme.danger) }
            Spacer()
        }
        .padding(40)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var doneStep: some View {
        VStack(spacing: 14) {
            Image(systemName: "checkmark.circle.fill").font(.system(size: 48)).foregroundStyle(UstaTheme.ok)
            if let ws = openedWS {
                Text("Created \(ws.name)").font(UstaTheme.display(15))
                Text(ws.path).font(.caption).foregroundStyle(UstaTheme.dim).textSelection(.enabled)
            }
            Button("Open Workspace") {
                if let ws = openedWS { onOpened(ws); dismiss() }
            }
            .buttonStyle(.ustaPrimary)
            .keyboardShortcut(.defaultAction)
            Spacer()
        }
        .padding(40)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: actions

    /// Switch every proposed role to one provider + its default model.
    private func setAllProviders(_ p: String) {
        let model = ModelCatalog.defaultModel(p)
        guard proposal != nil else { return }
        for i in proposal!.team.indices {
            proposal!.team[i].use(provider: p, model: model)
        }
    }

    private func propose() async {
        working = true; errorMsg = nil
        defer { working = false }
        if let p = await client.proposeProject(idea: idea, provider: provider, model: model, attachments: attachments) {
            proposal = p
            step = .review
        } else {
            errorMsg = client.lastError ?? "no proposal"
        }
    }

    private func startGrill() async {
        guard let p = proposal else { return }
        step = .grill
        grillQuestions = []
        grillAnswers = [:]
        grillStatus = "Generating questions…"
        working = true; errorMsg = nil
        defer { working = false }
        let qs = await client.generateGrillQuestions(idea: idea, proposal: p, provider: provider)
        grillQuestions = qs
        if qs.isEmpty {
            errorMsg = client.lastError ?? "no questions returned"
        }
    }

    private func applyGrill() async {
        guard let p = proposal else { return }
        let answers: [(String, String)] = grillQuestions.compactMap { q in
            let a = (grillAnswers[q.id] ?? "").trimmingCharacters(in: .whitespaces)
            return a.isEmpty ? nil : (q.id, a)
        }
        guard !answers.isEmpty else { return }
        working = true; errorMsg = nil
        defer { working = false }
        if let refined = await client.refineProposal(idea: idea, current: p,
                                                     questions: grillQuestions,
                                                     answers: answers,
                                                     provider: provider, model: model) {
            proposal = refined
            step = .review
        } else {
            errorMsg = client.lastError ?? "refine failed"
        }
    }

    private func scaffold() async {
        guard let p = proposal else { return }
        let panel = NSOpenPanel()
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        panel.allowsMultipleSelection = false
        panel.prompt = "Choose Parent Folder"
        panel.message = "Project '\(p.projectSlug)' will be created inside the folder you pick."
        guard panel.runModal() == .OK, let url = panel.url else { return }
        step = .scaffolding
        errorMsg = nil
        // Synthesize idea + answered grill Q&A so daemon's auto-orchestrate
        // sees ALL context (not just original brief).
        var enriched = idea.trimmingCharacters(in: .whitespacesAndNewlines)
        let qa: [(String, String)] = grillQuestions.compactMap { q in
            let a = (grillAnswers[q.id] ?? "").trimmingCharacters(in: .whitespaces)
            return a.isEmpty ? nil : (q.question, a)
        }
        if !qa.isEmpty {
            enriched += "\n\n--- Refinements from grill ---\n"
            for (q, a) in qa { enriched += "- \(q) → \(a)\n" }
        }
        if let resp = await client.scaffoldProject(proposal: p, parentDir: url.path,
                                                   idea: enriched, provider: provider, model: model,
                                                   attachments: attachments) {
            openedWS = resp.workspace
            step = .done
        } else {
            errorMsg = client.lastError ?? "scaffold failed"
            step = .review
        }
    }
}

struct ProposedRoleCard: View {
    @Binding var role: Usta_V1_ProposedRole
    var onDelete: (() -> Void)? = nil

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                RoleGlyph(name: role.name, size: 22)
                Text(role.name).font(.body.bold())
                Spacer()
                providerMenu
                modelMenu
                if let onDelete {
                    Button(action: onDelete) { Image(systemName: "trash") }
                        .buttonStyle(.borderless).foregroundStyle(UstaTheme.danger)
                }
            }
            Text(role.why).font(.caption).foregroundStyle(UstaTheme.dim)
            if !role.tools.isEmpty {
                Text("tools: \(role.tools.joined(separator: ", "))")
                    .font(.system(size: 10)).foregroundStyle(UstaTheme.dim2)
            }
            if !role.claudeSkills.isEmpty {
                Text("skills: \(role.claudeSkills.joined(separator: ", "))")
                    .font(.system(size: 10)).foregroundStyle(UstaTheme.dim2)
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(UstaTheme.cell)
        .overlay(
            RoundedRectangle(cornerRadius: UstaTheme.radiusMedium)
                .stroke(UstaTheme.roleColor(for: role.name).opacity(0.5))
        )
        .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusMedium))
    }

    private var providerMenu: some View {
        Menu(role.recommendedProvider.isEmpty ? "provider" : role.recommendedProvider) {
            ForEach(ModelCatalog.roleProviders, id: \.self) { p in
                Button(p) {
                    if p != role.recommendedProvider { role.use(provider: p, model: ModelCatalog.defaultModel(p)) }
                }
            }
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
        .font(.caption2)
    }

    private var modelMenu: some View {
        let models = ModelCatalog.models[role.recommendedProvider] ?? [role.recommendedModel]
        return Menu(role.recommendedModel.isEmpty ? "model" : role.recommendedModel) {
            ForEach(models, id: \.self) { m in
                Button(m) { role.use(provider: role.recommendedProvider, model: m) }
            }
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
        .font(.caption2)
    }
}

/// Minimal flow layout (SwiftUI 16+).
struct FlowLayout: Layout {
    var spacing: CGFloat = 6
    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let maxW = proposal.width ?? .infinity
        var x: CGFloat = 0; var y: CGFloat = 0; var rowH: CGFloat = 0
        for s in subviews {
            let sz = s.sizeThatFits(.unspecified)
            if x + sz.width > maxW {
                x = 0; y += rowH + spacing; rowH = 0
            }
            x += sz.width + spacing
            rowH = max(rowH, sz.height)
        }
        return CGSize(width: maxW.isFinite ? maxW : x, height: y + rowH)
    }
    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let maxW = bounds.width
        var x: CGFloat = bounds.minX
        var y: CGFloat = bounds.minY
        var rowH: CGFloat = 0
        for s in subviews {
            let sz = s.sizeThatFits(.unspecified)
            if x + sz.width > bounds.minX + maxW {
                x = bounds.minX; y += rowH + spacing; rowH = 0
            }
            s.place(at: CGPoint(x: x, y: y), proposal: .init(sz))
            x += sz.width + spacing
            rowH = max(rowH, sz.height)
        }
    }
}
