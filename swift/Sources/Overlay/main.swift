import AppKit
import Foundation

// MARK: - CLI Configuration

struct OverlayConfig {
    var x: Double = 180
    var y: Double = 180
    var width: Double = 460
    var height: Double = 240
    var passthrough: Bool = true
    var selfTest: Bool = false
    var durationSeconds: Double?

    static func parse(args: [String]) throws -> OverlayConfig {
        var config = OverlayConfig()
        var i = 1
        while i < args.count {
            let arg = args[i]
            switch arg {
            case "--x":
                i += 1
                config.x = try parseDouble(args, index: i, flag: "--x")
            case "--y":
                i += 1
                config.y = try parseDouble(args, index: i, flag: "--y")
            case "--width":
                i += 1
                config.width = try parseDouble(args, index: i, flag: "--width")
            case "--height":
                i += 1
                config.height = try parseDouble(args, index: i, flag: "--height")
            case "--duration":
                i += 1
                config.durationSeconds = try parseDouble(args, index: i, flag: "--duration")
            case "--no-passthrough":
                config.passthrough = false
            case "--self-test":
                config.selfTest = true
            case "--help", "-h":
                printUsage()
                exit(0)
            default:
                throw NSError(
                    domain: "OverlayCLI",
                    code: 1,
                    userInfo: [NSLocalizedDescriptionKey: "Unknown argument: \(arg)"]
                )
            }
            i += 1
        }

        if config.width <= 0 || config.height <= 0 {
            throw NSError(
                domain: "OverlayCLI",
                code: 2,
                userInfo: [NSLocalizedDescriptionKey: "Width and height must be positive"]
            )
        }
        return config
    }

    private static func parseDouble(_ args: [String], index: Int, flag: String) throws -> Double {
        guard index < args.count, let value = Double(args[index]), value.isFinite else {
            throw NSError(
                domain: "OverlayCLI",
                code: 3,
                userInfo: [NSLocalizedDescriptionKey: "Missing or invalid numeric value for \(flag)"]
            )
        }
        return value
    }

    static func printUsage() {
        print(
            """
            Usage: Overlay [options]
              --x <num>            Initial screen X coordinate (default: 180)
              --y <num>            Initial screen Y coordinate (default: 180)
              --width <num>        Initial window width (default: 460)
              --height <num>       Initial window height (default: 240)
              --duration <sec>     Auto-close after N seconds
              --no-passthrough     Disable ignoresMouseEvents (default: enabled)
              --self-test          Run automated Phase 1 checks and exit cleanly
              --help, -h           Show this help message
            """
        )
    }
}

// MARK: - Transparent Overlay View

final class OverlayCanvasView: NSView {
    var statusText: String = "JVM Combiner Overlay (Phase 1)" {
        didSet { needsDisplay = true }
    }

    override var isOpaque: Bool { false }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.clear.setFill()
        dirtyRect.fill()

        let insetRect = bounds.insetBy(dx: 2, dy: 2)
        let path = NSBezierPath(roundedRect: insetRect, xRadius: 12, yRadius: 12)

        // Very light tint so the user can see the overlay bounds while keeping the background transparent.
        NSColor(calibratedRed: 0.10, green: 0.65, blue: 0.95, alpha: 0.08).setFill()
        path.fill()

        NSColor(calibratedRed: 0.20, green: 0.80, blue: 1.00, alpha: 0.85).setStroke()
        path.lineWidth = 2.0
        path.stroke()

        // Status pill in the top-left corner.
        let attrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.monospacedSystemFont(ofSize: 12, weight: .semibold),
            .foregroundColor: NSColor.white,
        ]
        let label = NSAttributedString(string: statusText, attributes: attrs)
        let labelSize = label.size()
        let pillRect = NSRect(
            x: 12,
            y: bounds.height - labelSize.height - 20,
            width: labelSize.width + 16,
            height: labelSize.height + 8
        )
        let pillPath = NSBezierPath(roundedRect: pillRect, xRadius: 6, yRadius: 6)
        NSColor(calibratedWhite: 0.05, alpha: 0.72).setFill()
        pillPath.fill()

        label.draw(at: NSPoint(x: pillRect.minX + 8, y: pillRect.minY + 4))
    }
}

// MARK: - Application Delegate

@MainActor
final class OverlayAppDelegate: NSObject, NSApplicationDelegate {
    private let config: OverlayConfig
    private var window: NSWindow?
    private var canvas: OverlayCanvasView?
    private var signalSources: [DispatchSourceSignal] = []

