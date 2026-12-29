import Foundation
import LyrebirdCore
import Security

/// Holds the one signed-in account, token included.
nonisolated enum Keychain {
    struct Failure: LocalizedError {
        let status: OSStatus

        var errorDescription: String? {
            let reason = SecCopyErrorMessageString(status, nil) as String? ?? "error \(status)"
            return "The Keychain refused to store the sign-in: \(reason)"
        }
    }

    /// `Account` itself is generated code, so it isn't Codable.
    private struct Stored: Codable {
        let serverUrl, serverId, userId, userName, token: String
    }

    private static var item: [CFString: Any] {
        [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: "org.lyrebird.desktop2",
            kSecAttrAccount: "account",
        ]
    }

    static func account() -> Account? {
        var query = item
        query[kSecReturnData] = true
        var found: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &found) == errSecSuccess,
              let data = found as? Data,
              let stored = try? JSONDecoder().decode(Stored.self, from: data)
        else { return nil }
        return Account(
            serverUrl: stored.serverUrl,
            serverId: stored.serverId,
            userId: stored.userId,
            userName: stored.userName,
            token: stored.token
        )
    }

    static func save(_ account: Account) throws {
        let stored = Stored(
            serverUrl: account.serverUrl,
            serverId: account.serverId,
            userId: account.userId,
            userName: account.userName,
            token: account.token
        )
        clear()
        var new = item
        new[kSecValueData] = try JSONEncoder().encode(stored)
        new[kSecAttrAccessible] = kSecAttrAccessibleAfterFirstUnlock
        let status = SecItemAdd(new as CFDictionary, nil)
        guard status == errSecSuccess else { throw Failure(status: status) }
    }

    static func clear() {
        SecItemDelete(item as CFDictionary)
    }
}
