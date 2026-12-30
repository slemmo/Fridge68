import CFridge
import Foundation

/// The Macs the engine can emulate. The ROM file decides which one runs.
enum MacModel: UInt32, Codable, CaseIterable, Identifiable {
    case plus = 1
    case se30 = 2
    case iici = 3

    var id: UInt32 { rawValue }
    var name: String {
        switch self {
        case .plus: "Macintosh Plus"
        case .se30: "Macintosh SE/30"
        case .iici: "Macintosh IIci"
        }
    }
    var processor: String {
        switch self {
        case .plus: "68000 at 7.83 MHz"
        case .se30: "68030 at 15.67 MHz, with 68882"
        case .iici: "68030 at 25 MHz, with 68882"
        }
    }
    /// The size of its screen in pixels.
    var screen: (width: Int, height: Int) { self == .iici ? (640, 480) : (512, 342) }
    var display: String {
        self == .iici
            ? "13-inch colour monitor, 640 by 480 pixels, up to 256 colours"
            : "Built-in black and white screen, 512 by 342 pixels"
    }
    /// Takes 1.44 MB floppies.
    var superDrive: Bool { self != .plus }
    var romKB: Int {
        switch self {
        case .plus: 128
        case .se30: 256
        case .iici: 512
        }
    }
    var ramSizes: [Int] {
        var count = 0
        let sizes = fridge_ram_sizes(rawValue, &count)
        return UnsafeBufferPointer(start: sizes, count: count).map { Int($0) }
    }
    /// The most that System 6 can use.
    var usualRAM: Int { self == .plus ? 4096 : 8192 }
}

/// What a ROM file turned out to be.
struct ROMCheck: Equatable {
    var path: String
    var model: MacModel?
    var message: String
}

/// Remembers which ROM file belongs to which Mac.
enum ROMFiles {
    private static let key = "ROM files"

    static func remember(_ rom: ROMCheck) {
        guard let model = rom.model else { return }
        var known = UserDefaults.standard.dictionary(forKey: key) as? [String: String] ?? [:]
        known["\(model.rawValue)"] = rom.path
        UserDefaults.standard.set(known, forKey: key)
    }
    /// The ROM last used for a Mac, or one that lies in the same folder as
    /// another known ROM. Reads files, so call it in the background.
    static func find(_ model: MacModel, near path: String) -> ROMCheck? {
        let known = UserDefaults.standard.dictionary(forKey: key) as? [String: String] ?? [:]
        if let path = known["\(model.rawValue)"] {
            let rom = Emulator.checkROM(path)
            if rom.model == model { return rom }
        }
        let folders = Set(([path] + known.values).filter { !$0.isEmpty }.map { ($0 as NSString).deletingLastPathComponent })
        for folder in folders.sorted() {
            let files = (try? FileManager.default.contentsOfDirectory(
                at: URL(fileURLWithPath: folder), includingPropertiesForKeys: [.fileSizeKey])) ?? []
            for file in files.sorted(by: { $0.path < $1.path })
            where (try? file.resourceValues(forKeys: [.fileSizeKey]))?.fileSize == model.romKB * 1024 {
                let rom = Emulator.checkROM(file.path)
                if rom.model == model { return rom }
            }
        }
        return nil
    }
}
