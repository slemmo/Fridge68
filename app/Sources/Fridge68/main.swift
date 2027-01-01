import AppKit
import Combine
import SwiftUI
import UniformTypeIdentifiers

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, NSMenuItemValidation, NSMenuDelegate {
    private let emulator = Emulator()
    private let capture = CaptureState()
    private var settings: NSWindow!
    private var mac: NSWindow!
    private var screen: ScreenView!
    /// The model that the Mac's window was last sized for.
    private var fitted = (width: 0, height: 0)
    /// The Mac was switched off in full screen.
    private var hidesAfterFullScreen = false
    private var watching: Set<AnyCancellable> = []
    private let stateMenu = NSMenu(title: "Go On from a Saved State")

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.mainMenu = makeMenu()
        makeWindows()
        // Messages from the running Mac appear on top of its window.
        emulator.$error.receive(on: RunLoop.main).sink { [weak self] message in
            guard let self, let message, self.mac.isVisible, !self.settings.isVisible else { return }
            self.screen.release()
            let alert = NSAlert()
            alert.messageText = message
            alert.beginSheetModal(for: self.mac) { _ in self.emulator.error = nil }
        }.store(in: &watching)
        emulator.$configuration.debounce(for: .seconds(1), scheduler: RunLoop.main)
            .sink { ConfigurationStore.saveLastUsed($0) }.store(in: &watching)
        emulator.switchedOff = { [weak self] in
            guard let self else { return }
            self.screen.release()
            self.hideMac()
            self.showSettings(nil)
        }
        settings.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    private func makeWindows() {
        settings = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 820, height: 560),
            styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        settings.title = "Fridge68 Settings"
        settings.isReleasedWhenClosed = false
        settings.contentView = NSHostingView(
            rootView: SettingsView(
                emulator: emulator, start: { [weak self] in self?.start() },
                resume: { [weak self] in self?.showMac() },
                saveState: { [weak self] in self?.saveState(nil) },
                loadState: { [weak self] in self?.load($0) }))
        settings.center()

        screen = ScreenView(emulator: emulator)
        screen.captureChanged = { [weak self] on in self?.capture.on = on }
        screen.pictureChanged = { [weak self] in self?.fitWindow() }
        screen.openSettings = { [weak self] in self?.showSettings(nil) }
        let bar = NSHostingView(rootView: StatusBar(emulator: emulator, capture: capture))
        let content = NSView()
        for view in [screen!, bar] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            content.addSubview(view)
            view.leadingAnchor.constraint(equalTo: content.leadingAnchor).isActive = true
            view.trailingAnchor.constraint(equalTo: content.trailingAnchor).isActive = true
        }
        bar.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        NSLayoutConstraint.activate([
            screen.topAnchor.constraint(equalTo: content.topAnchor),
            screen.bottomAnchor.constraint(equalTo: bar.topAnchor),
            bar.bottomAnchor.constraint(equalTo: content.bottomAnchor),
            bar.heightAnchor.constraint(equalToConstant: 26),
        ])
        mac = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1024, height: 684 + 26),
            styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        mac.title = "Fridge68"
        mac.isReleasedWhenClosed = false
        mac.collectionBehavior = [.fullScreenPrimary]
        mac.contentMinSize = NSSize(width: 512, height: 342 + 26)
        mac.acceptsMouseMovedEvents = true
        mac.contentView = content
        mac.delegate = self
        mac.center()
    }

    private func start() {
        if emulator.session != nil && !confirm("Restart the Mac?", button: "Restart") { return }
        emulator.start()
        guard emulator.running != nil else { return }
        showMac()
    }
    /// Gives a picture of a new size a window of twice that, or less on a small
    /// screen. Also when the Mac changes the resolution of its monitor.
    private func fitWindow() {
        let (w, h) = screen.picture
        guard fitted.width != w || fitted.height != h else { return }
        fitted = (w, h)
        guard !mac.styleMask.contains(.fullScreen) else { return }
        let room = (mac.screen ?? NSScreen.main)?.visibleFrame.size ?? NSSize(width: 1280, height: 800)
        let most = NSSize(width: room.width, height: room.height - 28)
        let fits = 2 * w <= Int(most.width) && 2 * h + 26 <= Int(most.height)
        let old = mac.contentLayoutRect.size
        let new = NSSize(
            width: min(CGFloat(fits ? 2 * w : w), most.width), height: min(CGFloat((fits ? 2 * h : h) + 26), most.height))
        if old != new {
            mac.setContentSize(new)
            mac.center()
        }
    }
    /// Not `close`: an MTKView never draws again after its window was closed.
    private func hideMac() {
        if mac.styleMask.contains(.fullScreen) {
            hidesAfterFullScreen = true
            mac.toggleFullScreen(nil)
        } else {
            mac.orderOut(nil)
        }
    }
    func windowDidExitFullScreen(_ notification: Notification) {
        if hidesAfterFullScreen { mac.orderOut(nil) }
        hidesAfterFullScreen = false
    }
    private func showMac() {
        hidesAfterFullScreen = false
        settings.orderOut(nil)
        mac.title = emulator.running?.name ?? "Fridge68"
        mac.makeKeyAndOrderFront(nil)
        mac.makeFirstResponder(screen)
    }
    /// Asks before pulling the plug on a running Mac.
    private func confirm(_ question: String, button: String) -> Bool {
        guard emulator.session != nil else { return true }
        screen.release()
        let alert = NSAlert()
        alert.messageText = question
        alert.informativeText =
            "This is like switching the Mac off. Choose Shut Down in the Mac's Special menu first, "
            + "or changes that it has not written to disk are lost."
        alert.addButton(withTitle: button)
        alert.addButton(withTitle: "Cancel")
        return alert.runModal() == .alertFirstButtonReturn
    }

    // MARK: Windows

    func windowDidResignKey(_ notification: Notification) { screen.release() }
    func windowShouldClose(_ sender: NSWindow) -> Bool {
        guard emulator.busy == nil, confirm("Switch the Mac off?", button: "Switch Off") else { return false }
        emulator.stop()
        hideMac()
        showSettings(nil)
        return false
    }
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        if !hasVisibleWindows { emulator.session == nil ? showSettings(nil) : showMac() }
        return true
    }
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard emulator.busy == nil, confirm("Quit Fridge68?", button: "Quit") else { return .terminateCancel }
        ConfigurationStore.saveLastUsed(emulator.configuration)
        emulator.stop()
        return .terminateNow
    }

    // MARK: Menus

    @objc func showSettings(_ sender: Any?) {
        screen.release()
        settings.makeKeyAndOrderFront(nil)
    }
    @objc func resetMac(_ sender: Any?) { if confirm("Reset the Mac?", button: "Reset") { emulator.reset() } }
    @objc func pauseMac(_ sender: Any?) { emulator.togglePause() }
    @objc func interruptMac(_ sender: Any?) { emulator.interrupt() }
    @objc func setSpeed(_ sender: NSMenuItem) {
        if let speed = MachineSpeed(rawValue: sender.tag) { emulator.configuration.speed = speed }
    }
    @objc func insertDisk(_ sender: NSMenuItem) {
        screen.release()
        if let url = Panels.open() { emulator.insert(url, drive: sender.tag) }
    }
    @objc func ejectDisk(_ sender: NSMenuItem) { emulator.eject(sender.tag) }
    @objc func insertCD(_ sender: Any?) {
        if let url = Panels.open() { emulator.insertCD(url) }
    }
    @objc func ejectCD(_ sender: Any?) { emulator.ejectCD() }
    @objc func typeClipboard(_ sender: Any?) { emulator.typeClipboard() }
    @objc func copyScreen(_ sender: Any?) {
        guard let image = screen.snapshot()?.representation(using: .png, properties: [:]) else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setData(image, forType: .png)
    }
    @objc func saveScreen(_ sender: Any?) {
        // The picture of now, not of when the panel is closed.
        guard let image = screen.snapshot()?.representation(using: .png, properties: [:]) else { return }
        screen.release()
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "\(emulator.running?.name ?? "Mac") screen.png"
        panel.allowedContentTypes = [.png]
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do { try image.write(to: url) } catch { emulator.error = error.localizedDescription }
    }
    @objc func saveState(_ sender: Any?) {
        emulator.saveState(picture: screen.snapshot()?.representation(using: .png, properties: [:]))
    }
    @objc func loadLastState(_ sender: Any?) {
        emulator.listStates()
        if let s = emulator.states.first { load(s) }
    }
    @objc func loadState(_ sender: NSMenuItem) {
        if let s = sender.representedObject as? SavedState { load(s) }
    }
    private func load(_ state: SavedState) {
        screen.release()
        emulator.load(state) { [weak self] changed in
            self?.agree(to: state, changed) ?? (false, false)
        } done: { [weak self] running in
            guard let self else { return }
            if running {
                self.showMac()
            } else {
                self.hideMac()
                self.showSettings(nil)
            }
        }
    }
    /// Asks before something is lost by going back to a state.
    private func agree(to state: SavedState, _ changed: [String]) -> (go: Bool, keep: Bool) {
        let running = emulator.session != nil
        if !running && changed.isEmpty { return (true, false) }
        let alert = NSAlert()
        alert.messageText = "Go back to “\(state.name)”?"
        var text: [String] = []
        if running { text.append("The Mac that is running is switched off. Save its state first if you want to come back to it.") }
        if !changed.isEmpty {
            text.append("These disks have changed since then, and go back too: \(changed.joined(separator: ", ")).")
            alert.showsSuppressionButton = true
            alert.suppressionButton?.title = "Keep a copy of the disks as they are now"
            alert.suppressionButton?.state = .on
        }
        alert.informativeText = text.joined(separator: "\n\n")
        alert.addButton(withTitle: "Go Back")
        alert.addButton(withTitle: "Cancel")
        let go = alert.runModal() == .alertFirstButtonReturn
        return (go, alert.suppressionButton?.state == .on)
    }
    /// Fills the menu of saved states when it opens.
    func menuNeedsUpdate(_ menu: NSMenu) {
        guard menu === stateMenu else { return }
        emulator.listStates()
        menu.items = emulator.states.prefix(20).map { s in
            let i = NSMenuItem(title: s.name, action: #selector(loadState), keyEquivalent: "")
            i.target = self
            i.representedObject = s
            return i
        }
        if menu.items.isEmpty { menu.addItem(NSMenuItem(title: "No saved states", action: nil, keyEquivalent: "")) }
    }
    @objc func setSize(_ sender: NSMenuItem) {
        guard !mac.styleMask.contains(.fullScreen) else { return }
        let (w, h) = screen.picture
        mac.setContentSize(NSSize(width: w * sender.tag, height: h * sender.tag + 26))
    }

    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        let on = emulator.session != nil
        switch item.action {
        case #selector(resetMac), #selector(interruptMac), #selector(copyScreen), #selector(saveScreen), #selector(typeClipboard): return on
        case #selector(saveState(_:)): return on && emulator.busy == nil
        case #selector(loadLastState), #selector(loadState): return emulator.busy == nil
        case #selector(pauseMac):
            item.title = emulator.paused ? "Resume" : "Pause"
            return on
        case #selector(setSpeed):
            item.state = emulator.configuration.speed.rawValue == item.tag ? .on : .off
            return true
        case #selector(insertDisk): return on && item.tag < (emulator.running?.floppyDrives ?? 0)
        case #selector(ejectDisk): return on && emulator.disks[item.tag] != nil
        case #selector(insertCD): return emulator.running?.hasCD == true
        case #selector(ejectCD): return emulator.cd != nil
        case #selector(setSize): return mac.isVisible
        default: return true
        }
    }

    private func makeMenu() -> NSMenu {
        let main = NSMenu()
        func menu(_ title: String, _ items: [NSMenuItem]) -> NSMenu {
            let m = NSMenu(title: title)
            m.items = items
            let holder = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            holder.submenu = m
            main.addItem(holder)
            return m
        }
        func own(_ title: String, _ action: Selector, _ key: String = "", tag: Int = 0) -> NSMenuItem {
            let i = NSMenuItem(title: title, action: action, keyEquivalent: key)
            i.target = self
            // Command alone belongs to the emulated Mac.
            i.keyEquivalentModifierMask = [.control, .command]
            i.tag = tag
            return i
        }
        func standard(_ title: String, _ action: Selector, _ key: String = "") -> NSMenuItem {
            NSMenuItem(title: title, action: action, keyEquivalent: key)
        }
        let settings = own("Settings…", #selector(showSettings), ",")
        settings.keyEquivalentModifierMask = [.command]
        _ = menu("Fridge68", [
            standard("About Fridge68", #selector(NSApplication.orderFrontStandardAboutPanel(_:))),
            .separator(),
            settings,
            .separator(),
            standard("Hide Fridge68", #selector(NSApplication.hide(_:)), "h"),
            standard("Quit Fridge68", #selector(NSApplication.terminate(_:)), "q"),
        ])
        _ = menu("Edit", [
            standard("Cut", #selector(NSText.cut(_:)), "x"),
            standard("Copy", #selector(NSText.copy(_:)), "c"),
            standard("Paste", #selector(NSText.paste(_:)), "v"),
            standard("Select All", #selector(NSText.selectAll(_:)), "a"),
            .separator(),
            own("Type the Clipboard in the Mac", #selector(typeClipboard), "v"),
        ])
        let states = NSMenuItem(title: stateMenu.title, action: nil, keyEquivalent: "")
        stateMenu.delegate = self
        states.submenu = stateMenu
        _ = menu("Machine", [
            own("Pause", #selector(pauseMac), "p"),
            .separator(),
            own("Exact Speed", #selector(setSpeed), "e", tag: MachineSpeed.exact.rawValue),
            own("Accelerated Processor", #selector(setSpeed), "t", tag: MachineSpeed.accelerated.rawValue),
            own("Unlimited Speed", #selector(setSpeed), "u", tag: MachineSpeed.unlimited.rawValue),
            .separator(),
            own("Save State", #selector(saveState(_:)), "k"),
            own("Go Back to the Last State", #selector(loadLastState), "l"),
            states,
            .separator(),
            own("Reset…", #selector(resetMac), "r"),
            own("Programmer's Interrupt", #selector(interruptMac)),
            .separator(),
            own("Insert Disk in Internal Drive…", #selector(insertDisk), "o"),
            own("Insert Disk in External Drive…", #selector(insertDisk), tag: 1),
            own("Force Eject Internal Drive", #selector(ejectDisk)),
            own("Force Eject External Drive", #selector(ejectDisk), tag: 1),
            .separator(),
            own("Insert CD…", #selector(insertCD)),
            own("Force Eject CD", #selector(ejectCD)),
        ])
        let fullScreen = standard("Enter Full Screen", #selector(NSWindow.toggleFullScreen(_:)), "f")
        fullScreen.keyEquivalentModifierMask = [.control, .command]
        _ = menu("View", [
            own("Actual Size", #selector(setSize), "1", tag: 1),
            own("Double Size", #selector(setSize), "2", tag: 2),
            own("Triple Size", #selector(setSize), "3", tag: 3),
            .separator(),
            fullScreen,
            .separator(),
            own("Copy Picture of the Screen", #selector(copyScreen), "c"),
            own("Save Picture of the Screen…", #selector(saveScreen), "s"),
        ])
        NSApp.windowsMenu = menu("Window", [
            standard("Minimize", #selector(NSWindow.performMiniaturize(_:)), "m"),
            standard("Close", #selector(NSWindow.performClose(_:)), "w"),
        ])
        return main
    }
}

let app = NSApplication.shared
let delegate = MainActor.assumeIsolated { AppDelegate() }
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
