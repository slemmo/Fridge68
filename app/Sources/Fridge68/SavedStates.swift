import AppKit
import CFridge
import SwiftUI

/// A Mac that was frozen while it ran: a folder written by the engine.
struct SavedState: Identifiable, Equatable {
    let url: URL
    let date: Date
    var id: String { url.path }
    var name: String { url.lastPathComponent }
    var picture: URL { url.appendingPathComponent("picture.png") }

    private static let folder: URL = {
        let f = ConfigurationStore.folder.appendingPathComponent("Saved States", isDirectory: true)
        try? FileManager.default.createDirectory(at: f, withIntermediateDirectories: true)
        return f
    }()
    /// All of them, the newest first.
    static func all() -> [SavedState] {
        let found = try? FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)
        return (found ?? []).compactMap { url -> SavedState? in
            // The engine gives a folder its name when it is complete.
            guard !["new", "old"].contains(url.pathExtension) else { return nil }
            let mac = url.appendingPathComponent("mac.state").path
            guard let a = try? FileManager.default.attributesOfItem(atPath: mac) else { return nil }
            return SavedState(url: url, date: a[.modificationDate] as? Date ?? .distantPast)
        }.sorted { $0.date > $1.date }
    }
    /// Where a new one for this Mac goes.
    static func place(for name: String) -> URL {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.dateFormat = "yyyy-MM-dd HH.mm.ss"
        return file("\(name) \(f.string(from: Date()))")
    }
    static func file(_ name: String) -> URL {
        let safe = String(name.map { "/:".contains($0) ? "-" : $0 })
        return folder.appendingPathComponent(safe, isDirectory: true)
    }
    func configuration() throws -> Configuration {
        try ConfigurationStore.read(url.appendingPathComponent("settings"))
    }
}

/// The engine's work on saved states. All of it can take a while.
enum StateFiles {
    private static func ask(_ f: (UnsafeMutablePointer<CChar>, Int) -> Bool) throws {
        let (ok, message) = engineText(f)
        if !ok { throw EmulatorError(message) }
    }
    static func save(_ s: Session, to url: URL, settings: Data, picture: Data?) throws {
        try ask { error, size in
            settings.withUnsafeBytes { bytes in
                fridge_save_state(
                    s.handle, url.path, bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count, error, size)
            }
        }
        // Only to look at, so a failure does not matter.
        try? picture?.write(to: url.appendingPathComponent("picture.png"))
    }
    /// The disk images that have changed since then.
    static func changes(_ url: URL) throws -> [String] {
        let (count, text) = engineText { fridge_state_changes(url.path, $0, $1) }
        if count < 0 { throw EmulatorError(text) }
        return text.split(separator: "\n").map { ($0 as NSString).lastPathComponent }
    }
    static func restoreDisks(_ url: URL, keep: Bool) throws {
        try ask { fridge_restore_disks(url.path, keep, $0, $1) }
    }
    static func remove(_ url: URL) throws {
        try ask { fridge_remove_state(url.path, $0, $1) }
    }
}

struct StatesPage: View {
    @ObservedObject var emulator: Emulator
    let save: () -> Void
    let load: (SavedState) -> Void
    @State private var selected: String?
    @State private var name = ""
    @State private var deleting = false

    private var state: SavedState? { emulator.states.first { $0.id == selected } }

    var body: some View {
        VStack(alignment: .leading) {
            List(emulator.states, selection: $selected) { s in
                HStack(spacing: 12) {
                    Group {
                        if let image = NSImage(contentsOf: s.picture) {
                            Image(nsImage: image).resizable().aspectRatio(contentMode: .fit)
                        } else {
                            Color.gray.opacity(0.3)
                        }
                    }
                    .frame(width: 80, height: 60)
                    VStack(alignment: .leading) {
                        Text(s.name)
                        Text(s.date, style: .date).foregroundStyle(.secondary)
                    }
                }
                .tag(s.id)
            }
            .overlay { if emulator.states.isEmpty { Text("No saved states").foregroundStyle(.secondary) } }
            HStack {
                TextField("Name", text: $name).disabled(state == nil)
                Button("Rename") { if let s = state { selected = emulator.rename(s, to: name) ?? selected } }
                    .disabled(state == nil || name == state?.name || name.trimmingCharacters(in: .whitespaces).isEmpty)
                Button("Delete…") { deleting = true }.disabled(state == nil)
                Button("Go On from Here") { if let s = state { load(s) } }.disabled(state == nil)
            }
            .disabled(emulator.busy != nil)
            HStack {
                Button("Save the Running Mac", action: save).disabled(emulator.session == nil || emulator.busy != nil)
                if let busy = emulator.busy {
                    ProgressView().controlSize(.small)
                    Text(busy).foregroundStyle(.secondary)
                }
            }
            Note("A saved state is the whole Mac as it was, with its disks. Folders that you use as hard drives are not copied.")
        }
        .padding(20)
        .onAppear { emulator.listStates() }
        .onChange(of: selected) { _ in name = state?.name ?? "" }
        .confirmationDialog("Delete “\(state?.name ?? "")”?", isPresented: $deleting) {
            Button("Delete", role: .destructive) { if let s = state { emulator.delete(s) } }
        } message: {
            Text("The state and its copies of the disks are deleted at once. The disks themselves stay as they are.")
        }
    }
}
