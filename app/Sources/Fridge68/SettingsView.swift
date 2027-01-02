import SwiftUI
import UniformTypeIdentifiers

/// The settings window: pages on the left, buttons along the bottom.
struct SettingsView: View {
    enum Page: String, Identifiable {
        case about = "About"
        case configurations = "Configurations"
        case machine = "Quickstart"
        case states = "Saved states"
        case cpu = "CPU and speed"
        case memory = "ROM and memory"
        case floppies = "Floppy drives"
        case hardDisks = "Hard drives"
        case cd = "CD-ROM drive"
        case network = "Network"
        case video = "Video input"
        case display = "Display"
        case sound = "Sound"
        case input = "Keyboard and mouse"

        var id: String { rawValue }
        var icon: String {
            switch self {
            case .about: "info.circle"
            case .configurations: "tray.full"
            case .machine: "desktopcomputer"
            case .states: "clock.arrow.circlepath"
            case .cpu: "cpu"
            case .memory: "memorychip"
            case .floppies: "opticaldiscdrive"
            case .hardDisks: "internaldrive"
            case .cd: "opticaldisc"
            case .network: "network"
            case .video: "video"
            case .display: "display"
            case .sound: "speaker.wave.2"
            case .input: "keyboard"
            }
        }
    }
    private static let groups: [(String, [Page])] = [
        ("Settings", [.about, .machine, .configurations, .states]),
        ("Hardware", [.cpu, .memory, .floppies, .hardDisks, .cd, .network, .video]),
        ("Host", [.display, .sound, .input]),
    ]

    @ObservedObject var emulator: Emulator
    let start: () -> Void
    let resume: () -> Void
    let saveState: () -> Void
    let loadState: (SavedState) -> Void
    @State private var page: Page? = .machine

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                List(selection: $page) {
                    ForEach(Self.groups, id: \.0) { name, pages in
                        Section(name) {
                            ForEach(pages) { p in
                                Label(p.rawValue, systemImage: p.icon).tag(p)
                            }
                        }
                    }
                }
                .listStyle(.sidebar)
                .frame(width: 210)
                Divider()
                VStack(alignment: .leading, spacing: 0) {
                    Text((page ?? .machine).rawValue)
                        .font(.title2.bold())
                        .padding([.horizontal, .top], 20)
                    content
                        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                }
            }
            Divider()
            buttons.padding(12)
        }
        .frame(minWidth: 760, minHeight: 500)
        .alert(
            "Fridge68", isPresented: Binding(get: { emulator.error != nil }, set: { if !$0 { emulator.error = nil } })
        ) {
            Button("OK") {}
        } message: {
            Text(emulator.error ?? "")
        }
    }

    @ViewBuilder private var content: some View {
        switch page ?? .machine {
        case .about: AboutPage()
        case .configurations: ConfigurationsPage(emulator: emulator)
        case .machine: MachinePage(emulator: emulator)
        case .states: StatesPage(emulator: emulator, save: saveState, load: loadState)
        case .cpu: SpeedPage(c: $emulator.configuration)
        case .memory: MemoryPage(emulator: emulator)
        case .floppies: FloppyPage(emulator: emulator)
        case .hardDisks: HardDiskPage(emulator: emulator)
        case .cd: CDPage(emulator: emulator)
        case .network: NetworkPage(c: $emulator.configuration)
        case .video: VideoPage(c: $emulator.configuration)
        case .display: DisplayPage(c: $emulator.configuration)
        case .sound: SoundPage(c: $emulator.configuration)
        case .input: InputPage(c: $emulator.configuration)
        }
    }

    private var buttons: some View {
        HStack {
            Button("Quit") { NSApp.terminate(nil) }
            if emulator.session != nil {
                Button("Reset") {
                    emulator.reset()
                    resume()
                }
                if emulator.needsRestart {
                    Text("Hardware changes need a restart.").foregroundStyle(.secondary)
                }
            }
            Spacer()
            Text(emulator.configuration.name).foregroundStyle(.secondary)
            if emulator.session == nil {
                Button("Start", action: start).keyboardShortcut(.defaultAction).disabled(emulator.busy != nil)
            } else {
                Button("Restart", action: start).disabled(emulator.busy != nil)
                Button("Resume", action: resume).keyboardShortcut(.defaultAction)
            }
        }
    }
}

