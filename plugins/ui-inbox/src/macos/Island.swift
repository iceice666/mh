// An accessory process for mh. stdin has one "waiting running" line per change.
// The only messages back are explicit requests to open the inbox or the composer.
import AppKit
import Carbon.HIToolbox

private func open(_ action: String) {
    FileHandle.standardOutput.write(Data((action + "\n").utf8))
}

// Ask macOS for one shortcut. It delivers just this event, even in another app.
private func registerCapture() -> EventHotKeyRef? {
    var event = EventTypeSpec(
        eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
    let installed = InstallEventHandler(GetApplicationEventTarget(), { _, _, _ in
        open("capture")
        return noErr
    }, 1, &event, nil, nil)
    guard installed == noErr else { return nil }
    var key: EventHotKeyRef?
    let shortcut = EventHotKeyID(signature: 0x6d684943, id: 1) // mhIC
    let modifiers = UInt32(cmdKey | optionKey | controlKey)
    let status = RegisterEventHotKey(
        UInt32(kVK_Space), modifiers, shortcut, GetApplicationEventTarget(), 0, &key)
    return status == noErr ? key : nil
}

/// One draggable, non-activating panel. The compact row opens to the same commands
/// as the menu. It joins every Space and keeps the app underneath in focus.
private final class Island {
    private let panel: NSPanel
    private let summary = NSButton()
    private let actions = NSStackView()
    private var expanded = false

    init() {
        panel = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 252, height: 40),
                        styleMask: [.borderless, .nonactivatingPanel], backing: .buffered,
                        defer: false)
        panel.isMovableByWindowBackground = true
        panel.hidesOnDeactivate = false
        panel.isFloatingPanel = true
        panel.level = .floating
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        let material = NSVisualEffectView()
        material.material = .hudWindow
        material.state = .active
        material.wantsLayer = true
        material.layer?.cornerRadius = 16
        material.layer?.masksToBounds = true
        panel.contentView = material

        summary.target = self
        summary.action = #selector(toggleDetails)
        summary.isBordered = false
        summary.font = .monospacedDigitSystemFont(ofSize: 13, weight: .medium)
        summary.imagePosition = .imageLeading
        summary.imageHugsTitle = true
        summary.toolTip = "Show or hide actions"
        let button = NSButton(image: NSImage(systemSymbolName: "xmark", accessibilityDescription: "Hide Agent Island")!,
                              target: self, action: #selector(toggle))
        button.isBordered = false
        let top = NSStackView(views: [summary, button])
        top.distribution = .fill
        top.spacing = 4
        top.frame = NSRect(x: 12, y: 6, width: 228, height: 28)
        top.autoresizingMask = [.minYMargin]
        material.addSubview(top)
        actions.addArrangedSubview(NSButton(title: "Needs You", target: self, action: #selector(inbox)))
        actions.addArrangedSubview(NSButton(title: "New Session", target: self, action: #selector(capture)))
        actions.frame = NSRect(x: 12, y: 10, width: 228, height: 28)
        actions.distribution = .fillEqually
        actions.isHidden = true
        material.addSubview(actions)
        if let area = NSScreen.main?.visibleFrame {
            panel.setFrameTopLeftPoint(NSPoint(x: area.maxX - panel.frame.width - 18, y: area.maxY - 18))
        }
    }

    @objc func inbox() { open("inbox") }
    @objc func capture() { open("capture") }

    @objc func toggle() {
        if panel.isVisible {
            panel.orderOut(nil)
        } else {
            panel.orderFrontRegardless()
        }
    }

    @objc func toggleDetails() {
        expanded.toggle()
        let frame = panel.frame
        let height: CGFloat = expanded ? 80 : 40
        let next = NSRect(x: frame.minX, y: frame.maxY - height, width: frame.width, height: height)
        panel.setFrame(panel.constrainFrameRect(next, to: panel.screen), display: true)
        actions.isHidden = !expanded
        updateArrow()
    }

    private func updateArrow() {
        let symbol = expanded ? "chevron.up" : "chevron.down"
        summary.image = NSImage(systemSymbolName: symbol, accessibilityDescription: expanded ? "Collapse" : "Expand")
    }

    func update(waiting: Int, running: Int) {
        summary.title = "  \(running) running  ·  \(waiting) waiting"
        updateArrow()
    }

    var isVisible: Bool { panel.isVisible }
}

private final class Menu: NSObject, NSMenuDelegate {
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    let island = Island()
    let requests = NSMenuItem(title: "Needs You", action: #selector(Island.inbox), keyEquivalent: "")
    let toggle = NSMenuItem(title: "Show Agent Island", action: #selector(Island.toggle), keyEquivalent: "")

    init(hasShortcut: Bool) {
        super.init()
        let menu = NSMenu()
        menu.delegate = self
        requests.target = island
        menu.addItem(requests)
        let label = hasShortcut ? "New Session…    ⌃⌥⌘Space" : "New Session…"
        let capture = NSMenuItem(title: label, action: #selector(Island.capture), keyEquivalent: "")
        capture.target = island
        menu.addItem(capture)
        menu.addItem(.separator())
        toggle.target = island
        menu.addItem(toggle)
        item.menu = menu
        update(waiting: 0, running: 0)
    }

    func menuWillOpen(_ menu: NSMenu) {
        toggle.title = island.isVisible ? "Hide Agent Island" : "Show Agent Island"
    }

    func update(waiting: Int, running: Int) {
        let button = item.button
        button?.title = waiting == 0 ? "mh" : "mh \(waiting)"
        let status = "\(waiting) waiting, \(running) running"
        button?.toolTip = "mh · \(status)"
        button?.setAccessibilityLabel("mh, \(status)")
        requests.title = "Needs You (\(waiting))"
        island.update(waiting: waiting, running: running)
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
private let shortcut = registerCapture()
private let menu = Menu(hasShortcut: shortcut != nil)
DispatchQueue.global(qos: .utility).async {
    while let line = readLine() {
        let parts = line.split(separator: " ")
        guard parts.count == 2, let waiting = Int(parts[0]), let running = Int(parts[1]),
              waiting >= 0, running >= 0 else { continue }
        DispatchQueue.main.async {
            menu.update(waiting: waiting, running: running)
        }
    }
    DispatchQueue.main.async { NSApp.terminate(nil) }
}
app.run()
