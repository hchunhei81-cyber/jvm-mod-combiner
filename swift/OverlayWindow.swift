import AppKit
import Foundation

struct OverlayWindow: Sendable {
    let id: String
    let kind: OverlayWindowKind
    var x: Double
    var y: Double
    var width: Double
    var height: Double
    var level: OverlayWindowLevel
    var visible: Bool
    var ignoresMouseEvents: Bool

    init(
        id: String,
        kind: OverlayWindowKind,
        width: Double,
        height: Double,
        x: Double = 0,
        y: Double = 0,
        level: OverlayWindowLevel = .floating,
        visible: Bool = false
    ) {
        self.id = id
        self.kind = kind
        self.x = x
        self.y = y
        self.width = width
        self.height = height
        self.level = level
        self.visible = visible

        // Safe default: input is not silently discarded.
        self.ignoresMouseEvents = false
    }
}

struct OverlayWindowSnapshot: Codable, Sendable {
    let id: String
    let kind: OverlayWindowKind
    let x: Double
    let y: Double
    let width: Double
    let height: Double
    let level: OverlayWindowLevel
    let visible: Bool
    let ignoresMouseEvents: Bool
}

extension OverlayWindow {
    var snapshot: OverlayWindowSnapshot {
        OverlayWindowSnapshot(
            id: id,
            kind: kind,
            x: x,
            y: y,
            width: width,
            height: height,
            level: level,
            visible: visible,
            ignoresMouseEvents: ignoresMouseEvents
        )
    }
}

@MainActor
final class OverlayNativeCanvasView: NSView {
    private static let labelFont: NSFont =
        NSFont(name: "Menlo-Bold", size: 11)
        ?? NSFont.userFixedPitchFont(ofSize: 11)
        ?? NSFont.systemFont(ofSize: 11)

    var labelText: String {
        didSet {
            if oldValue != labelText {
                cachedLabel = nil
            }
        }
    }
    private var cachedLabel: (text: String, attr: NSAttributedString, size: NSSize)?

    init(frame: NSRect, labelText: String) {
        self.labelText = labelText
        super.init(frame: frame)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is unavailable")
    }

    override var isOpaque: Bool { false }

    private func resolveCachedLabel() -> (attr: NSAttributedString, size: NSSize) {
        if let cached = cachedLabel, cached.text == labelText {
            return (cached.attr, cached.size)
        }
        let paragraph = NSMutableParagraphStyle()
        paragraph.lineSpacing = 2.0
        paragraph.lineBreakMode = .byTruncatingTail
        let attrs: [NSAttributedString.Key: Any] = [
            .font: Self.labelFont,
            .foregroundColor: NSColor.white,
            .paragraphStyle: paragraph,
        ]
        let attr = NSAttributedString(string: labelText, attributes: attrs)
        let size = attr.size()
        cachedLabel = (labelText, attr, size)
        return (attr, size)
    }

    override func draw(_ dirtyRect: NSRect) {
        guard NSGraphicsContext.current != nil, bounds.width > 4, bounds.height > 4 else {
            return
        }
        NSColor.clear.setFill()
        dirtyRect.fill()

        let inset = bounds.insetBy(dx: 2, dy: 2)
        let border = NSBezierPath(roundedRect: inset, xRadius: 10, yRadius: 10)
        NSColor(calibratedRed: 0.10, green: 0.65, blue: 0.95, alpha: 0.08).setFill()
        border.fill()
        NSColor(calibratedRed: 0.20, green: 0.80, blue: 1.00, alpha: 0.85).setStroke()
        border.lineWidth = 2.0
        border.stroke()

        guard !labelText.isEmpty, bounds.width > 24, bounds.height > 20 else { return }
        let (label, size) = resolveCachedLabel()
        let maxPillWidth = bounds.width - 20
        let maxPillHeight = bounds.height - 16
        let pillWidth = min(ceil(size.width) + 14, maxPillWidth)
        let pillHeight = min(ceil(size.height) + 8, maxPillHeight)
        let pillRect = NSRect(
            x: 10,
            y: max(8, bounds.height - pillHeight - 10),
            width: pillWidth,
            height: pillHeight
        )
        NSColor(calibratedWhite: 0.05, alpha: 0.72).setFill()
        NSBezierPath(roundedRect: pillRect, xRadius: 5, yRadius: 5).fill()
        let textRect = NSRect(
            x: pillRect.minX + 7,
            y: pillRect.minY + 4,
            width: max(0, pillRect.width - 14),
            height: max(0, pillRect.height - 8)
        )
        label.draw(with: textRect, options: [.usesLineFragmentOrigin, .usesFontLeading])
    }
}

@MainActor
final class NonActivatingOverlayPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

@MainActor
final class OverlayNativeWindowHost {
    let window: NSWindow
    private let canvas: OverlayNativeCanvasView
    private let craftDrawer: CraftDrawerView

