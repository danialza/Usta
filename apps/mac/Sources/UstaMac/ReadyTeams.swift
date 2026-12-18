import SwiftUI

/// A team that comes with the app (a `.ustateam.yaml` from `templates/`).
struct ReadyTeam: Identifiable {
    let name: String
    let about: String
    let roles: [String]
    let yaml: String
    var id: String { name }

    /// Reads only what the gallery shows; the daemon reads the whole file.
    init?(yaml: String) {
        var name = "", about = "", roles: [String] = []
        var inRoles = false
        func value(_ line: String, _ key: String) -> String? {
            guard line.hasPrefix(key) else { return nil }
            return line.dropFirst(key.count).trimmingCharacters(in: CharacterSet(charactersIn: " \"'"))
        }
        for line in yaml.components(separatedBy: .newlines) {
            if line.hasPrefix("roles:") { inRoles = true }
            if inRoles {
                if let r = value(line, "- name:") { roles.append(r) }
            } else if let n = value(line, "name:") {
                name = n
            } else if let d = value(line, "description:") {
                about = d
            }
        }
        guard !name.isEmpty, !roles.isEmpty else { return nil }
        self.name = name
        self.about = about
        self.roles = roles
        self.yaml = yaml
    }

    var title: String { name.split(separator: "-").map { $0 == "api" ? "API" : $0.capitalized }.joined(separator: " ") }

    static func all() -> [ReadyTeam] {
        AppResources.teamFiles().compactMap {
            (try? String(contentsOf: $0, encoding: .utf8)).flatMap(ReadyTeam.init(yaml:))
        }
    }
}

/// Pick one of the teams that come with the app.
struct ReadyTeamsSheet: View {
    @Environment(\.dismiss) private var dismiss
    let pickTitle: String
    let onPick: (ReadyTeam) -> Void
    @State private var teams: [ReadyTeam] = []

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text("Ready-made teams").font(UstaTheme.display(19))
                Spacer()
                Button("Cancel") { dismiss() }
            }
            Text("No planning and no API key: the roles work in Claude Code, on your Claude plan.")
                .font(.callout).foregroundStyle(UstaTheme.dim)
            if teams.isEmpty {
                Text("This copy of Usta came without its team files.").foregroundStyle(UstaTheme.dim)
            }
            ScrollView {
                VStack(spacing: 10) { ForEach(teams) { card($0) } }
            }
        }
        .padding(20)
        .frame(width: 540, height: 400)
        .background(UstaTheme.panel)
        .onAppear { teams = ReadyTeam.all() }
    }

    private func card(_ team: ReadyTeam) -> some View {
        HStack(alignment: .top, spacing: 12) {
            VStack(alignment: .leading, spacing: 6) {
                Text(team.title).font(.body.bold())
                Text(team.about).font(.caption).foregroundStyle(UstaTheme.dim)
                    .fixedSize(horizontal: false, vertical: true)
                HStack(spacing: 10) {
                    ForEach(team.roles, id: \.self) { r in
                        HStack(spacing: 4) {
                            RoleGlyph(name: r, size: 14)
                            Text(r).font(UstaTheme.label(10)).foregroundStyle(UstaTheme.dim)
                        }
                    }
                }
            }
            Spacer(minLength: 0)
            Button(pickTitle) { dismiss(); onPick(team) }
                .buttonStyle(.ustaPrimary).controlSize(.small)
        }
        .padding(14)
        .background(UstaTheme.cell)
        .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusMedium).stroke(UstaTheme.border))
        .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusMedium))
    }
}