    init(config: OverlayConfig) {
        self.config = config
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        installSignalHandlers()

        let initialFrame = NSRect(
            x: config.x,
            y: config.y,
            width: config.width,
            height: config.height
        )

        let win = NSWindow(
            contentRect: initialFrame,
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        win.isReleasedWhenClosed = false
        win.isOpaque = false
        win.backgroundColor = .clear
        win.hasShadow = false
        win.level = .floating
        win.ignoresMouseEvents = config.passthrough
        win.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]

        let view = OverlayCanvasView(frame: NSRect(origin: .zero, size: initialFrame.size))
        view.autoresizingMask = [.width, .height]
        win.contentView = view

        win.setFrame(initialFrame, display: true)
        win.orderFrontRegardless()

        self.window = win
        self.canvas = view

        if config.selfTest {
            runSelfTest(window: win, view: view)
            return
        }

        print(
            "[OK] Overlay window active: frame=\(NSStringFromRect(win.frame)) level=\(win.level.rawValue) ignoresMouseEvents=\(win.ignoresMouseEvents)"
        )
        fflush(stdout)

        if let duration = config.durationSeconds {
            DispatchQueue.main.asyncAfter(deadline: .now() + duration) { [weak self] in
                self?.shutdown(reason: "duration elapsed")
            }
        }
    }

    private func runSelfTest(window win: NSWindow, view: OverlayCanvasView) {
        // 1. Transparent NSWindow
        assertCheck(!win.isOpaque, "NSWindow.isOpaque must be false")
        assertCheck(win.backgroundColor == .clear, "NSWindow.backgroundColor must be clear")

        // 2. Floating level
        assertCheck(win.level == .floating, "NSWindow.level must be .floating")

        // 3. Mouse passthrough
        assertCheck(
            win.ignoresMouseEvents == config.passthrough,
            "NSWindow.ignoresMouseEvents must match config (\(config.passthrough))"
        )

        // 4. Initial setFrame
        let expectedInitial = NSRect(
            x: config.x,
            y: config.y,
            width: config.width,
            height: config.height
        )
        assertCheck(
            approxEqual(win.frame, expectedInitial),
            "Initial setFrame mismatch: got \(NSStringFromRect(win.frame)), expected \(NSStringFromRect(expectedInitial))"
        )

        // 5. Dynamic reposition (setFrame) and resize (setContentSize)
        let movedFrame = NSRect(
            x: config.x + 60,
            y: config.y + 40,
            width: config.width,
            height: config.height
        )
        win.setFrame(movedFrame, display: true)
        assertCheck(
            approxEqual(win.frame, movedFrame),
            "Moved setFrame mismatch: got \(NSStringFromRect(win.frame))"
        )

        let resized = NSSize(width: config.width + 120, height: config.height + 80)
        win.setContentSize(resized)
        assertCheck(
            abs(win.frame.width - resized.width) < 1.0 && abs(win.frame.height - resized.height) < 1.0,
            "setContentSize mismatch: got \(NSStringFromSize(win.frame.size))"
        )

        view.statusText = "Self-test OK (\(Int(win.frame.width))x\(Int(win.frame.height)))"
        print("[PASS] Phase 1 Swift Overlay self-test passed all checks")
        fflush(stdout)

        DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { [weak self] in
            self?.shutdown(reason: "self-test complete")
        }
    }

    private func assertCheck(_ condition: Bool, _ message: String) {
        if !condition {
            fputs("[FAIL] \(message)\n", stderr)
            shutdown(reason: "self-test failed", exitCode: 1)
        } else {
            print("[PASS] \(message)")
        }
    }

    private func approxEqual(_ a: NSRect, _ b: NSRect) -> Bool {
        abs(a.origin.x - b.origin.x) < 1.0
            && abs(a.origin.y - b.origin.y) < 1.0
            && abs(a.size.width - b.size.width) < 1.0
            && abs(a.size.height - b.size.height) < 1.0
    }

    private func installSignalHandlers() {
        for sig in [SIGINT, SIGTERM] {
            signal(sig, SIG_IGN)
            let source = DispatchSource.makeSignalSource(signal: sig, queue: .main)
            source.setEventHandler { [weak self] in
                self?.shutdown(reason: "signal \(sig)")
            }
            source.resume()
            signalSources.append(source)
        }
    }

    private func shutdown(reason: String, exitCode: Int32 = 0) {
        window?.orderOut(nil)
        window?.close()
        window = nil
        canvas = nil
        for source in signalSources {
            source.cancel()
        }
        signalSources.removeAll()
        print("[OK] Overlay closed cleanly (\(reason))")
        fflush(stdout)
        if exitCode == 0 {
            NSApp.terminate(nil)
        } else {
            exit(exitCode)
        }
    }
}

// MARK: - Entry Point

do {
    let config = try OverlayConfig.parse(args: CommandLine.arguments)
    MainActor.assumeIsolated {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        let delegate = OverlayAppDelegate(config: config)
        app.delegate = delegate
        app.run()
    }
} catch {
    fputs("error: \(error.localizedDescription)\n", stderr)
    OverlayConfig.printUsage()
    exit(1)
}
