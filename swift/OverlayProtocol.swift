import Foundation

enum OverlayProtocol {
    static let version = 1
    static let maximumMessageSize = 16 * 1024
}

struct OverlayIPCRequest: Codable, Sendable {
    let version: Int
    let requestID: String
    let token: String
    let command: String

    let id: String?
    let kind: String?
    let width: Double?
    let height: Double?
    let enabled: Bool?
    let x: Double?
    let y: Double?
    let level: String?
    let visible: Bool?

    init(
        version: Int,
        requestID: String,
        token: String,
        command: String,
        id: String?,
        kind: String?,
        width: Double?,
        height: Double?,
        enabled: Bool?,
        x: Double? = nil,
        y: Double? = nil,
        level: String? = nil,
        visible: Bool? = nil
    ) {
        self.version = version
        self.requestID = requestID
        self.token = token
        self.command = command
        self.id = id
        self.kind = kind
        self.width = width
        self.height = height
        self.enabled = enabled
        self.x = x
        self.y = y
        self.level = level
        self.visible = visible
    }
}

struct OverlayIPCResponse: Codable, Sendable {
    let version: Int
    let requestID: String?
    let success: Bool
    let error: String?
    let window: OverlayWindowSnapshot?
}