// MARK: Shared parts

private struct Page<Content: View>: View {
    @ViewBuilder let content: Content
    var body: some View {
        Form { content }.formStyle(.grouped)
    }
}

struct Note: View {
    let text: String
    init(_ text: String) { self.text = text }
    var body: some View {
        Text(text).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
    }
}

/// Shows a file and lets the user choose another.
private struct FileRow: View {
    let title: String
    let path: String
    let choose: (URL) -> Void
    var clear: (() -> Void)?

    var body: some View {
        HStack {
            Text(title)
            Spacer()
            Text(path.isEmpty ? "None" : (path as NSString).lastPathComponent)
                .foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle).help(path)
            Button("Choose…") {
                if let url = Panels.open(path: path) { choose(url) }
            }
            if let clear, !path.isEmpty { Button("Remove", action: clear) }
        }
    }
}

/// Chooses the ROM and says which one it is.
private struct ROMRows: View {
    @ObservedObject var emulator: Emulator

    var body: some View {
        FileRow(title: "ROM", path: emulator.configuration.rom) { emulator.configuration.rom = $0.path }
        let rom = emulator.rom
        Label(
            rom?.message ?? "Checking the ROM…",
            systemImage: rom.map { $0.model != nil ? "checkmark.circle" : "exclamationmark.triangle" } ?? "clock"
        )
        .foregroundStyle(rom.map { $0.model != nil ? Color.green : .orange } ?? .secondary)
    }
}

@MainActor
enum Panels {
    static func open(path: String = "", folder: Bool = false) -> URL? {
        let p = NSOpenPanel()
        p.canChooseDirectories = folder
        p.canChooseFiles = !folder
        p.canCreateDirectories = folder
        if !path.isEmpty { p.directoryURL = URL(fileURLWithPath: path).deletingLastPathComponent() }
        return p.runModal() == .OK ? p.url : nil
    }
    /// Ask where a new image goes and create it.
    static func create(_ name: String, bytes: UInt64, emulator: Emulator) -> URL? {
        let p = NSSavePanel()
        p.nameFieldStringValue = name
        if let type = UTType(filenameExtension: "img") { p.allowedContentTypes = [type] }
        p.allowsOtherFileTypes = true
        guard p.runModal() == .OK, let url = p.url, emulator.createImage(url, bytes: bytes) else { return nil }
        return url
    }
}

// MARK: Pages

private struct AboutPage: View {
    var body: some View {
        Page {
            Text("Fridge68").font(.largeTitle.bold())
            Text("A 68k and early Power Macintosh emulator, written from scratch.")
            Note("This version emulates Macs from the Plus to the Quadra 840AV, and the Power Macintosh 6100. You need your own ROM and system disks.")
            Note("Free software under the GNU General Public License, version 3, without any warranty.")
            Link("github.com/slemmo/Fridge68", destination: URL(string: "https://github.com/slemmo/Fridge68")!)
        }
    }
}

private struct MachinePage: View {
    @ObservedObject var emulator: Emulator

    var body: some View {
        Page {
            Section {
                Picker("Model", selection: Binding(
                    get: { emulator.configuration.mac }, set: { emulator.choose($0) })) {
                    ForEach(MacModel.allCases) { Text($0.name).tag($0) }
                }
                LabeledContent("Processor", value: emulator.configuration.processor)
                LabeledContent("Screen", value: emulator.configuration.display)
                Note(
                    "Choosing a model picks its ROM too, if it is in the same folder as a ROM you used before.")
            }
            Section {
                ROMRows(emulator: emulator)
                FileRow(
                    title: "Startup floppy", path: emulator.configuration.floppies[0].path,
                    choose: { emulator.configuration.floppies[0].path = $0.path },
                    clear: { emulator.configuration.floppies[0].path = "" })
            }
        }
    }
}

private struct ConfigurationsPage: View {
    @ObservedObject var emulator: Emulator
    @State private var names = ConfigurationStore.names()
    @State private var selected: String?

