import AppKit
import CFridge
import Carbon.HIToolbox
import MetalKit

/// Shows the Mac's screen with Metal, and sends it the keyboard and mouse.
@MainActor
final class ScreenView: MTKView, MTKViewDelegate {
    private let emulator: Emulator
    private var queue: MTLCommandQueue?
    private var pipeline: MTLRenderPipelineState?
    private var texture: MTLTexture?
    private var pixels = [UInt8](repeating: 255, count: Int(FRIDGE_MAX_WIDTH * FRIDGE_MAX_HEIGHT * 4))
    private var seen: UInt64 = 0
    private weak var seenSession: Session?

    private var monitor: Any?
    private(set) var captured = false
    /// The button went down in the Mac's screen, with the mouse free.
    private var pressed = false
    /// Where the picture is in this view, as the cursor was last set for it.
    private var place = NSRect.zero
    /// Mouse movement below one count.
    private var rest = CGPoint.zero
    var captureChanged: (Bool) -> Void = { _ in }
    var openSettings: () -> Void = {}
    /// The size of the Mac's picture, and who wants to know when it changes.
    private(set) var picture = (width: 640, height: 480)
    var pictureChanged: () -> Void = {}

    init(emulator: Emulator) {
        self.emulator = emulator
        super.init(frame: .zero, device: MTLCreateSystemDefaultDevice())
        delegate = self
        clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
        // MTKView's own timer can stop for good when its window is closed and
        // opened again, so we drive it ourselves.
        isPaused = true
        enableSetNeedsDisplay = false
        makePipeline()
        drive()
        let watch = Timer(timeInterval: 0.25, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.watchDrawing() }
        }
        RunLoop.main.add(watch, forMode: .common)
        registerForDraggedTypes([.fileURL])
        monitor = NSEvent.addLocalMonitorForEvents(matching: [
            .keyDown, .keyUp, .flagsChanged, .mouseMoved, .leftMouseDragged, .leftMouseUp, .leftMouseDown,
        ]) { [weak self] event in
            // Local monitors run on the main thread.
            MainActor.assumeIsolated { self?.handle(event) ?? false } ? nil : event
        }
    }
    @available(*, unavailable)
    required init(coder: NSCoder) { fatalError() }

    // MARK: Picture

    private static let shader = """
        #include <metal_stdlib>
        using namespace metal;
        struct V { float4 at [[position]]; float2 uv; };
        vertex V corner(uint i [[vertex_id]], constant float2 &size [[buffer(0)]]) {
            float2 p = float2(i & 1, i >> 1);
            return { float4((p * 2 - 1) * size * float2(1, -1), 0, 1), p };
        }
        // Nearest pixel, blended only across the one host pixel on each edge.
        fragment float4 screen(V v [[stage_in]], texture2d<float> t [[texture(0)]]) {
            constexpr sampler s(filter::linear, address::clamp_to_edge);
            float2 n = float2(t.get_width(), t.get_height());
            float2 p = v.uv * n;
            float2 w = max(fwidth(p), 1e-5);
            float2 seam = floor(p + 0.5);
            float2 q = seam + clamp((p - seam) / w, -0.5, 0.5);
            return float4(t.sample(s, q / n).rgb, 1);
        }
        """

    private func makePipeline() {
        guard let device else { return }
        do {
            let library = try device.makeLibrary(source: Self.shader, options: nil)
            let d = MTLRenderPipelineDescriptor()
            d.vertexFunction = library.makeFunction(name: "corner")
            d.fragmentFunction = library.makeFunction(name: "screen")
            d.colorAttachments[0].pixelFormat = colorPixelFormat
            pipeline = try device.makeRenderPipelineState(descriptor: d)
        } catch {
            NSLog("Fridge68: Metal: %@", String(describing: error))
        }
        queue = device.makeCommandQueue()
    }

    private var link: AnyObject?
    private var ticker: Timer?
    /// When the last picture was drawn, and how often drawing had to be started
    /// since.
    private var drawn = ProcessInfo.processInfo.systemUptime
    private var attempts = 0

    /// Draw 60 times a second, in step with the display if it lets us.
    private func drive() {
        if #available(macOS 14.0, *) { (link as? CADisplayLink)?.invalidate() }
        ticker?.invalidate()
        (link, ticker) = (nil, nil)
        if #available(macOS 14.0, *), attempts < 3 {
            let l = displayLink(target: self, selector: #selector(tick))
            l.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 60, preferred: 60)
            l.add(to: .main, forMode: .common)
            link = l
        } else {
            let t = Timer(timeInterval: 1 / 60, repeats: true) { [weak self] _ in
                MainActor.assumeIsolated { self?.tick() }
            }
            RunLoop.main.add(t, forMode: .common)
            ticker = t
        }
    }
    @objc private func tick() {
        drawn = ProcessInfo.processInfo.systemUptime
        if link != nil { attempts = 0 }
        draw()
    }
    private func watchDrawing() {
        let now = ProcessInfo.processInfo.systemUptime
        guard emulator.session != nil, let window, window.isVisible, window.occlusionState.contains(.visible) else {
            drawn = now // nothing to draw: give it time when that changes
            return
        }
        guard now - drawn > 0.5 else { return }
        NSLog("Fridge68: the screen was not drawn, starting again")
        attempts += 1
        drawn = now
        drive()
    }
    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        drive()
    }

    nonisolated func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}
    nonisolated func draw(in view: MTKView) {
        MainActor.assumeIsolated { render() } // MTKView draws on the main thread
    }
    private func render() {
        guard let pipeline, let session = emulator.session else { return }
        if session !== seenSession {
            seenSession = session
            seen = 0
            texture = nil
        }
        var (width, height): (UInt32, UInt32) = (0, 0)
        let new = fridge_frame(session.handle, seen, &pixels, &width, &height)
        if new != seen {
            seen = new
            if texture?.width != Int(width) || texture?.height != Int(height) {
                texture = device?.makeTexture(descriptor: .texture2DDescriptor(
                    pixelFormat: .rgba8Unorm, width: Int(width), height: Int(height), mipmapped: false))
                picture = (Int(width), Int(height))
                // Not in the middle of drawing.
                DispatchQueue.main.async { [weak self] in self?.pictureChanged() }
            }
            texture?.replace(
                region: MTLRegionMake2D(0, 0, Int(width), Int(height)), mipmapLevel: 0,
                withBytes: pixels, bytesPerRow: Int(width) * 4)
        }
        guard let texture else { return }
        guard let pass = currentRenderPassDescriptor, let drawable = currentDrawable,
            let buffer = queue?.makeCommandBuffer(), let encoder = buffer.makeRenderCommandEncoder(descriptor: pass)
        else { return }
        let (w, h) = (Double(texture.width), Double(texture.height))
        var scale = min(drawableSize.width / w, drawableSize.height / h)
        if emulator.configuration.scaling == .whole && scale >= 1 { scale = scale.rounded(.down) }
        var size = SIMD2<Float>(
            Float(w * scale / max(drawableSize.width, 1)), Float(h * scale / max(drawableSize.height, 1)))
        let points = bounds.width / max(drawableSize.width, 1)
        let shown = NSSize(width: w * scale * points, height: h * scale * points)
        let now = NSRect(
            x: (bounds.width - shown.width) / 2, y: (bounds.height - shown.height) / 2,
            width: shown.width, height: shown.height)
        if now != place {
            place = now
            window?.invalidateCursorRects(for: self)
        }
        encoder.setRenderPipelineState(pipeline)
        encoder.setVertexBytes(&size, length: MemoryLayout.size(ofValue: size), index: 0)
        encoder.setFragmentTexture(texture, index: 0)
        encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        encoder.endEncoding()
        buffer.present(drawable)
        buffer.commit()
    }

    /// The Mac's screen as it is now, one point for each of its pixels.
    func snapshot() -> NSBitmapImageRep? {
        guard seen != 0, let image = NSBitmapImageRep(
            bitmapDataPlanes: nil, pixelsWide: picture.width, pixelsHigh: picture.height, bitsPerSample: 8,
            samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
            bytesPerRow: picture.width * 4, bitsPerPixel: 32), let data = image.bitmapData
        else { return nil }
        pixels.withUnsafeBufferPointer { data.update(from: $0.baseAddress!, count: picture.width * picture.height * 4) }
        return image
    }

    // MARK: Keyboard and mouse

    override var acceptsFirstResponder: Bool { true }

    /// The Mac draws the pointer itself.
    private static let noCursor = NSCursor(image: NSImage(size: NSSize(width: 16, height: 16)), hotSpot: .zero)
    override func resetCursorRects() {
        if emulator.configuration.freeMouse, emulator.session != nil {
            addCursorRect(place.intersection(bounds), cursor: Self.noCursor)
        }
    }
    /// Send the Mac's pointer to the place of an event. A point outside of the
    /// picture counts as the nearest one inside.
    private func point(_ e: NSEvent, _ h: OpaquePointer) {
        guard place.width > 0, place.height > 0 else { return }
        let at = convert(e.locationInWindow, from: nil)
        let x = (at.x - place.minX) / place.width * Double(picture.width)
        let y = (place.maxY - at.y) / place.height * Double(picture.height)
        fridge_point(
            h, Int32(min(max(x, 0), Double(picture.width - 1))), Int32(min(max(y, 0), Double(picture.height - 1))))
    }
    private func isInside(_ e: NSEvent) -> Bool {
        e.window === window && place.contains(convert(e.locationInWindow, from: nil))
    }

    func capture() {
        guard !captured, emulator.session != nil else { return }
        captured = true
        CGAssociateMouseAndMouseCursorPosition(0)
        NSCursor.hide()
        captureChanged(true)
    }
    func release() {
        if let s = emulator.session { fridge_release_keys(s.handle) }
        pressed = false
        guard captured else { return }
        captured = false
        CGAssociateMouseAndMouseCursorPosition(1)
        NSCursor.unhide()
        captureChanged(false)
    }

    /// Returns whether the event was for the Mac.
    private func handle(_ e: NSEvent) -> Bool {
        guard let window, window.isKeyWindow, window.attachedSheet == nil, let h = emulator.session?.handle
        else { return false }
        let free = emulator.configuration.freeMouse
        if free && captured { release() } // the setting was just changed
        // Control and Command together are for this app.
        let ours = e.modifierFlags.contains([.control, .command])
        switch e.type {
        case .keyDown where Int(e.keyCode) == kVK_F12:
            release()
            openSettings()
            return true
        case .keyDown:
            if ours { return false }
            // Before a click captures the mouse, Command shortcuts belong to
            // this app as well.
            if !free && !captured && e.modifierFlags.contains(.command) { return false }
            if !e.isARepeat { fridge_key(h, Self.macKey(e.keyCode), true) }
            return true
        case .keyUp:
            fridge_key(h, Self.macKey(e.keyCode), false)
            return captured || free
        case .flagsChanged:
            let flags = e.modifierFlags
            if captured && flags.contains([.control, .option]) {
                release()
                return true
            }
            let down: Bool
            switch Int(e.keyCode) {
            case kVK_Shift, kVK_RightShift: down = flags.contains(.shift)
            case kVK_Option, kVK_RightOption: down = flags.contains(.option)
            case kVK_CapsLock: down = flags.contains(.capsLock) // the Mac's key locks down
            case kVK_Control, kVK_RightControl: down = flags.contains(.control)
            case kVK_Command, kVK_RightCommand: down = flags.contains(.command) && (captured || free)
            default: return false
            }
            fridge_key(h, Self.macKey(e.keyCode), down)
            return captured || free
        case .mouseMoved, .leftMouseDragged:
            if free {
                guard pressed || isInside(e) else { return false }
                point(e, h)
                return pressed // the window still has to change the cursor
            }
            guard captured else { return false }
            let speed = emulator.configuration.mouseSpeed
            let x = rest.x + e.deltaX * speed
            let y = rest.y + e.deltaY * speed
            rest = CGPoint(x: x - x.rounded(.towardZero), y: y - y.rounded(.towardZero))
            if abs(x) >= 1 || abs(y) >= 1 { fridge_mouse(h, Int32(x), Int32(y)) }
            return true
        case .leftMouseDown where free:
            guard isInside(e) else { return false }
            window.makeFirstResponder(self)
            point(e, h)
            pressed = true
            fridge_button(h, true)
            return true
        case .leftMouseUp where free:
            guard pressed else { return false }
            pressed = false
            point(e, h)
            fridge_button(h, false)
            return true
        case .leftMouseDown:
            if captured {
                fridge_button(h, true)
                return true
            }
            if e.window === window, bounds.contains(convert(e.locationInWindow, from: nil)) {
                window.makeFirstResponder(self)
                capture()
                return true
            }
            return false
        case .leftMouseUp:
            guard captured else { return false }
            fridge_button(h, false)
            return true
        default:
            return false
        }
    }
    /// Host key codes are already Mac key codes, apart from right-hand
    /// modifiers and the extra key of ISO keyboards.
    private static func macKey(_ code: UInt16) -> UInt8 {
        switch Int(code) {
        case kVK_RightCommand: return UInt8(kVK_Command)
        case kVK_RightShift: return UInt8(kVK_Shift)
        case kVK_RightControl: return UInt8(kVK_Control)
        case kVK_RightOption: return UInt8(kVK_Option)
        case kVK_ISO_Section: return UInt8(kVK_ANSI_Grave)
        default: return UInt8(truncatingIfNeeded: code)
        }
    }

    // MARK: Dropping disks

    private func files(_ info: NSDraggingInfo) -> [URL] {
        let options: [NSPasteboard.ReadingOptionKey: Any] = [.urlReadingFileURLsOnly: true]
        return info.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: options) as? [URL] ?? []
    }
    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        files(sender).isEmpty ? [] : .copy
    }
    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        let list = files(sender)
        // The first empty drive, or else wait for the first drive.
        for url in list {
            // Larger than any floppy
            let size = (try? url.resourceValues(forKeys: [.fileSizeKey]))?.fileSize ?? 0
            if size > 4 << 20, emulator.running?.hasCD == true {
                emulator.insertCD(url)
                continue
            }
            let drives = 0..<(emulator.running?.floppyDrives ?? 1)
            emulator.insert(url, drive: drives.first { emulator.disks[$0] == nil } ?? 0)
        }
        return !list.isEmpty
    }
}
