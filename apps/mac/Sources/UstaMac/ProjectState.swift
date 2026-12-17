import Foundation

/// Everything the app keeps in memory about one open project.
///
/// The view for a project is rebuilt each time you switch, so nothing of the
/// last project can leak into the next one. What must survive a switch lives
/// here, one per project: terminals stay attached, drafts and "already sent"
/// marks stay, and messages between views travel on the project's own
/// `bus.notes`, so a prompt meant for one @frontend can't reach another's.
@MainActor
final class ProjectState {
    let bus = WorkspaceBus()
    let terminals = TerminalSessionCache()
    let panes = ChatPaneModelCache()

    private static var open: [String: ProjectState] = [:]

    static func of(_ workspaceID: String) -> ProjectState {
        if let p = open[workspaceID] { return p }
        let p = ProjectState()
        open[workspaceID] = p
        return p
    }

    /// The project left the list.
    static func forget(_ workspaceID: String) {
        guard let p = open.removeValue(forKey: workspaceID) else { return }
        p.bus.stop()
        p.terminals.clear()
        p.panes.clear()
    }
}