    var body: some View {
        VStack(alignment: .leading) {
            List(names, id: \.self, selection: $selected) { Text($0) }
                .overlay { if names.isEmpty { Text("No saved configurations").foregroundStyle(.secondary) } }
            HStack {
                TextField("Name", text: $emulator.configuration.name)
                Button("Save", action: save)
                    .disabled(emulator.configuration.name.trimmingCharacters(in: .whitespaces).isEmpty)
                Button("Load") { attempt { emulator.configuration = try ConfigurationStore.load(selected ?? "") } }
                    .disabled(selected == nil)
                Button("Delete") {
                    attempt { try ConfigurationStore.delete(selected ?? "") }
                    selected = nil
                }
                .disabled(selected == nil)
            }
            Note("Delete moves the configuration to the Trash. Disk images are never deleted.")
        }
        .padding(20)
        .onChange(of: selected) { if let name = $0 { emulator.configuration.name = name } }
    }
    private func save() {
        attempt {
            let name = emulator.configuration.name
            let existing = names.contains(name) ? try? ConfigurationStore.load(name) : nil
            // A new name is a new Mac, with parameter RAM of its own.
            if let existing {
                emulator.configuration.id = existing.id
            } else if names.contains(where: { (try? ConfigurationStore.load($0))?.id == emulator.configuration.id }) {
                emulator.configuration.id = UUID()
            }
            try ConfigurationStore.save(emulator.configuration)
        }
    }
    private func attempt(_ action: () throws -> Void) {
        do { try action() } catch { emulator.error = error.localizedDescription }
        names = ConfigurationStore.names()
    }
}

private struct SpeedPage: View {
    @Binding var c: Configuration
    var body: some View {
        Page {
            LabeledContent("Processor", value: c.processor)
            if c.mac.optionalFPU {
                Toggle("Floating-point unit", isOn: Binding(get: { c.hasFPU }, set: { c.fpu = $0 }))
                Note(
                    c.mac == .iisi
                        ? "Apple sold the IIsi without one. A 68882 came on an adapter card."
                        : "Apple sold the Quadra 605 without one. A full 68040 fits in its socket.")
            }
            Picker("Speed", selection: $c.speed) {
                Text("Exact speed of the original Mac").tag(MachineSpeed.exact)
                Text("Accelerated processor").tag(MachineSpeed.accelerated)
                Text("Unlimited").tag(MachineSpeed.unlimited)
            }
            .pickerStyle(.radioGroup)
            Note(
                "Accelerated speeds up only the processor, as far as this computer allows. Sound, screen and clock keep "
                    + "their normal speed. Old games may run too fast.")
            Note(
                "Unlimited runs the whole Mac as fast as possible, so its clock runs fast too and there is no sound. "
                    + "It is useful for long installs.")
        }
    }
}

private struct MemoryPage: View {
    @ObservedObject var emulator: Emulator
    var body: some View {
        Page {
            Section {
                ROMRows(emulator: emulator)
            }
            Section {
                Picker("Memory", selection: $emulator.configuration.ramKB) {
                    ForEach(emulator.configuration.mac.ramSizes, id: \.self) { kb in
                        Text(kb % 1024 == 0 ? "\(kb / 1024) MB" : "2.5 MB").tag(kb)
                    }
                }
                if emulator.configuration.mac.needsSystem7 {
                    Toggle("Hurry through the memory test", isOn: Binding(
                        get: { !(emulator.configuration.fullTest ?? false) },
                        set: { emulator.configuration.fullTest = !$0 }))
                    Note(
                        "A Mac with much memory tests it behind a black screen after the startup sound. With 128 MB that "
                            + "took a Quadra 840AV 40 seconds. This only makes you wait less: the Mac does the same work.")
                } else {
                    Note("With more memory the Mac takes longer to start, because it tests all of it first.")
                }
                if emulator.configuration.ramKB > 8192 { Note("System 6 uses 8 MB at most.") }
            }
        }
    }
}

private struct FloppyPage: View {
    @ObservedObject var emulator: Emulator

