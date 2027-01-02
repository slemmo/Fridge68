import CFridge
import Foundation

/// The Macs the engine can emulate. The ROM file decides which one runs.
enum MacModel: UInt32, Codable, CaseIterable, Identifiable {
    case plus = 1
    case se = 5
    case seFDHD = 6
    case classic = 7
    case ii = 12
    case se30 = 2
    case iisi = 8
    case iici = 3
    case quadra605 = 10
    case quadra700 = 9
    case quadra800 = 4
    case quadra840av = 11
    case powerMac6100 = 13

    var id: UInt32 { rawValue }
    var name: String {
        switch self {
        case .plus: "Macintosh Plus"
        case .se: "Macintosh SE"
        case .seFDHD: "Macintosh SE FDHD"
        case .classic: "Macintosh Classic"
        case .ii: "Macintosh II"
        case .se30: "Macintosh SE/30"
        case .iisi: "Macintosh IIsi"
        case .iici: "Macintosh IIci"
        case .quadra605: "Quadra 605"
        case .quadra700: "Quadra 700"
        case .quadra800: "Quadra 800"
        case .quadra840av: "Quadra 840AV"
        case .powerMac6100: "Power Macintosh 6100/66"
        }
    }
    var processor: String {
        switch self {
        case .plus, .se, .seFDHD, .classic: "68000 at 7.83 MHz"
        case .ii: "68020 at 15.67 MHz, with 68881"
        case .se30: "68030 at 15.67 MHz, with 68882"
        case .iisi: processor(fpu: true)
        case .iici: "68030 at 25 MHz, with 68882"
        case .quadra605: processor(fpu: false)
        case .quadra700: "68040 at 25 MHz"
        case .quadra800: "68040 at 33 MHz"
        case .quadra840av: "68040 at 40 MHz"
        case .powerMac6100: "PowerPC 601 at 66 MHz"
        }
    }
    /// The IIsi's 68882 came on an adapter, and the Quadra 605 takes a full 68040.
    var optionalFPU: Bool { self == .iisi || self == .quadra605 }
    /// The processor of the Macs with that choice.
    func processor(fpu: Bool) -> String {
        if self == .iisi { return "68030 at 20 MHz, " + (fpu ? "with 68882" : "without 68882") }
        return fpu ? "68040 at 25 MHz" : "68LC040 at 25 MHz, without floating point"
    }
    var colour: Bool { self == .ii || self == .iisi || self == .iici || needsSystem7 }
    /// The Quadras and Power Macs: too new for System 6, and with a picture that
    /// changes its size.
    var needsSystem7: Bool {
        switch self {
        case .quadra605, .quadra700, .quadra800, .quadra840av, .powerMac6100: true
        default: false
        }
    }
    /// Has an Ethernet port that we emulate.
    var ethernet: Bool { needsSystem7 && self != .quadra605 }
    /// Takes in video from outside.
    var videoInput: Bool { self == .quadra840av }
    var soundInput: Bool { self == .quadra840av || self == .powerMac6100 }
    /// The built-in video of the IIci and IIsi has one size only, but they have
    /// a slot for our graphics card. The II has slots and no video of its own.
    var monitors: [MacMonitor] {
        // The 6100's built-in video stays dark with the two largest.
        self == .powerMac6100 ? MacMonitor.allCases.filter { $0 != .rgb19 && $0 != .rgb21 }
            : needsSystem7 ? MacMonitor.allCases : self == .ii ? [.card] : colour ? [.rgb13, .card] : []
    }
    /// Takes 1.44 MB floppies.
    var superDrive: Bool { self != .plus && self != .se && self != .ii }
    var maxFloppyDrives: Int { needsSystem7 ? 1 : 2 }
    var romKB: Int {
        switch self {
        case .plus: 128
        case .se, .seFDHD, .ii, .se30: 256
        case .classic, .iisi, .iici: 512
        case .quadra605, .quadra700, .quadra800: 1024
        case .quadra840av: 2048
        case .powerMac6100: 4096
        }
    }
    var ramSizes: [Int] {
        var count = 0
        let sizes = fridge_ram_sizes(rawValue, &count)
        return UnsafeBufferPointer(start: sizes, count: count).map { Int($0) }
    }
    /// The most that System 6 can use. The newer ones need System 7.
    var usualRAM: Int {
        switch self {
        case .plus, .se, .seFDHD, .classic: 4096
        case .iisi: 9216
        case .ii, .se30, .iici: 8192
        case .quadra605, .quadra700: 20480
        case .quadra800, .quadra840av: 32768
        case .powerMac6100: 40960
        }
    }
}

/// What can show the Mac's picture. Same numbers as in fridge.h.
enum MacMonitor: UInt32, Codable, CaseIterable, Identifiable {
    case multipleScan = 0
    case rgb12 = 2
    case rgb13 = 1
    case rgb16 = 3
    case rgb19 = 4
    case rgb21 = 5
    case portrait = 6
    /// Not a monitor of Apple's, but our own graphics card.
    case card = 7

    var id: UInt32 { rawValue }
    /// With the largest size that this Mac's video has.
    func name(on mac: MacModel) -> String {
        switch self {
        case .multipleScan: "Multiple Scan 20, up to " + (mac == .powerMac6100 ? "832 × 624" : "1152 × 870")
        case .rgb12: "12-inch colour, 512 × 384"
        case .rgb13: "13-inch colour, 640 × 480"
        case .rgb16: "16-inch colour, 832 × 624"
        case .rgb19: "19-inch colour, 1024 × 768"
        case .rgb21: "21-inch colour, 1152 × 870"
        case .portrait: "Portrait, 640 × 870, grays"
        case .card: "Fridge68 graphics card, up to 2560 × 1440"
        }
    }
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
