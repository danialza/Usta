import SwiftUI
import UstaProto

/// Asks before anything from the project's own files may run. The daemon
/// refuses such commands until the exact text shown here has been allowed.
struct CommandReviewSheet: View {
    let projectName: String
    @ObservedObject var bus: WorkspaceBus
    var onAllow: ([Usta_V1_TeamReviewItem]) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Label("“\(projectName)” wants to run things on your Mac", systemImage: "hand.raised.fill")
                .font(UstaTheme.display(15))
            Text("These come from files inside the project (.usta/roles), not from Usta. Allow only what you recognise. If one changes later, Usta asks again.")
                .font(.callout).foregroundStyle(UstaTheme.dim)
                .fixedSize(horizontal: false, vertical: true)
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(bus.review, id: \.self) { item in row(item) }
                }
            }
            HStack {
                Button("Not now") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button("Allow all") { onAllow(bus.review) }
            }
        }
        .padding(20)
        .frame(width: 560, height: 440)
        .background(UstaTheme.panel)
        .onChange(of: bus.review.isEmpty) { _, done in if done { dismiss() } }
    }

    private func row(_ item: Usta_V1_TeamReviewItem) -> some View {
        HStack(alignment: .top, spacing: 12) {
            VStack(alignment: .leading, spacing: 6) {
                Text(item.kind == "command" ? "@\(item.role) starts this command" : "@\(item.role) wants to")
                    .font(.system(size: 12, weight: .semibold))
                Text(Self.visible(item.text))
                    .font(.system(size: 12, design: item.kind == "command" ? .monospaced : .default))
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 0)
            Button("Allow") { onAllow([item]) }.controlSize(.small)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(UstaTheme.cell)
        .overlay(RoundedRectangle(cornerRadius: UstaTheme.radiusMedium).stroke(UstaTheme.border))
        .clipShape(RoundedRectangle(cornerRadius: UstaTheme.radiusMedium))
    }

    /// Spell out characters that could hide or reorder part of a command.
    static func visible(_ s: String) -> String {
        s.unicodeScalars.map { u in
            switch u.properties.generalCategory {
            case .control, .format, .lineSeparator, .paragraphSeparator, .privateUse, .unassigned:
                return u == "\n" ? "⏎\n" : "\\u{\(String(u.value, radix: 16))}"
            case .spaceSeparator where u != " ":
                return "\\u{\(String(u.value, radix: 16))}"
            default:
                return String(u)
            }
        }.joined()
    }
}

/// Stays on top of the project while something still waits for an answer.
struct CommandReviewBanner: View {
    @ObservedObject var bus: WorkspaceBus
    var onReview: () -> Void

    var body: some View {
        if !bus.review.isEmpty {
            HStack(spacing: 8) {
                Image(systemName: "hand.raised.fill").foregroundStyle(UstaTheme.caution)
                Text("This project wants to run its own commands. They wait for your OK.")
                    .font(.system(size: 12))
                Spacer()
                Button("Review…", action: onReview).controlSize(.small)
            }
            .padding(.horizontal, 14).padding(.vertical, 8)
            .background(UstaTheme.caution.opacity(0.10))
        }
    }
}
