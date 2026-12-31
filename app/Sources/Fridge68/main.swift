import AppKit
import Combine
import SwiftUI

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, NSMenuItemValidation {
    private let emulator = Emulator()
    private let capture = CaptureState()
    private var settings: NSWindow!
    private var mac: NSWindow!
    private var screen: ScreenView!
    /// The model that the Mac's window was last sized for.
    private var fitted: MacModel?
    private var watching: Set<AnyCancellable> = []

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
            self.mac.close()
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
                resume: { [weak self] in self?.showMac() }))
        settings.center()

        screen = ScreenView(emulator: emulator)
        screen.captureChanged = { [weak self] on in self?.capture.on = on }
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
        guard let now = emulator.running?.mac else { return }
        if now != fitted { fitWindow(now) }
        showMac()
    }
    /// Gives a new Mac a window of twice its size, or less on a small screen.
    private func fitWindow(_ model: MacModel) {
        fitted = model
        let (w, h) = model.screen
        mac.contentMinSize = NSSize(width: w, height: h + 26)
        guard !mac.styleMask.contains(.fullScreen) else { return }
        let room = (mac.screen ?? NSScreen.main)?.visibleFrame.size ?? NSSize(width: 1280, height: 800)
        let fits = 2 * w <= Int(room.width) && 2 * h + 26 + 28 <= Int(room.height)
        let old = mac.contentLayoutRect.size
        let new = NSSize(width: fits ? 2 * w : w, height: (fits ? 2 * h : h) + 26)
        if old != new {
            mac.setContentSize(new)
            mac.center()
        }
    }
    private func showMac() {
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
        guard confirm("Switch the Mac off?", button: "Switch Off") else { return false }
        emulator.stop()
        showSettings(nil)
        return true
    }
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        if !hasVisibleWindows { emulator.session == nil ? showSettings(nil) : showMac() }
        return true
    }
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard confirm("Quit Fridge68?", button: "Quit") else { return .terminateCancel }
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
    @objc func setSize(_ sender: NSMenuItem) {
        guard !mac.styleMask.contains(.fullScreen) else { return }
        let (w, h) = (emulator.running?.mac ?? .plus).screen
        mac.setContentSize(NSSize(width: w * sender.tag, height: h * sender.tag + 26))
    }

    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        let on = emulator.session != nil
        switch item.action {
        case #selector(resetMac), #selector(interruptMac): return on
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
            i.tag = tag
            return i
        }
        func standard(_ title: String, _ action: Selector, _ key: String = "") -> NSMenuItem {
            NSMenuItem(title: title, action: action, keyEquivalent: key)
        }
        _ = menu("Fridge68", [
            standard("About Fridge68", #selector(NSApplication.orderFrontStandardAboutPanel(_:))),
            .separator(),
            own("Settings…", #selector(showSettings), ","),
            .separator(),
            standard("Hide Fridge68", #selector(NSApplication.hide(_:)), "h"),
            standard("Quit Fridge68", #selector(NSApplication.terminate(_:)), "q"),
        ])
        _ = menu("Edit", [
            standard("Cut", #selector(NSText.cut(_:)), "x"),
            standard("Copy", #selector(NSText.copy(_:)), "c"),
            standard("Paste", #selector(NSText.paste(_:)), "v"),
            standard("Select All", #selector(NSText.selectAll(_:)), "a"),
        ])
        _ = menu("Machine", [
            own("Pause", #selector(pauseMac), "p"),
            .separator(),
            own("Exact Speed", #selector(setSpeed), "e", tag: MachineSpeed.exact.rawValue),
            own("Accelerated Processor", #selector(setSpeed), "t", tag: MachineSpeed.accelerated.rawValue),
            own("Unlimited Speed", #selector(setSpeed), "u", tag: MachineSpeed.unlimited.rawValue),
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
        _ = menu("View", [
            own("Actual Size", #selector(setSize), "1", tag: 1),
            own("Double Size", #selector(setSize), "2", tag: 2),
            own("Triple Size", #selector(setSize), "3", tag: 3),
            .separator(),
            standard("Enter Full Screen", #selector(NSWindow.toggleFullScreen(_:)), "f"),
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