    var body: some View {
        Page {
            if emulator.configuration.mac.maxFloppyDrives > 1 {
                Picker("Drives", selection: $emulator.configuration.floppyDrives) {
                    Text("Internal").tag(1)
                    Text("Internal and external").tag(2)
                }
            }
            ForEach(0..<emulator.configuration.floppyDrives, id: \.self) { i in
                Section(i == 0 ? "Internal drive" : "External drive") {
                    FileRow(
                        title: "Disk at startup", path: emulator.configuration.floppies[i].path,
                        choose: { emulator.configuration.floppies[i].path = $0.path },
                        clear: { emulator.configuration.floppies[i].path = "" })
                    Toggle("Write protected", isOn: $emulator.configuration.floppies[i].readOnly)
                    if emulator.session != nil && i < (emulator.running?.floppyDrives ?? 0) { now(i) }
                }
            }
            Section("New floppy") {
                HStack {
                    if emulator.configuration.mac.superDrive {
                        Button("Create 1.44 MB disk…") {
                            _ = Panels.create("Untitled.img", bytes: 1_474_560, emulator: emulator)
                        }
                    }
                    Button("Create 800K disk…") { _ = Panels.create("Untitled.img", bytes: 819_200, emulator: emulator) }
                    Button("Create 400K disk…") { _ = Panels.create("Untitled.img", bytes: 409_600, emulator: emulator) }
                }
                Note("The Mac offers to initialize a new disk when you insert it.")
                Note(
                    emulator.configuration.mac.superDrive
                        ? "Works with 400K, 800K and 1.44 MB images." : "Works with 400K and 800K images.")
            }
        }
    }
    private func now(_ i: Int) -> some View {
        HStack {
            Text("In the drive now")
            Spacer()
            Text(emulator.disks[i].map { ($0 as NSString).lastPathComponent } ?? "Empty").foregroundStyle(.secondary)
            Button("Insert…") {
                if let url = Panels.open() { emulator.insert(url, drive: i) }
            }
            Button("Force eject") { emulator.eject(i) }.disabled(emulator.disks[i] == nil)
        }
    }
}

private struct HardDiskPage: View {
    @ObservedObject var emulator: Emulator
    @State private var megabytes = 40

    var body: some View {
        Page {
            Section {
                if emulator.configuration.hardDisks.isEmpty { Text("No hard disks").foregroundStyle(.secondary) }
                ForEach(emulator.configuration.hardDisks) { row($0) }
            }
            Section("Add") {
                Button("Add an existing image…") {
                    if let url = Panels.open() { add(url) }
                }
                Button("Add a folder on this Mac…") {
                    if let url = Panels.open(folder: true) { add(url, folder: true) }
                }
                HStack {
                    Picker("New disk", selection: $megabytes) {
                        ForEach([20, 40, 80, 160, 500], id: \.self) { Text("\($0) MB").tag($0) }
                    }
                    Button("Create…") {
                        let bytes = UInt64(megabytes) << 20
                        if let url = Panels.create("Macintosh HD.img", bytes: bytes, emulator: emulator) { add(url) }
                    }
                }
                Note(
                    emulator.configuration.mac.needsSystem7
                        ? "Initialize a new disk with Drive Setup, which is on the Mac OS 8.1 CD in Utilities."
                        : "Initialize a new disk with Apple HD SC Setup, which is on the System 6 disk Utilities 1.")
                Note("Images from Basilisk II and Mini vMac work too, if they hold an HFS volume.")
                Note(
                    "A folder shows up as a hard disk in the emulated Mac, ready to use, and files can go both ways. "
                        + "If you add files to the folder while the Mac is running, drag its icon to the Mac's Trash. "
                        + "It comes back with the new files. A folder cannot be the startup disk.")
            }
            .disabled(emulator.configuration.freeSCSIID == nil)
        }
    }
    private func add(_ url: URL, folder: Bool = false) {
        guard let id = emulator.configuration.freeSCSIID else { return }
        if emulator.configuration.hardDisks.contains(where: { $0.path == url.path }) {
            emulator.error = "\(url.lastPathComponent) is already in the list."
            return
        }
        emulator.configuration.hardDisks.append(HardDisk(scsiID: id, path: url.path, folder: folder ? true : nil))
        emulator.configuration.hardDisks.sort { $0.scsiID < $1.scsiID }
    }
    private func row(_ disk: HardDisk) -> some View {
        HStack {
            Image(systemName: disk.folder == true ? "folder" : "internaldrive")
            Text((disk.path as NSString).lastPathComponent).lineLimit(1).truncationMode(.middle).help(disk.path)
            Spacer()
            Toggle("Read only", isOn: Binding(
                get: { disk.readOnly }, set: { on in change(disk) { $0.readOnly = on } }))
                .toggleStyle(.checkbox)
                .fixedSize()
            Text("SCSI ID").fixedSize()
            Picker("SCSI ID", selection: Binding(
                get: { disk.scsiID }, set: { id in change(disk) { $0.scsiID = id } })) {
                ForEach(0..<7, id: \.self) { id in
                    if id == disk.scsiID || !emulator.configuration.hardDisks.contains(where: { $0.scsiID == id }) {
                        Text("\(id)").tag(id)
                    }
                }
            }
            .labelsHidden() // in a form, a picker with a label takes the whole row
            .fixedSize()
            Button("Remove") { emulator.configuration.hardDisks.removeAll { $0.id == disk.id } }
        }
    }
    private func change(_ disk: HardDisk, _ edit: (inout HardDisk) -> Void) {
        guard let i = emulator.configuration.hardDisks.firstIndex(where: { $0.id == disk.id }) else { return }
        edit(&emulator.configuration.hardDisks[i])
        emulator.configuration.hardDisks.sort { $0.scsiID < $1.scsiID }
    }
}

