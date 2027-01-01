import AppKit
import AVFoundation
import CFridge
import Foundation

/// Reads a C string that `fill` writes into a buffer.
func engineText<R>(_ fill: (UnsafeMutablePointer<CChar>, Int) -> R) -> (R, String) {
    var buffer = [CChar](repeating: 0, count: 2048)
    let result = buffer.withUnsafeMutableBufferPointer { fill($0.baseAddress!, $0.count) }
    return (result, String(cString: buffer))
}

/// Called by the engine, on its own thread.
private func moveToTrash(_ path: UnsafePointer<CChar>?) -> Bool {
    guard let path else { return false }
    let url = URL(fileURLWithPath: String(cString: path))
    return (try? FileManager.default.trashItem(at: url, resultingItemURL: nil)) != nil
}

struct EmulatorError: LocalizedError {
    let errorDescription: String?
    init(_ message: String) { errorDescription = message }
}

/// One running Mac: owns the engine's session and its sound.
final class Session {
    let handle: OpaquePointer
    private let sound = AVAudioEngine()
    private let samples = UnsafeMutablePointer<Int16>.allocate(capacity: 4096)

    /// `state`: a saved state to go on from.
    init(_ c: Configuration, state: URL? = nil) throws {
        let paths = c.hardDisks.map { strdup($0.path) }
        defer { paths.forEach { free($0) } }
        let statePath = state.flatMap { strdup($0.path) }
        defer { free(statePath) }
        let disks = zip(c.hardDisks, paths).map { disk, path in
            FridgeHardDisk(path: path, scsi_id: UInt32(disk.scsiID), read_only: disk.readOnly)
        }
        let now = Date()
        let local = now.timeIntervalSince1970 + Double(TimeZone.current.secondsFromGMT(for: now))
        let clock = UInt32(truncatingIfNeeded: Int64(local) + 2_082_844_800) // 1904 to 1970

        let (handle, message) = engineText { error, size in
            c.rom.withCString { rom in
                ConfigurationStore.parameterRAM(c).path.withCString { pram in
                    disks.withUnsafeBufferPointer { disks in
                        var config = FridgeConfig(
                            rom: rom, ram_kb: UInt32(c.ramKB), floppy_drives: UInt32(c.floppyDrives),
                            hard_disks: disks.baseAddress, hard_disk_count: disks.count, pram: pram, clock: clock,
                            trash: moveToTrash,
                            cd_id: Int32(c.cdSCSIID ?? -1),
                            network: c.hasNetwork,
                            monitor: FridgeMonitor(rawValue: c.connected.rawValue),
                            fpu: c.hasFPU ? 1 : -1,
                            state: statePath,
                            full_test: c.fullTest ?? false)
                        return fridge_start(&config, error, size)
                    }
                }
            }
        }
        guard let handle else { throw EmulatorError(message) }
        self.handle = handle
        startSound()
    }

    deinit {
        sound.stop() // before the session goes, because it reads from it
        fridge_stop(handle)
        samples.deallocate()
    }

    private func startSound() {
        guard let format = AVAudioFormat(
            commonFormat: .pcmFormatFloat32, sampleRate: 7_833_600.0 / 352.0, channels: 1, interleaved: false)
        else { return }
        let handle = self.handle
        let samples = self.samples
        let source = AVAudioSourceNode(format: format) { _, _, count, list in
            let buffers = UnsafeMutableAudioBufferListPointer(list)
            guard let out = buffers[0].mData?.assumingMemoryBound(to: Float.self) else { return noErr }
            var done = 0
            while done < Int(count) {
                let n = min(Int(count) - done, 4096)
                fridge_audio(handle, samples, n)
                for i in 0..<n { out[done + i] = Float(samples[i]) / 32768 }
                done += n
            }
            return noErr
        }
        sound.attach(source)
        sound.connect(source, to: sound.mainMixerNode, format: format)
        try? sound.start() // a Mac without a sound device still runs
        // Changing headphones stops the engine.
        NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: sound, queue: .main
        ) { [weak sound] _ in try? sound?.start() }
    }
    func setVolume(_ v: Double) { sound.mainMixerNode.outputVolume = Float(v) }
}

