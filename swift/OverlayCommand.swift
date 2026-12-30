import Foundation

enum OverlayWindowKind: String, Codable, Sendable {
    case status
    case control
    case diagnostic
}

enum OverlayWindowLevel: String, Codable, Sendable {
    case normal
    case floating
    case fullscreen
}

enum OverlayCommandError: Error, Equatable {
    case invalidID
    case invalidDimensions
    case invalidCoordinates
    case invalidArguments
}

enum OverlayCommand: Sendable {
    case register(
        id: String,
        kind: OverlayWindowKind,
        width: Double,
        height: Double
    )
    case close(id: String)
    case setMousePassthrough(id: String, enabled: Bool)
    case setFrame(
        id: String,
        x: Double,
        y: Double,
        width: Double,
        height: Double
    )
    case setLevel(id: String, level: OverlayWindowLevel)
    case setVisible(id: String, visible: Bool)
    case setText(id: String, text: String)
    case setCraftDrawerVisibility(id: String, visible: Bool, screenOpen: Bool?)
    case setCraftDrawerItems(id: String, items: [CraftDrawerItem], bridgeEnabled: Bool)
    case craftIntent(id: String, intent: CraftIntentPayload)
    case getState(id: String)
    case heartbeat
    case cleanupAll

    func validate() throws {
        func validateID(_ id: String) throws {
            let valid = id.range(
                of: "^[A-Za-z0-9_-]{1,64}$",
                options: .regularExpression
            ) != nil

            guard valid else {
                throw OverlayCommandError.invalidID
            }
        }

        func validateDimensions(_ width: Double, _ height: Double) throws {
            guard width.isFinite,
                  height.isFinite,
                  (64...8192).contains(width),
                  (64...8192).contains(height) else {
                throw OverlayCommandError.invalidDimensions
            }
        }

        func validateCoordinates(_ x: Double, _ y: Double) throws {
            guard x.isFinite,
                  y.isFinite,
                  (-16384...16384).contains(x),
                  (-16384...16384).contains(y) else {
                throw OverlayCommandError.invalidCoordinates
            }
        }

        switch self {
        case let .register(id, _, width, height):
            try validateID(id)
            try validateDimensions(width, height)

        case let .close(id):
            try validateID(id)

        case let .setMousePassthrough(id, _):
            try validateID(id)

        case let .setFrame(id, x, y, width, height):
            try validateID(id)
            try validateCoordinates(x, y)
            try validateDimensions(width, height)

        case let .setLevel(id, _):
            try validateID(id)

        case let .setVisible(id, _):
            try validateID(id)

        case let .setText(id, _):
            try validateID(id)

        case let .setCraftDrawerVisibility(id, _, _):
            try validateID(id)

        case let .setCraftDrawerItems(id, _, _):
            try validateID(id)

        case let .craftIntent(id, intent):
            try validateID(id)
            guard !intent.itemID.isEmpty, intent.count > 0 else {
                throw OverlayCommandError.invalidArguments
            }

        case let .getState(id):
            try validateID(id)

        case .heartbeat, .cleanupAll:
            break
        }
    }
}
