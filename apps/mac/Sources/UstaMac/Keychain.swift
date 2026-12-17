import Foundation
import Security

/// API keys, in the login keychain and nowhere else.
///
/// All keys share one item, so macOS asks at most once, not once per key. It
/// only asks at all when the app's signature changed: never for releases,
/// which carry the same Developer ID, but after each rebuild of an unsigned
/// developer build.
///
/// The newer data-protection keychain is no option: outside the App Store it
/// needs a provisioning profile. Up to 0.2.0 Usta tried it, always failed and
/// kept the keys in a plain file instead. `load` moves such a file in here.
enum Keychain {
    private static let service = "dev.usta.Usta"
    /// One item holds every secret, keyed by account name.
    private static let bundleAccount = "usta.secrets"

    /// What the keychain is known to hold. Nil until a read has succeeded.
    nonisolated(unsafe) private static var cache: [String: String]?
    private static let lock = NSLock()

    // MARK: public API

    static func get(account: String) -> String? {
        let v = load()?[account]
        return (v?.isEmpty ?? true) ? nil : v
    }

    /// False = not saved. There is no second place to put it on purpose.
    @discardableResult
    static func set(_ value: String, account: String) -> Bool {
        // Never write on top of an item we could not read: that would throw
        // the other keys away.
        guard var map = load() else { return false }
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        if (map[account] ?? "") == trimmed { return true }
        if trimmed.isEmpty { map.removeValue(forKey: account) } else { map[account] = trimmed }
        return writeAll(map)
    }

    /// False when macOS refused to open the item.
    static var available: Bool { load() != nil }

    /// Every stored secret, or nil when the keychain refused. Read once.
    private static func load() -> [String: String]? {
        lock.lock(); defer { lock.unlock() }
        if let c = cache { return c }
        guard let stored = readItem() else { return nil }
        guard let old = readPlainFile() else { cache = stored; return stored }
        // The file goes only after the keychain has proved it holds the keys.
        let merged = stored.merging(old) { _, file in file }
        guard writeItem(merged), readItem() == merged else { return nil }
        try? FileManager.default.removeItem(at: plainFileURL)
        cache = merged
        return merged
    }

    // MARK: legacy migration

    /// Do pre-bundle, per-key items still exist? Checked with
    /// `kSecReturnData: false` — asking only for attributes never decrypts a
    /// secret, so this does NOT raise the password dialog.
    static func hasLegacyItems() -> Bool {
        for acct in legacyAccounts {
            let q: [String: Any] = [
                kSecClass as String: kSecClassGenericPassword,
                kSecAttrService as String: service,
                kSecAttrAccount as String: acct,
                kSecReturnAttributes as String: true,
                kSecReturnData as String: false,
                kSecMatchLimit as String: kSecMatchLimitOne,
            ]
            var out: CFTypeRef?
            if SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess { return true }
        }
        return false
    }

    /// Pull the old per-key items into the single bundle. This *does* prompt
    /// (it decrypts), which is why it's user-initiated from Settings rather
    /// than run at launch — one prompt, once, on purpose.
    @discardableResult
    static func migrateLegacyItems() -> Int {
        guard var map = load() else { return 0 }
        var migrated: [String] = []
        for acct in legacyAccounts {
            let q: [String: Any] = [
                kSecClass as String: kSecClassGenericPassword,
                kSecAttrService as String: service,
                kSecAttrAccount as String: acct,
                kSecReturnData as String: true,
                kSecMatchLimit as String: kSecMatchLimitOne,
            ]
            var item: CFTypeRef?
            guard SecItemCopyMatching(q as CFDictionary, &item) == errSecSuccess,
                  let d = item as? Data,
                  let s = String(data: d, encoding: .utf8)?
                      .trimmingCharacters(in: .whitespacesAndNewlines),
                  !s.isEmpty
            else { continue }
            map[acct] = s
            migrated.append(acct)
        }
        guard !migrated.isEmpty else { return 0 }
        // Persist FIRST. Deleting the old items before the new store is
        // written would throw the user's API keys away if anything failed
        // in between.
        guard writeAll(map) else { return 0 }
        for acct in migrated {
            SecItemDelete([
                kSecClass as String: kSecClassGenericPassword,
                kSecAttrService as String: service,
                kSecAttrAccount as String: acct,
            ] as CFDictionary)
        }
        return migrated.count
    }

    private static let legacyAccounts = ["usta.anthropicKey", "usta.geminiKey", "usta.openaiKey"]

    // MARK: the item

    private static var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: bundleAccount,
        ]
    }

    /// Empty when there is no item yet, nil when it can't be read.
    private static func readItem() -> [String: String]? {
        var q = query
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        switch SecItemCopyMatching(q as CFDictionary, &item) {
        case errSecSuccess:
            return (item as? Data).flatMap { try? JSONDecoder().decode([String: String].self, from: $0) }
        case errSecItemNotFound:
            return [:]
        default:
            return nil
        }
    }

    private static func writeItem(_ map: [String: String]) -> Bool {
        guard let data = try? JSONEncoder().encode(map) else { return false }
        let status = SecItemUpdate(query as CFDictionary, [kSecValueData as String: data] as CFDictionary)
        if status != errSecItemNotFound { return status == errSecSuccess }
        var add = query
        add[kSecValueData as String] = data
        add[kSecAttrLabel as String] = "Usta API keys"
        return SecItemAdd(add as CFDictionary, nil) == errSecSuccess
    }

    private static func writeAll(_ map: [String: String]) -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard writeItem(map) else { return false }
        cache = map
        return true
    }

    // MARK: the plain file of 0.2.0 and older

    private static var plainFileURL: URL {
        FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
            .appendingPathComponent("usta/secrets.json")
    }

    private static func readPlainFile() -> [String: String]? {
        guard let d = try? Data(contentsOf: plainFileURL) else { return nil }
        return try? JSONDecoder().decode([String: String].self, from: d)
    }
}
