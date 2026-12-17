import Foundation
import UstaProto

/// One project's ChatPaneModels, by role. They outlive the panes, so a project
/// switch keeps the messages, the draft and what was already sent.
@MainActor
final class ChatPaneModelCache {
    private var models: [String: ChatPaneModel] = [:]

    func model(for role: Usta_V1_Role, workspaceID: String) -> ChatPaneModel {
        if let existing = models[role.name] { return existing }
        let fresh = ChatPaneModel(role: role, workspaceID: workspaceID)
        models[role.name] = fresh
        return fresh
    }

    func drop(role: String) { models.removeValue(forKey: role) }
    func clear() { models.removeAll() }
}