    init(initial: OverlayWindow) {
        let frame = Self.toAppKitFrame(
            x: initial.x,
            y: initial.y,
            width: initial.width,
            height: initial.height
        )
        let win = NonActivatingOverlayPanel(
            contentRect: frame,
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        win.isReleasedWhenClosed = false
        win.hidesOnDeactivate = false
        win.isOpaque = false
        win.backgroundColor = .clear
        win.hasShadow = false
        win.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        win.ignoresMouseEvents = initial.ignoresMouseEvents
        win.level = Self.nsLevel(initial.level)

        let view = OverlayNativeCanvasView(
            frame: NSRect(origin: .zero, size: frame.size),
            labelText: "Overlay: \(initial.id) (\(initial.kind.rawValue))"
        )
        view.autoresizingMask = [.width, .height]
        let drawerWidth = min(280, max(200, frame.size.width - 16))
        let drawer = CraftDrawerView(
            frame: NSRect(
                x: max(8, frame.size.width - drawerWidth - 8),
                y: 8,
                width: drawerWidth,
                height: max(120, frame.size.height - 16)
            )
        )
        drawer.autoresizingMask = [.minXMargin, .height]
        view.addSubview(drawer)

        win.contentView = view
        win.setFrame(frame, display: true)

        if initial.visible {
            win.orderFrontRegardless()
        } else {
            win.orderOut(nil)
        }

        self.window = win
        self.canvas = view
        self.craftDrawer = drawer
    }

    func setFrame(x: Double, y: Double, width: Double, height: Double) {
        let target = Self.toAppKitFrame(x: x, y: y, width: width, height: height)
        window.setFrame(target, display: true)
        window.setContentSize(target.size)
        canvas.needsDisplay = true
    }

    func setMousePassthrough(_ enabled: Bool) {
        window.ignoresMouseEvents = enabled
    }

    func setLevel(_ level: OverlayWindowLevel) {
        window.level = Self.nsLevel(level)
    }

    func setVisible(_ visible: Bool) {
        if visible {
            window.orderFrontRegardless()
        } else {
            window.orderOut(nil)
        }
    }

    func setText(_ text: String) {
        let clamped = String(text.prefix(512))
        if canvas.labelText != clamped {
            canvas.labelText = clamped
            canvas.needsDisplay = true
        }
    }

    func setCraftDrawerVisible(_ visible: Bool) {
        craftDrawer.isDrawerVisible = visible
    }

    func setCraftDrawerItems(_ items: [CraftDrawerItem], bridgeEnabled: Bool) {
        craftDrawer.craftBridgeEnabled = bridgeEnabled
        craftDrawer.items = items
    }

    func setCraftIntentHandler(_ handler: @escaping (CraftIntentPayload) -> Void) {
        craftDrawer.onCraftIntent = handler
    }

    func syncInto(_ model: inout OverlayWindow) {
        let frame = window.frame
        let cg = Self.fromAppKitFrame(frame)
        model.x = cg.x
        model.y = cg.y
        model.width = cg.width
        model.height = cg.height
        model.ignoresMouseEvents = window.ignoresMouseEvents
        model.level = Self.fromNSLevel(window.level)
        model.visible = window.isVisible
    }

    func close() {
        window.orderOut(nil)
        window.close()
    }

    private static func primaryScreenHeight() -> Double {
        if let primary = NSScreen.screens.first(where: { $0.frame.origin == .zero }) {
            return Double(primary.frame.height)
        }
        return Double(NSScreen.main?.frame.height ?? 0)
    }

    private static func toAppKitFrame(
        x: Double,
        y: Double,
        width: Double,
        height: Double
    ) -> NSRect {
        let primaryH = primaryScreenHeight()
        let appKitY = primaryH > 0 ? primaryH - (y + height) : y
        return NSRect(x: x, y: appKitY, width: width, height: height)
    }

    private static func fromAppKitFrame(_ frame: NSRect) -> (x: Double, y: Double, width: Double, height: Double) {
        let primaryH = primaryScreenHeight()
        let cgY = primaryH > 0 ? primaryH - (Double(frame.origin.y) + Double(frame.size.height)) : Double(frame.origin.y)
        return (Double(frame.origin.x), cgY, Double(frame.size.width), Double(frame.size.height))
    }

    private static func nsLevel(_ level: OverlayWindowLevel) -> NSWindow.Level {
        switch level {
        case .normal:
            return .normal
        case .floating:
            return .floating
        case .fullscreen:
            return .screenSaver
        }
    }

    private static func fromNSLevel(_ level: NSWindow.Level) -> OverlayWindowLevel {
        if level == .screenSaver {
            return .fullscreen
        }
        if level == .floating {
            return .floating
        }
        return .normal
    }
}
