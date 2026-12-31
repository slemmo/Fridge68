import AVFoundation
import CFridge

/// The microphone of this Mac, connected to the sound input of the emulated one
/// for as long as this exists. Has to be closed before the session ends.
final class MicrophoneFeed: NSObject, AVCaptureAudioDataOutputSampleBufferDelegate {
    private let capture = AVCaptureSession()
    private let queue = DispatchQueue(label: "microphone")
    /// Sound comes from another thread.
    private let lock = NSLock()
    private var handle: OpaquePointer?

    @MainActor
    init(_ session: Session, failed: @escaping @MainActor (String) -> Void) {
        handle = session.handle
        super.init()
        // The answer to the first question can take a while.
        Task { [weak self] in
            let allowed = await AVCaptureDevice.requestAccess(for: .audio)
            guard let self else { return }
            guard allowed else {
                failed("macOS does not let Fridge68 use the microphone. You can change that in System Settings, under Privacy & Security.")
                return
            }
            if !self.begin() { failed("The microphone could not be used.") }
        }
    }
    /// Pulls the plug.
    func close() {
        lock.lock()
        if let handle { fridge_sound_in(handle, nil, 0) }
        handle = nil
        lock.unlock()
        queue.async { [capture] in capture.stopRunning() }
    }

    private func begin() -> Bool {
        guard let device = AVCaptureDevice.default(for: .audio), let input = try? AVCaptureDeviceInput(device: device),
            capture.canAddInput(input)
        else { return false }
        let output = AVCaptureAudioDataOutput()
        output.audioSettings = [
            AVFormatIDKey: kAudioFormatLinearPCM, AVSampleRateKey: 48_000, AVNumberOfChannelsKey: 1,
            AVLinearPCMBitDepthKey: 16, AVLinearPCMIsFloatKey: false, AVLinearPCMIsBigEndianKey: false,
            AVLinearPCMIsNonInterleaved: false,
        ]
        output.setSampleBufferDelegate(self, queue: queue)
        guard capture.canAddOutput(output) else { return false }
        capture.beginConfiguration()
        capture.addInput(input)
        capture.addOutput(output)
        capture.commitConfiguration()
        queue.async { [capture] in capture.startRunning() } // takes a moment
        return true
    }
    func captureOutput(_: AVCaptureOutput, didOutput sample: CMSampleBuffer, from _: AVCaptureConnection) {
        guard let block = CMSampleBufferGetDataBuffer(sample) else { return }
        var samples = [Int16](repeating: 0, count: CMBlockBufferGetDataLength(block) / 2)
        let bytes = samples.count * 2
        let copied = samples.withUnsafeMutableBytes { room in
            room.baseAddress.map { CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: bytes, destination: $0) }
        }
        guard copied == noErr else { return }
        lock.lock()
        defer { lock.unlock() }
        if let handle { fridge_sound_in(handle, samples, samples.count) }
    }
}