private struct CDPage: View {
    @ObservedObject var emulator: Emulator

    var body: some View {
        Page {
            Section {
                Toggle("CD-ROM drive", isOn: Binding(
                    get: { emulator.configuration.hasCD }, set: { emulator.configuration.cdDrive = $0 }))
                if emulator.configuration.hasCD {
                    FileRow(
                        title: "Disc at startup", path: emulator.configuration.cd ?? "",
                        choose: { emulator.configuration.cd = $0.path },
                        clear: { emulator.configuration.cd = nil })
                }
            }
            if emulator.running?.hasCD == true {
                Section {
                    HStack {
                        Text("In the drive now")
                        Spacer()
                        Text(emulator.cd.map { ($0 as NSString).lastPathComponent } ?? "Empty")
                            .foregroundStyle(.secondary)
                        Button("Insert…") {
                            if let url = Panels.open() { emulator.insertCD(url) }
                        }
                        Button("Force eject") { emulator.ejectCD() }.disabled(emulator.cd == nil)
                    }
                }
            }
            Note("Works with images of data discs, such as .iso, .toast and .bin files. Music tracks do not play yet.")
            Note("If a disc is in the drive, eject it in the Mac first. The next disc waits until then.")
            Note("The Quadras start from a system CD by themselves. The Mac needs a CD-ROM driver for other discs.")
        }
    }
}

private struct NetworkPage: View {
    @Binding var c: Configuration
    var body: some View {
        Page {
            Toggle("Connect the Ethernet port", isOn: Binding(get: { c.hasNetwork }, set: { c.network = $0 }))
                .disabled(!c.mac.ethernet)
            if c.mac.ethernet {
                Note("The emulated Mac uses the internet through this Mac. In Mac OS, open the TCP/IP control panel, choose Ethernet, and configure it using a DHCP server.")
                Note("It can also reach other devices on your network, and macOS may ask you to allow that. Nothing outside can connect to the emulated Mac.")
                Note("Browsers from that time cannot open most of today's websites, because those need newer encryption.")
            } else {
                Note("Fridge68 emulates the Ethernet port of the Quadra 700, 800 and 840AV and the Power Macintosh 6100. The \(c.mac.name) has no network connection yet.")
            }
        }
    }
}

