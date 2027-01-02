import Foundation

struct HardDisk: Codable, Equatable, Identifiable {
    var scsiID: Int
    var path: String
    var readOnly = false
    /// The path is a folder, not a disk image. Missing in older files.
    var folder: Bool?
    var id: Int { scsiID }
}

struct Floppy: Codable, Equatable {
    var path = ""
    var readOnly = false
}

enum MachineSpeed: Int, Codable {
    case exact = 0
    case unlimited = 1
    case accelerated = 2
}

/// What is connected to the video input.
enum VideoSource: String, Codable, CaseIterable, Identifiable {
    case none
    case camera
    case movie
    case test

    var id: String { rawValue }
    var name: String {
        switch self {
        case .none: "Nothing"
        case .camera: "Camera"
        case .movie: "Movie file"
        case .test: "Test picture"
        }
    }
}

enum Scaling: String, Codable, CaseIterable {
    case whole
    case fit
}

/// Everything about one emulated Mac. Saved as JSON.
struct Configuration: Codable, Equatable {
    /// Names the file with the Mac's parameter RAM.
    var id = UUID()
    var name = "Macintosh Plus"
    /// Follows the ROM. Missing in files from before there was a choice.
    var model: MacModel?
    var rom = ""
    var ramKB = 4096
    var floppyDrives = 1
    var floppies = [Floppy(), Floppy()]
    var hardDisks: [HardDisk] = []
    /// Missing in files from before there was a CD-ROM drive.
    var cdDrive: Bool?
    var cd: String?
    /// Missing in files from before there was Ethernet.
    var network: Bool?
    /// Missing in files from before there was a choice.
    var monitor: MacMonitor?
    /// A floating-point unit. Missing in files from before there was a choice.
    var fpu: Bool?
    /// Let the memory test at power-on take all of its time. Missing in older files.
    var fullTest: Bool?
    /// Missing in files from before there was video input.
    var video: VideoSource?
    /// Connect this computer's microphone to the sound input.
    var microphone: Bool?
    var movie: String?
    /// The camera's identifier. Nil is the one macOS prefers.
    var camera: String?
    var speed = MachineSpeed.exact
    var scaling = Scaling.whole
    var volume = 0.7
    var mouseSpeed = 1.0
    /// Hold on to the mouse after a click. Missing in older files.
    var captureMouse: Bool?
    /// Leave this computer's clipboard alone. Missing in older files.
    var ownClipboard: Bool?

    var mac: MacModel { model ?? .plus }
    /// Text copied in the Mac goes to the clipboard of this computer.
    var sharesClipboard: Bool { !(ownClipboard ?? false) }
    /// The Mac's pointer goes where the host's is, and the mouse stays free.
    var freeMouse: Bool { !(captureMouse ?? false) }

    /// Change to another Mac, keeping what fits it.
    mutating func become(_ new: MacModel) {
        if model != new {
            if MacModel.allCases.contains(where: { $0.name == name }) { name = new.name }
            if mac != new { ramKB = new.usualRAM }
            model = new
        }
        if !new.ramSizes.contains(ramKB) { ramKB = new.usualRAM }
        floppyDrives = min(floppyDrives, new.maxFloppyDrives)
    }

    /// Unless the user has chosen, only the Quadras have one.
    var hasCD: Bool { cdDrive ?? mac.needsSystem7 }
    /// Unless the user has chosen, a Mac with an Ethernet port is connected.
    var hasNetwork: Bool { mac.ethernet && network ?? true }
    var usesMicrophone: Bool { mac.soundInput && microphone ?? false }
    var videoSource: VideoSource { mac.videoInput ? video ?? .none : .none }
    /// Only for the Macs with a choice.
    var hasFPU: Bool { mac.optionalFPU ? fpu ?? (mac == .iisi) : true }
    var processor: String { mac.optionalFPU ? mac.processor(fpu: hasFPU) : mac.processor }
    /// The monitor on the Macs with a choice.
    var connected: MacMonitor {
        if let monitor, mac.monitors.contains(monitor) { return monitor }
        return mac.monitors.first ?? .rgb13
    }
    /// In words.
    var display: String {
        mac.colour ? connected.name(on: mac) : "Built-in black and white, 512 × 342"
    }
    /// Apple's CD-ROM drives use 3. Another one if a hard disk has it.
    var cdSCSIID: Int? {
        guard hasCD else { return nil }
        return [3, 6, 5, 4, 2, 1, 0].first { id in !hardDisks.contains { $0.scsiID == id } }
    }
    /// A SCSI ID for a new hard disk. 7 is the Mac itself.
    var freeSCSIID: Int? {
        guard hardDisks.count < (hasCD ? 6 : 7) else { return nil }
        return [0, 1, 2, 4, 5, 6, 3].first { id in !hardDisks.contains { $0.scsiID == id } }
    }
}

/// Configurations on disk, in Application Support/Fridge68.
enum ConfigurationStore {
    static let folder: URL = {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        let folder = base.appendingPathComponent("Fridge68", isDirectory: true)
        for name in ["Configurations", "Parameter RAM"] {
            try? FileManager.default.createDirectory(
                at: folder.appendingPathComponent(name, isDirectory: true), withIntermediateDirectories: true)
        }
        return folder
    }()
    private static let lastUsed = folder.appendingPathComponent("Last used.json")

    static func file(_ name: String) -> URL {
        // A slash or colon cannot be part of a file name.
        let safe = name.map { "/:".contains($0) ? "-" : $0 }
        return folder.appendingPathComponent("Configurations").appendingPathComponent(String(safe) + ".json")
    }
    static func parameterRAM(_ configuration: Configuration) -> URL {
        // Each model keeps different things there.
        let model = configuration.mac == .plus ? "" : "-\(configuration.mac)"
        return folder.appendingPathComponent("Parameter RAM")
            .appendingPathComponent(configuration.id.uuidString + model)
    }

    static func names() -> [String] {
        let files = try? FileManager.default.contentsOfDirectory(
            at: folder.appendingPathComponent("Configurations"), includingPropertiesForKeys: nil)
        return (files ?? []).filter { $0.pathExtension == "json" }
            .map { $0.deletingPathExtension().lastPathComponent }
            .sorted { $0.localizedStandardCompare($1) == .orderedAscending }
    }
    static func load(_ name: String) throws -> Configuration {
        var c = try read(file(name))
        c.name = name
        return c
    }
    static func save(_ configuration: Configuration) throws {
        try write(configuration, to: file(configuration.name))
    }
    static func delete(_ name: String) throws {
        try FileManager.default.trashItem(at: file(name), resultingItemURL: nil)
    }

    static func loadLastUsed() -> Configuration {
        (try? read(lastUsed)) ?? Configuration()
    }
    static func saveLastUsed(_ configuration: Configuration) {
        try? write(configuration, to: lastUsed)
    }

    static func read(_ url: URL) throws -> Configuration {
        var c = try JSONDecoder().decode(Configuration.self, from: Data(contentsOf: url))
        while c.floppies.count < 2 { c.floppies.append(Floppy()) }
        return c
    }
    private static func write(_ configuration: Configuration, to url: URL) throws {
        try data(configuration).write(to: url, options: .atomic)
    }
    static func data(_ configuration: Configuration) throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return try encoder.encode(configuration)
    }
}
