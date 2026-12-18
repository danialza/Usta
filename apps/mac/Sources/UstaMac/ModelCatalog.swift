import Foundation
import UstaProto

/// The models each provider offers. The daemon has the only list (with the
/// prices); this is what it last told us.
@MainActor
enum ModelCatalog {
    /// Providers a role can run on. "claude-code" is not one: it plans.
    static let roleProviders = ["anthropic", "openai", "gemini", "ollama"]

    private(set) static var models: [String: [String]] = [:]

    static func update(_ providers: [Usta_V1_ProviderInfo]) {
        for p in providers { models[p.name] = p.defaultModels }
    }

    static func defaultModel(_ provider: String) -> String {
        models[provider]?.first ?? ""
    }

    /// What a provider is called in the app.
    static func label(_ provider: String) -> String {
        switch provider {
        case "claude-code": return "Claude plan"
        case "anthropic":   return "Claude API key"
        case "openai":      return "OpenAI API key"
        case "gemini":      return "Gemini API key"
        case "ollama":      return "Ollama (on this Mac)"
        default:            return provider
        }
    }

    /// Who plans when the user hasn't chosen: what they have, Claude first.
    static func planner(among providers: [Usta_V1_ProviderInfo]) -> String {
        ["anthropic", "claude-code", "openai", "gemini"].first { name in
            providers.contains { $0.name == name && $0.available }
        } ?? "claude-code"
    }
}

extension Usta_V1_ProposedRole {
    /// Move the role to a provider and model, and its terminal with it.
    @MainActor
    mutating func use(provider: String, model: String) {
        recommendedProvider = provider
        recommendedModel = model
        if !cliCommand.isEmpty {
            cliCommand = AssistantPane.defaultCommand(provider: provider, model: model)
        }
    }
}