private struct VideoPage: View {
    @Binding var c: Configuration
    var body: some View {
        Page {
            if c.mac.videoInput {
                Picker("Connected to the video input", selection: Binding(
                    get: { c.videoSource }, set: { c.video = $0 })) {
                    ForEach(VideoSource.allCases) { Text($0.name).tag($0) }
                }
                if c.videoSource == .camera {
                    let cameras = CameraFeed.cameras
                    Picker("Camera", selection: $c.camera) {
                        Text("Automatic").tag(String?.none)
                        ForEach(cameras) { Text($0.name).tag(String?.some($0.id)) }
                    }
                    Note("macOS asks once if Fridge68 may use the camera. It is on only while the Mac runs.")
                }
                if c.videoSource == .movie {
                    FileRow(title: "Movie", path: c.movie ?? "", choose: { c.movie = $0.path }, clear: { c.movie = nil })
                    Note("Any movie that QuickTime Player opens. It starts again at its end, and has no sound yet.")
                }
                Note("Watch it with Apple Video Player, which Mac OS 8.1 installs in the Applications folder. It can also save pictures and record movies.")
                Note("The Mac has to be set to 256 colours or grays, or to thousands. In millions its video memory has no room for a second picture.")
            } else {
                Note("Only the Quadra 840AV has a video input. The \(c.mac.name) has none.")
            }
        }
    }
}

private struct DisplayPage: View {
    @Binding var c: Configuration
    var body: some View {
        Page {
            Picker("Scaling", selection: $c.scaling) {
                Text("Whole pixels").tag(Scaling.whole)
                Text("Fill the window").tag(Scaling.fit)
            }
            .pickerStyle(.radioGroup)
            if c.mac.colour {
                Picker("Monitor", selection: Binding(get: { c.connected }, set: { c.monitor = $0 })) {
                    ForEach(c.mac.monitors) { Text($0.name(on: c.mac)).tag($0) }
                }
                if c.connected == .card {
                    Note("This card never existed. It has 15 sizes from 640 × 480 to 2560 × 1440, up to millions of colours, and memory as fast as the Mac's own." + (c.mac == .ii ? " The Macintosh II has no video without a card." : " It takes the place of the built-in video."))
                }
                if c.connected == .multipleScan || c.connected == .card {
                    Note("Choose the resolution in the Mac's own Control Panel, under Monitors & Sound or Monitors. It changes at once, without a restart.")
                }
            } else {
                LabeledContent("Screen", value: c.display)
            }
            Note("Whole pixels keeps every Mac pixel the same size.")
            if c.mac.colour { Note("Choose the number of colours in the Mac's own Control Panel, under Monitors.") }
        }
    }
}

private struct SoundPage: View {
    @Binding var c: Configuration
    var body: some View {
        Page {
            Slider(value: $c.volume, in: 0...1) { Text("Volume") }
            Note("This comes on top of the volume in the Mac's own Control Panel.")
            if c.mac.soundInput {
                Toggle("Connect this computer's microphone", isOn: Binding(
                    get: { c.usesMicrophone }, set: { c.microphone = $0 }))
                Note("Programs that record sound, such as SimpleText, can then use it.")
            }
        }
    }
}

private struct InputPage: View {
    @Binding var c: Configuration
    var body: some View {
        Page {
            Picker("Mouse", selection: Binding(get: { c.freeMouse }, set: { c.captureMouse = !$0 })) {
                Text("Moves freely in and out of the Mac's screen").tag(true)
                Text("Is captured by a click in the Mac's screen").tag(false)
            }
            .pickerStyle(.radioGroup)
            if c.freeMouse {
                Note("The Mac's pointer goes where yours is. Some games read the mouse in a way of their own, and need a captured mouse.")
            } else {
                Slider(value: $c.mouseSpeed, in: 0.25...4) {
                    Text("Mouse speed")
                } minimumValueLabel: {
                    Text("Slow")
                } maximumValueLabel: {
                    Text("Fast")
                }
                LabeledContent("Release the mouse", value: "Control-Option")
            }
            Toggle("Put text that is copied in the Mac on this computer's clipboard", isOn: Binding(
                get: { c.sharesClipboard }, set: { c.ownClipboard = !$0 }))
            LabeledContent("Type this computer's clipboard in the Mac", value: "Control-Command-V")
            LabeledContent("Open settings", value: "F12")
            Note("While the Mac's window is in front, every key goes to the Mac, including Command shortcuts. Fridge68's own shortcuts there use Control and Command together.")
        }
    }
}
