import Foundation

enum OverlayManagerError: Error, Equatable {
    case duplicateID
    case windowNotFound
}

@MainActor
final class OverlayWindowManager {
    private var windows: [String: OverlayWindow] = [:]
    private var nativeHosts: [String: OverlayNativeWindowHost] = [:]
    private let nativeWindowEnabled: Bool
    private(set) var lastCraftIntent: CraftIntentPayload?
    var onCraftIntent: ((CraftIntentPayload) -> Void)?

    init(nativeWindowEnabled: Bool = false) {
        self.nativeWindowEnabled = nativeWindowEnabled
    }

    @discardableResult
    func apply(_ command: OverlayCommand) throws -> OverlayWindowSnapshot? {
        // Every command is validated before state mutation.
        try command.validate()

        switch command {
        case let .register(id, kind, width, height):
            guard windows[id] == nil else {
                throw OverlayManagerError.duplicateID
            }

            var window = OverlayWindow(
                id: id,
                kind: kind,
                width: width,
                height: height
            )

            if nativeWindowEnabled {
                let host = OverlayNativeWindowHost(initial: window)
                host.syncInto(&window)
                nativeHosts[id] = host
            }

            windows[id] = window
            return window.snapshot

        case let .close(id):
            guard windows.removeValue(forKey: id) != nil else {
                throw OverlayManagerError.windowNotFound
            }

            if let host = nativeHosts.removeValue(forKey: id) {
                host.close()
            }

            return nil

        case let .setMousePassthrough(id, enabled):
            guard var window = windows[id] else {
                throw OverlayManagerError.windowNotFound
            }

            if let host = nativeHosts[id] {
                host.setMousePassthrough(enabled)
                host.syncInto(&window)
            } else {
                window.ignoresMouseEvents = enabled
            }

            windows[id] = window
            return window.snapshot

        case let .setFrame(id, x, y, width, height):
            guard var window = windows[id] else {
                throw OverlayManagerError.windowNotFound
            }

            if let host = nativeHosts[id] {
                host.setFrame(x: x, y: y, width: width, height: height)
                host.syncInto(&window)
            } else {
                window.x = x
                window.y = y
                window.width = width
                window.height = height
            }

            windows[id] = window
            return window.snapshot

        case let .setLevel(id, level):
            guard var window = windows[id] else {
                throw OverlayManagerError.windowNotFound
            }

            if let host = nativeHosts[id] {
                host.setLevel(level)
                host.syncInto(&window)
            } else {
                window.level = level
            }

            windows[id] = window
            return window.snapshot

        case let .setText(id, text):
            guard let window = windows[id] else {
                throw OverlayManagerError.windowNotFound
            }
            if let host = nativeHosts[id] {
                host.setText(text)
            }
            return window.snapshot

        case let .setCraftDrawerVisibility(id, visible, _):
            guard let window = windows[id] else {
                throw OverlayManagerError.windowNotFound
            }
            if let host = nativeHosts[id] {
                host.setCraftDrawerVisible(visible)
            }
            return window.snapshot

        case let .setCraftDrawerItems(id, items, bridgeEnabled):
            guard let window = windows[id] else {
                throw OverlayManagerError.windowNotFound
            }
            if let host = nativeHosts[id] {
                host.setCraftDrawerItems(items, bridgeEnabled: bridgeEnabled)
                host.setCraftIntentHandler { [weak self] intent in
                    self?.lastCraftIntent = intent
                    self?.onCraftIntent?(intent)
                }
            }
            return window.snapshot

        case let .craftIntent(id, intent):
            guard let window = windows[id] else {
                throw OverlayManagerError.windowNotFound
            }
            lastCraftIntent = intent
            onCraftIntent?(intent)
            return window.snapshot

        case let .setVisible(id, visible):
            guard var window = windows[id] else {
                throw OverlayManagerError.windowNotFound
            }

            if let host = nativeHosts[id] {
                host.setVisible(visible)
                host.syncInto(&window)
            } else {
                window.visible = visible
            }

            windows[id] = window
            return window.snapshot

        case let .getState(id):
            guard var window = windows[id] else {
                throw OverlayManagerError.windowNotFound
            }

            if let host = nativeHosts[id] {
                host.syncInto(&window)
                windows[id] = window
            }

            return window.snapshot

        case .heartbeat:
            for (id, host) in nativeHosts {
                if var window = windows[id] {
                    host.syncInto(&window)
                    windows[id] = window
                }
            }
            return nil

        case .cleanupAll:
            for host in nativeHosts.values {
                host.close()
            }
            nativeHosts.removeAll()
            windows.removeAll()
            return nil
        }
    }

    func snapshot() -> [OverlayWindowSnapshot] {
        windows.values
            .map(\.snapshot)
            .sorted { $0.id < $1.id }
    }

    var windowCount: Int {
        windows.count
    }
}
