import AppKit
import Foundation

/// Minimal, searchable side drawer for the Overlay Unified Craft Bridge.
/// Preserves click-through behavior when hidden (`isDrawerVisible == false`).
@MainActor
final class CraftDrawerView: NSView, NSSearchFieldDelegate, NSTableViewDataSource, NSTableViewDelegate {
    private static let drawerWidth: CGFloat = 280
    private static let rowHeight: CGFloat = 42

    var onCraftIntent: ((CraftIntentPayload) -> Void)?

    var isDrawerVisible: Bool = false {
        didSet {
            isHidden = !isDrawerVisible
            needsLayout = true
            needsDisplay = true
        }
    }

    var craftBridgeEnabled: Bool = false {
        didSet {
            updateGateBadge()
        }
    }

    var items: [CraftDrawerItem] = [] {
        didSet {
            applyFilter()
        }
    }

    private var filteredItems: [CraftDrawerItem] = []
    private var selectedItem: CraftDrawerItem? {
        let row = tableView.selectedRow
        guard row >= 0, row < filteredItems.count else { return nil }
        return filteredItems[row]
    }

    private let titleLabel = NSTextField(labelWithString: "Craft Bridge")
    private let gateBadge = NSTextField(labelWithString: "CRAFT_BRIDGE: OFF")
    private let searchField = NSSearchField()
    private let scrollView = NSScrollView()
    private let tableView = NSTableView()
    private let detailTitleLabel = NSTextField(labelWithString: "Select an item")
    private let ingredientsLabel = NSTextField(wrappingLabelWithString: "")
    private let takeButton = NSButton(title: "拿取", target: nil, action: nil)
    private let craftButton = NSButton(title: "一键合成", target: nil, action: nil)

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.backgroundColor = NSColor(calibratedWhite: 0.08, alpha: 0.88).cgColor
        layer?.cornerRadius = 10
        layer?.borderWidth = 1
        layer?.borderColor = NSColor(calibratedRed: 0.25, green: 0.75, blue: 0.98, alpha: 0.45).cgColor

        setupSubviews()
        isHidden = true
        updateGateBadge()
        updateDetailBar()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is unavailable")
    }

    override var isOpaque: Bool { false }

    override func hitTest(_ point: NSPoint) -> NSView? {
        guard isDrawerVisible, !isHidden else { return nil }
        return super.hitTest(point)
    }

    private func setupSubviews() {
        titleLabel.font = NSFont.systemFont(ofSize: 12, weight: .semibold)
        titleLabel.textColor = .white
        addSubview(titleLabel)

        gateBadge.font = NSFont.monospacedSystemFont(ofSize: 10, weight: .bold)
        gateBadge.wantsLayer = true
        gateBadge.layer?.cornerRadius = 4
        gateBadge.alignment = .center
        addSubview(gateBadge)

        searchField.placeholderString = "Search name or ID..."
        searchField.delegate = self
        addSubview(searchField)

        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("CraftItemColumn"))
        column.title = "Items"
        column.width = Self.drawerWidth - 24
        tableView.addTableColumn(column)
        tableView.headerView = nil
        tableView.backgroundColor = .clear
        tableView.rowHeight = Self.rowHeight
        tableView.dataSource = self
        tableView.delegate = self

        scrollView.documentView = tableView
        scrollView.hasVerticalScroller = true
        scrollView.drawsBackground = false
        addSubview(scrollView)

        detailTitleLabel.font = NSFont.systemFont(ofSize: 11, weight: .semibold)
        detailTitleLabel.textColor = .white
        detailTitleLabel.lineBreakMode = .byTruncatingTail
        addSubview(detailTitleLabel)

        ingredientsLabel.font = NSFont.monospacedSystemFont(ofSize: 10, weight: .regular)
        ingredientsLabel.textColor = NSColor(calibratedWhite: 0.85, alpha: 1.0)
        ingredientsLabel.maximumNumberOfLines = 4
        addSubview(ingredientsLabel)

        takeButton.bezelStyle = .rounded
        takeButton.target = self
        takeButton.action = #selector(handleTakeClicked)
        addSubview(takeButton)

        craftButton.bezelStyle = .rounded
        craftButton.target = self
        craftButton.action = #selector(handleCraftClicked)
        addSubview(craftButton)
    }

    override func layout() {
        super.layout()
        let pad: CGFloat = 10
        let w = bounds.width
        let h = bounds.height
        let innerW = max(0, w - pad * 2)

        // Header
        titleLabel.frame = NSRect(x: pad, y: h - 28, width: max(0, innerW - 126), height: 18)
        gateBadge.frame = NSRect(x: w - pad - 122, y: h - 28, width: 122, height: 18)

        // Search
        searchField.frame = NSRect(x: pad, y: h - 56, width: innerW, height: 24)

        // Detail bar at bottom
        let detailHeight: CGFloat = 112
        let buttonH: CGFloat = 24
        let btnW = max(0, (innerW - 8) / 2)
        takeButton.frame = NSRect(x: pad, y: pad, width: btnW, height: buttonH)
        craftButton.frame = NSRect(x: pad + btnW + 8, y: pad, width: btnW, height: buttonH)
        ingredientsLabel.frame = NSRect(x: pad, y: pad + buttonH + 6, width: innerW, height: 52)
        detailTitleLabel.frame = NSRect(x: pad, y: pad + buttonH + 60, width: innerW, height: 18)

        // Scrollable item list
        let listTop = h - 64
        let listBottom = detailHeight + 4
        scrollView.frame = NSRect(x: pad, y: listBottom, width: innerW, height: max(0, listTop - listBottom))
        if let col = tableView.tableColumns.first {
            col.width = max(0, innerW - 4)
        }
    }

    private func updateGateBadge() {
        if craftBridgeEnabled {
            gateBadge.stringValue = "CRAFT_BRIDGE: ON"
            gateBadge.textColor = NSColor(calibratedRed: 0.70, green: 1.0, blue: 0.78, alpha: 1.0)
            gateBadge.layer?.backgroundColor = NSColor(calibratedRed: 0.12, green: 0.42, blue: 0.22, alpha: 0.9).cgColor
        } else {
            gateBadge.stringValue = "CRAFT_BRIDGE: OFF"
            gateBadge.textColor = NSColor(calibratedRed: 1.0, green: 0.85, blue: 0.65, alpha: 1.0)
            gateBadge.layer?.backgroundColor = NSColor(calibratedRed: 0.45, green: 0.24, blue: 0.10, alpha: 0.9).cgColor
        }
    }

    private func applyFilter() {
        let query = searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if query.isEmpty {
            filteredItems = items
        } else {
            filteredItems = items.filter {
                $0.name.lowercased().contains(query) || $0.id.lowercased().contains(query)
            }
        }
        tableView.reloadData()
        updateDetailBar()
    }

    private func updateDetailBar() {
        guard let item = selectedItem else {
            detailTitleLabel.stringValue = "Select an item"
            ingredientsLabel.stringValue = ""
            takeButton.isEnabled = false
            craftButton.isEnabled = false
            return
        }
        detailTitleLabel.stringValue = "\(item.name) (\(item.id))"
        if item.ingredients.isEmpty {
            ingredientsLabel.stringValue = "No recipe ingredients"
        } else {
            ingredientsLabel.stringValue = item.ingredients
                .map { "• \($0.displayName) x\($0.count)" }
                .joined(separator: "\n")
        }
        takeButton.isEnabled = true
        craftButton.isEnabled = true
    }

    @objc private func handleTakeClicked() {
        emitIntent(action: "take")
    }

    @objc private func handleCraftClicked() {
        emitIntent(action: "craft")
    }

    private func emitIntent(action: String) {
        guard let item = selectedItem else { return }
        let payload = CraftIntentPayload(
            action: action,
            itemID: item.id,
            count: 1,
            source: "craft_drawer"
        )
        onCraftIntent?(payload)
    }

    func controlTextDidChange(_ obj: Notification) {
        applyFilter()
    }

    // MARK: - NSTableViewDataSource

    func numberOfRows(in tableView: NSTableView) -> Int {
        filteredItems.count
    }

    // MARK: - NSTableViewDelegate

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard row >= 0, row < filteredItems.count else { return nil }
        let item = filteredItems[row]
        let cellID = NSUserInterfaceItemIdentifier("CraftItemCell")
        let cell = (tableView.makeView(withIdentifier: cellID, owner: self) as? CraftDrawerItemCellView)
            ?? CraftDrawerItemCellView(identifier: cellID)
        cell.configure(with: item)
        return cell
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
        updateDetailBar()
    }
}