/// The app's state: the settings being edited, and the running Mac if any.
@MainActor
final class Emulator: ObservableObject {
    @Published var configuration = ConfigurationStore.loadLastUsed() {
        didSet { apply(old: oldValue) }
    }
    @Published private(set) var session: Session?
    /// What the running Mac was started with.
    @Published private(set) var running: Configuration?
    @Published private(set) var status = FridgeStatus()
    @Published private(set) var disks: [String?] = [nil, nil]
    @Published private(set) var cd: String?
    @Published private(set) var hardDiskLight = false
    @Published private(set) var paused = false
    @Published var error: String?
    /// What is going on with a saved state, in words.
    @Published private(set) var busy: String?
    /// A state was saved a moment ago.
    @Published private(set) var justSaved = false
    @Published private(set) var states: [SavedState] = []

    /// What the chosen ROM file is. Nil while it is being read.
    @Published private(set) var rom: ROMCheck?
    /// Called when the Mac has switched itself off.
    var switchedOff: () -> Void = {}

    private var timer: Timer?
    /// The number of the last text that was copied in the Mac.
    private var copied: UInt64 = 0
    private var copy = [UInt8](repeating: 0, count: 1 << 20)
    private var videoFeed: VideoFeed?
    private var videoPort: VideoPort?
    private var microphone: MicrophoneFeed?

    init() { identifyROM() }

    /// Hardware settings that only a restart brings into effect.
    var needsRestart: Bool {
        guard let r = running else { return false }
        let c = configuration
        return r.rom != c.rom || r.ramKB != c.ramKB || r.floppyDrives != c.floppyDrives || r.hardDisks != c.hardDisks
            || r.cdSCSIID != c.cdSCSIID || r.hasNetwork != c.hasNetwork || r.connected != c.connected
            || r.hasFPU != c.hasFPU
    }

