import AVFoundation
import CFridge

/// The video input of a running Mac. Pictures come from other threads, so it
/// has to be closed before the session ends.
final class VideoPort {
    private let lock = NSLock()
    private var handle: OpaquePointer?

    init(_ session: Session) { handle = session.handle }
    func close() {
        lock.lock()
        handle = nil
        lock.unlock()
    }
    /// `fill` cuts off what is not 4:3, instead of adding black bars.
    fileprivate func send(_ buffer: CVPixelBuffer, fill: Bool) {
        CVPixelBufferLockBaseAddress(buffer, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
        guard let pixels = CVPixelBufferGetBaseAddress(buffer) else { return }
        lock.lock()
        defer { lock.unlock() }
        guard let handle else { return }
        fridge_video(
            handle, pixels.assumingMemoryBound(to: UInt8.self), UInt32(CVPixelBufferGetWidth(buffer)),
            UInt32(CVPixelBufferGetHeight(buffer)), CVPixelBufferGetBytesPerRow(buffer), fill)
    }
}

/// Sends pictures to a video input for as long as it exists.
protocol VideoFeed: AnyObject {}

private let pixelFormat = [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA]

/// The camera of this Mac, cut to the shape of a television.
final class CameraFeed: NSObject, VideoFeed, AVCaptureVideoDataOutputSampleBufferDelegate {
    private let port: VideoPort
    private let capture = AVCaptureSession()
    private let queue = DispatchQueue(label: "camera")

    struct Camera: Identifiable {
        let id: String
        let name: String
    }
    static var cameras: [Camera] {
        AVCaptureDevice.DiscoverySession(
            deviceTypes: [.builtInWideAngleCamera, .externalUnknown], mediaType: .video, position: .unspecified
        ).devices.map { Camera(id: $0.uniqueID, name: $0.localizedName) }
    }

    @MainActor
    init(port: VideoPort, camera: String?, failed: @escaping @MainActor (String) -> Void) {
        self.port = port
        super.init()
        // The answer to the first question can take a while.
        Task { [weak self] in
            let allowed = await AVCaptureDevice.requestAccess(for: .video)
            guard let self else { return }
            guard allowed else {
                failed("macOS does not let Fridge68 use the camera. You can change that in System Settings, under Privacy & Security.")
                return
            }
            if !self.begin(camera) { failed("The camera could not be used.") }
        }
    }
    deinit { capture.stopRunning() }

    private func begin(_ camera: String?) -> Bool {
        let device = camera.flatMap { AVCaptureDevice(uniqueID: $0) } ?? AVCaptureDevice.default(for: .video)
        guard let device, let input = try? AVCaptureDeviceInput(device: device), capture.canAddInput(input) else { return false }
        let output = AVCaptureVideoDataOutput()
        output.videoSettings = pixelFormat
        output.alwaysDiscardsLateVideoFrames = true
        output.setSampleBufferDelegate(self, queue: queue)
        guard capture.canAddOutput(output) else { return false }
        capture.beginConfiguration()
        if capture.canSetSessionPreset(.vga640x480) { capture.sessionPreset = .vga640x480 }
        capture.addInput(input)
        capture.addOutput(output)
        capture.commitConfiguration()
        queue.async { [capture] in capture.startRunning() } // takes a moment
        return true
    }
    func captureOutput(_: AVCaptureOutput, didOutput sample: CMSampleBuffer, from _: AVCaptureConnection) {
        if let buffer = CMSampleBufferGetImageBuffer(sample) { port.send(buffer, fill: true) }
    }
}

/// A movie file, over and over, with black bars if it has another shape.
final class MovieFeed: VideoFeed {
    private let player: AVQueuePlayer
    private let looper: AVPlayerLooper
    private let timer: DispatchSourceTimer

    init(port: VideoPort, path: String) {
        let item = AVPlayerItem(url: URL(fileURLWithPath: path))
        let player = AVQueuePlayer()
        player.isMuted = true
        looper = AVPlayerLooper(player: player, templateItem: item)
        self.player = player
        // Every round plays a copy of the item, which needs an output of its own.
        var outputs: [ObjectIdentifier: AVPlayerItemVideoOutput] = [:]
        timer = DispatchSource.makeTimerSource(queue: .main)
        timer.schedule(deadline: .now(), repeating: 1.0 / 30)
        timer.setEventHandler {
            guard let item = player.currentItem else { return }
            let output = outputs[ObjectIdentifier(item)] ?? {
                let new = AVPlayerItemVideoOutput(pixelBufferAttributes: pixelFormat)
                item.add(new)
                outputs[ObjectIdentifier(item)] = new
                return new
            }()
            let time = item.currentTime()
            if output.hasNewPixelBuffer(forItemTime: time),
                let buffer = output.copyPixelBuffer(forItemTime: time, itemTimeForDisplay: nil) {
                port.send(buffer, fill: false)
            }
        }
        timer.resume()
        player.play()
    }
    deinit {
        timer.cancel()
        player.pause()
    }
}