@MainActor
private final class CraftDrawerItemCellView: NSTableCellView {
    private let iconView = NSImageView()
    private let monogramLabel = NSTextField(labelWithString: "?")
    private let nameLabel = NSTextField(labelWithString: "")
    private let idLabel = NSTextField(labelWithString: "")

    init(identifier: NSUserInterfaceItemIdentifier) {
        super.init(frame: NSRect(x: 0, y: 0, width: 256, height: 42))
        self.identifier = identifier

        iconView.imageScaling = .scaleProportionallyUpOrDown
        addSubview(iconView)

        monogramLabel.font = NSFont.systemFont(ofSize: 13, weight: .bold)
        monogramLabel.textColor = .white
        monogramLabel.alignment = .center
        monogramLabel.wantsLayer = true
        monogramLabel.layer?.backgroundColor = NSColor(calibratedRed: 0.22, green: 0.45, blue: 0.68, alpha: 0.9).cgColor
        monogramLabel.layer?.cornerRadius = 5
        addSubview(monogramLabel)

        nameLabel.font = NSFont.systemFont(ofSize: 11, weight: .medium)
        nameLabel.textColor = .white
        nameLabel.lineBreakMode = .byTruncatingTail
        addSubview(nameLabel)

        idLabel.font = NSFont.monospacedSystemFont(ofSize: 9, weight: .regular)
        idLabel.textColor = NSColor(calibratedWhite: 0.72, alpha: 1.0)
        idLabel.lineBreakMode = .byTruncatingTail
        addSubview(idLabel)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is unavailable")
    }

    override func layout() {
        super.layout()
        let iconFrame = NSRect(x: 4, y: 7, width: 28, height: 28)
        iconView.frame = iconFrame
        monogramLabel.frame = iconFrame
        nameLabel.frame = NSRect(x: 38, y: 20, width: max(0, bounds.width - 42), height: 16)
        idLabel.frame = NSRect(x: 38, y: 5, width: max(0, bounds.width - 42), height: 14)
    }

    func configure(with item: CraftDrawerItem) {
        nameLabel.stringValue = item.name
        idLabel.stringValue = item.id

        if let path = item.iconPNGPath,
           !path.isEmpty,
           !path.contains(".."),
           let image = NSImage(contentsOfFile: path) {
            iconView.image = image
            iconView.isHidden = false
            monogramLabel.isHidden = true
        } else {
            iconView.image = nil
            iconView.isHidden = true
            monogramLabel.isHidden = false
            monogramLabel.stringValue = String(item.name.prefix(1)).uppercased()
        }
    }
}
