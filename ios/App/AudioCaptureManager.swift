import AVFoundation
import Foundation

enum AudioCaptureError: LocalizedError {
    case permissionDenied
    case unavailableInputFormat
    case converterCreationFailed

    var errorDescription: String? {
        switch self {
        case .permissionDenied:
            return "Нет доступа к микрофону. Разрешите его в Настройках iPhone."
        case .unavailableInputFormat:
            return "Микрофон сейчас недоступен"
        case .converterCreationFailed:
            return "Не удалось настроить преобразование аудио 16 кГц"
        }
    }
}

final class AudioCaptureManager {
    private let sampleQueue = DispatchQueue(label: "com.aren209.awoo.audio", qos: .userInitiated)
    private var engine: AVAudioEngine?
    private var accumulator: [Float] = []
    private var onBatch: (([Float], Double) -> Void)?

    private let batchSampleCount = 1600 // ~100 ms at 16 kHz

    static var hasMicrophonePermission: Bool {
        AVAudioApplication.shared.recordPermission == .granted
    }

    static func requestMicrophonePermission() async -> Bool {
        if AVAudioApplication.shared.recordPermission == .granted {
            return true
        }
        return await withCheckedContinuation { continuation in
            AVAudioApplication.requestRecordPermission { granted in
                continuation.resume(returning: granted)
            }
        }
    }

    func start(onBatch: @escaping ([Float], Double) -> Void) throws {
        stopSilently()

        let session = AVAudioSession.sharedInstance()
        #if compiler(>=6.2)
        let categoryOptions: AVAudioSession.CategoryOptions = [.defaultToSpeaker, .allowBluetoothHFP, .mixWithOthers]
        #else
        let categoryOptions: AVAudioSession.CategoryOptions = [.defaultToSpeaker, .allowBluetooth, .mixWithOthers]
        #endif
        try session.setCategory(
            .playAndRecord,
            mode: .measurement,
            options: categoryOptions
        )
        try session.setPreferredSampleRate(16_000)
        try session.setActive(true, options: [])

        let engine = AVAudioEngine()
        let inputNode = engine.inputNode
        let inputFormat = inputNode.outputFormat(forBus: 0)
        guard inputFormat.sampleRate > 0, inputFormat.channelCount > 0 else {
            throw AudioCaptureError.unavailableInputFormat
        }

        guard let targetFormat = AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: 16_000,
            channels: 1,
            interleaved: false
        ) else {
            throw AudioCaptureError.converterCreationFailed
        }

        guard let converter = AVAudioConverter(from: inputFormat, to: targetFormat) else {
            throw AudioCaptureError.converterCreationFailed
        }

        sampleQueue.sync {
            self.accumulator.removeAll(keepingCapacity: true)
            self.onBatch = onBatch
        }

        let ratio = 16_000.0 / inputFormat.sampleRate
        inputNode.installTap(onBus: 0, bufferSize: 4096, format: inputFormat) { [weak self] buffer, _ in
            guard let self, buffer.frameLength > 0 else { return }

            let outCapacity = AVAudioFrameCount(
                max(512, Int(ceil(Double(buffer.frameLength) * ratio)) + 64)
            )
            guard let outBuffer = AVAudioPCMBuffer(
                pcmFormat: targetFormat,
                frameCapacity: outCapacity
            ) else {
                return
            }

            var provided = false
            var convError: NSError?
            let status = converter.convert(to: outBuffer, error: &convError) { _, outStatus in
                if provided {
                    outStatus.pointee = .noDataNow
                    return nil
                }
                provided = true
                outStatus.pointee = .haveData
                return buffer
            }

            guard status != .error,
                  convError == nil,
                  outBuffer.frameLength > 0,
                  let channelData = outBuffer.floatChannelData?[0] else {
                return
            }

            let count = Int(outBuffer.frameLength)
            let samples = Array(UnsafeBufferPointer(start: channelData, count: count))
            self.enqueueSamples(samples)
        }

        engine.prepare()
        try engine.start()
        self.engine = engine
    }

    func stop() -> [Float] {
        engine?.inputNode.removeTap(onBus: 0)
        engine?.stop()
        engine = nil
        try? AVAudioSession.sharedInstance().setActive(false, options: [.notifyOthersOnDeactivation])

        return sampleQueue.sync {
            let tail = accumulator
            accumulator.removeAll(keepingCapacity: false)
            onBatch = nil
            return tail
        }
    }

    private func stopSilently() {
        engine?.inputNode.removeTap(onBus: 0)
        engine?.stop()
        engine = nil
        sampleQueue.sync {
            accumulator.removeAll(keepingCapacity: false)
            onBatch = nil
        }
    }

    private func enqueueSamples(_ samples: [Float]) {
        sampleQueue.async { [weak self] in
            guard let self, let callback = self.onBatch else { return }
            self.accumulator.append(contentsOf: samples)
            guard self.accumulator.count >= self.batchSampleCount else { return }

            let batch = self.accumulator
            self.accumulator.removeAll(keepingCapacity: true)
            let level = Self.computeNormalizedLevel(batch)
            callback(batch, level)
        }
    }

    static func computeNormalizedLevel(_ samples: [Float]) -> Double {
        guard !samples.isEmpty else { return 0.0 }
        var sumSq: Double = 0.0
        for s in samples {
            let d = Double(s)
            sumSq += d * d
        }
        let rms = sqrt(sumSq / Double(samples.count))
        return min(max(rms * 8.5, 0.0), 1.0)
    }
}