    /// `state`: go on from this one, with the configuration it was saved with.
    func start(from state: SavedState? = nil) {
        guard busy == nil else { return }
        let rom = Self.checkROM(configuration.rom)
        adopt(rom)
        guard rom.model != nil else {
            error = rom.message
            return
        }
        stop()
        do {
            let s = try Session(configuration, state: state?.url)
            s.setVolume(configuration.volume)
            fridge_speed(s.handle, UInt32(configuration.speed.rawValue))
            if state == nil { insertDisks(s) }
            session = s
            running = configuration
            connectVideo()
            connectMicrophone()
            ConfigurationStore.saveLastUsed(configuration)
        } catch {
            self.error = error.localizedDescription
            return
        }
        let timer = Timer(timeInterval: 0.1, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.poll() }
        }
        RunLoop.main.add(timer, forMode: .common) // also while a menu is open
        self.timer = timer
    }
    /// The disks that are in the drives from the start.
    private func insertDisks(_ s: Session) {
        for (i, f) in configuration.floppies.prefix(configuration.floppyDrives).enumerated() where !f.path.isEmpty {
            fridge_insert(s.handle, UInt32(i), f.path, f.readOnly)
        }
        if configuration.hasCD, let cd = configuration.cd, !cd.isEmpty { fridge_insert_cd(s.handle, cd) }
    }

    // MARK: Saved states

    func listStates() {
        let new = SavedState.all()
        if new != states { states = new }
    }
    /// Freeze the running Mac in a new state. It waits for a moment, and goes on.
    func saveState(picture: Data?) {
        guard busy == nil, let s = session, var c = running else { return }
        (c.speed, c.volume, c.scaling) = (configuration.speed, configuration.volume, configuration.scaling)
        let url = SavedState.place(for: c.name)
        busy = "Saving the state…"
        Task {
            do {
                let settings = try ConfigurationStore.data(c)
                try await Task.detached { try StateFiles.save(s, to: url, settings: settings, picture: picture) }.value
                justSaved = true
            } catch { self.error = "Could not save the state: \(error.localizedDescription)" }
            busy = nil
            listStates()
            try? await Task.sleep(nanoseconds: 2_000_000_000)
            justSaved = false
        }
    }
    /// Switch to a saved state. `agree` gets the disks that have to go back in
    /// time, and answers if they may, and if the newer ones are to be kept.
    func load(_ state: SavedState, agree: @escaping ([String]) -> (go: Bool, keep: Bool), done: @escaping (Bool) -> Void) {
        guard busy == nil else { return }
        busy = "Reading the state…"
        let wasPaused = paused
        if session != nil, !wasPaused { togglePause() }
        Task {
            var changed = false
            do {
                let c = try state.configuration()
                let changes = try await Task.detached { try StateFiles.changes(state.url) }.value
                let answer = agree(changes)
                if answer.go {
                    stop()
                    busy = "Putting the disks back…"
                    // Switching off may have written more to them.
                    try await Task.detached { try StateFiles.restoreDisks(state.url, keep: answer.keep) }.value
                    configuration = c
                    busy = nil
                    start(from: state)
                    changed = true
                }
            } catch { self.error = "Could not go on from the state: \(error.localizedDescription)" }
            busy = nil
            if !changed, session != nil, !wasPaused, paused { togglePause() }
            if changed || session == nil { done(session != nil) }
        }
    }
    func delete(_ state: SavedState) {
        guard busy == nil else { return }
        busy = "Deleting…"
        Task {
            do { try await Task.detached { try StateFiles.remove(state.url) }.value } catch {
                self.error = error.localizedDescription
            }
            busy = nil
            listStates()
        }
    }
    /// Returns what identifies it from now on.
    func rename(_ state: SavedState, to name: String) -> String? {
        let url = SavedState.file(name.trimmingCharacters(in: .whitespaces))
        do { try FileManager.default.moveItem(at: state.url, to: url) } catch {
            self.error = error.localizedDescription
            return nil
        }
        listStates()
        return url.path
    }

    /// Switches the Mac off. Disk changes are saved before this returns.
    func stop() {
        timer?.invalidate()
        timer = nil
        disconnectVideo() // before the session goes
        disconnectMicrophone()
        session = nil
        running = nil
        paused = false
        status = FridgeStatus()
        disks = [nil, nil]
        cd = nil
        hardDiskLight = false
        copied = 0
    }

    /// Types the text on this computer's clipboard in the Mac.
    func typeClipboard() {
        guard let h = session?.handle, let text = NSPasteboard.general.string(forType: .string) else { return }
        let lines = text.replacingOccurrences(of: "\r\n", with: "\r").replacingOccurrences(of: "\n", with: "\r")
        guard let roman = lines.precomposedStringWithCanonicalMapping
            .data(using: .macOSRoman, allowLossyConversion: true), !roman.isEmpty
        else { return }
        [UInt8](roman).withUnsafeBufferPointer { fridge_type(h, $0.baseAddress, $0.count) }
    }
    /// Puts text that was copied in the Mac on this computer's clipboard.
    private func shareClipboard(_ h: OpaquePointer) {
        var size = 0
        let new = copy.withUnsafeMutableBufferPointer { fridge_clipboard(h, copied, $0.baseAddress, $0.count, &size) }
        guard new != copied else { return }
        copied = new
        guard configuration.sharesClipboard, let text = String(bytes: copy[..<size], encoding: .macOSRoman) else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text.replacingOccurrences(of: "\r", with: "\n"), forType: .string)
    }

    private func poll() {
        guard let h = session?.handle else { return }
        let new = fridge_status(h)
        let light = new.hd_activity != status.hd_activity
        if light != hardDiskLight { hardDiskLight = light }
        status = new
        let names = (0..<2).map { d -> String? in
            let (present, path) = engineText { fridge_disk(h, UInt32(d), $0, $1) }
            return present ? path : nil
        }
        if names != disks { disks = names }
        let (loaded, disc) = engineText { fridge_cd(h, $0, $1) }
        if cd != (loaded ? disc : nil) { cd = loaded ? disc : nil }
        shareClipboard(h)
        if error == nil {
            let (any, message) = engineText { fridge_message(h, $0, $1) }
            if any { error = message }
        }
        if new.powered_off != 0 {
            stop()
            switchedOff()
        }
    }

    /// Look at the chosen ROM in the background, because macOS can hold up the
    /// first access to a drive until the user allows it.
    private func identifyROM() {
        rom = nil
        let path = configuration.rom
        Task {
            let result = await Task.detached { Self.checkROM(path) }.value
            if configuration.rom == path { adopt(result) }
        }
    }
    private func adopt(_ result: ROMCheck) {
        rom = result
        if let model = result.model {
            ROMFiles.remember(result)
            var c = configuration
            c.become(model)
            if c != configuration { configuration = c }
        }
    }
    /// Switch to another Mac, with a ROM for it if one can be found.
    func choose(_ model: MacModel) {
        guard model != configuration.mac || rom?.model != model else { return }
        let old = configuration.rom
        var c = configuration
        c.become(model)
        c.rom = ""
        configuration = c
        Task {
            let found = await Task.detached { ROMFiles.find(model, near: old) }.value
            if let found, configuration.mac == model, configuration.rom.isEmpty { configuration.rom = found.path }
        }
    }

    private func apply(old: Configuration) {
        if old.rom != configuration.rom { identifyROM() }
        guard let s = session else { return }
        if old.volume != configuration.volume { s.setVolume(configuration.volume) }
        if old.videoSource != configuration.videoSource || old.movie != configuration.movie
            || old.camera != configuration.camera { connectVideo() }
        if old.usesMicrophone != configuration.usesMicrophone { connectMicrophone() }
        if old.speed != configuration.speed { fridge_speed(s.handle, UInt32(configuration.speed.rawValue)) }
    }

    /// Give the running Mac what is chosen for its video input.
    private func connectVideo() {
        disconnectVideo()
        guard let s = session, running?.mac.videoInput == true else { return }
        let c = configuration
        if c.videoSource == .test { return fridge_test_video(s.handle) }
        fridge_video(s.handle, nil, 0, 0, 0, false)
        let port = VideoPort(s)
        videoPort = port
        switch c.videoSource {
        case .none, .test: break
        case .camera: videoFeed = CameraFeed(port: port, camera: c.camera) { [weak self] in self?.error = $0 }
        case .movie:
            if let movie = c.movie, !movie.isEmpty { videoFeed = MovieFeed(port: port, path: movie) }
        }
    }
    private func disconnectVideo() {
        videoPort?.close()
        (videoPort, videoFeed) = (nil, nil)
    }

    private func connectMicrophone() {
        disconnectMicrophone()
        guard let s = session, running?.mac.soundInput == true, configuration.usesMicrophone else { return }
        microphone = MicrophoneFeed(s) { [weak self] in self?.error = $0 }
    }
    private func disconnectMicrophone() {
        microphone?.close()
        microphone = nil
    }

    func reset() { if let s = session { fridge_reset(s.handle) } }
    func togglePause() {
        guard let s = session else { return }
        paused.toggle()
        fridge_pause(s.handle, paused)
    }
    func interrupt() {
        guard let s = session else { return }
        fridge_interrupt(s.handle, true)
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) { [weak self] in
            if let s = self?.session { fridge_interrupt(s.handle, false) }
        }
    }
    func insert(_ url: URL, drive: Int, readOnly: Bool = false) {
        if let s = session { fridge_insert(s.handle, UInt32(drive), url.path, readOnly) }
    }
    func eject(_ drive: Int) { if let s = session { fridge_eject(s.handle, UInt32(drive)) } }

    func insertCD(_ url: URL) { if let s = session { fridge_insert_cd(s.handle, url.path) } }
    func ejectCD() { if let s = session { fridge_eject_cd(s.handle) } }

    /// Which Mac a ROM is for and its name, or what is wrong with it.
    nonisolated static func checkROM(_ path: String) -> ROMCheck {
        if path.isEmpty { return ROMCheck(path: path, message: "Choose the ROM file of your Mac.") }
        let (model, message) = engineText { fridge_check_rom(path, $0, $1) }
        return ROMCheck(path: path, model: MacModel(rawValue: model), message: message)
    }
    /// Whether the running Mac uses this file.
    func isInUse(_ path: String) -> Bool {
        disks.contains(path) || cd == path || (running?.hardDisks.contains { $0.path == path } ?? false)
    }
    /// Create an empty image, replacing a file the user agreed to replace.
    func createImage(_ url: URL, bytes: UInt64) -> Bool {
        if isInUse(url.path) {
            error = "The running Mac is using \(url.lastPathComponent)."
            return false
        }
        if FileManager.default.fileExists(atPath: url.path) {
            do {
                try FileManager.default.removeItem(at: url)
            } catch {
                self.error = error.localizedDescription
                return false
            }
        }
        let (ok, message) = engineText { fridge_create_image(url.path, bytes, $0, $1) }
        if !ok { error = "Could not create \(url.lastPathComponent): \(message)" }
        return ok
    }
}
