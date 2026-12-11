import Foundation

public struct RustPushSnapshot: Sendable {
    public let partialText: String
    public let speechProb: Float
    public let silenceMs: Float
    public let heardSpeech: Bool
    public let eouTriggered: Bool
}

public enum RustAsrError: LocalizedError {
    case loadFailed(String)
    case notLoaded
    case startFailed

    public var errorDescription: String? {
        switch self {
        case .loadFailed(let msg):
            return "Не удалось загрузить модели ASR: \(msg)"
        case .notLoaded:
            return "Движок распознавания не загружен"
        case .startFailed:
            return "Не удалось запустить сессию распознавания"
        }
    }
}

public final class RustAsrBridge: @unchecked Sendable {
    private let queue = DispatchQueue(label: "com.aren209.awoo.asr", qos: .userInitiated)
    private var engine: OpaquePointer?

    public init() {}

    deinit {
        if let engine {
            awoo_engine_destroy(engine)
        }
    }

    public var isLoaded: Bool {
        queue.sync { engine != nil }
    }

    public func load(modelsDir: String, threads: UInt32 = 4) async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            queue.async {
                if self.engine != nil {
                    continuation.resume()
                    return
                }
                var errPtr: UnsafeMutablePointer<CChar>?
                let ptr = modelsDir.withCString { dirPtr in
                    awoo_engine_create(dirPtr, threads, &errPtr)
                }
                if let ptr {
                    self.engine = ptr
                    continuation.resume()
                } else {
                    let message: String
                    if let errPtr {
                        message = String(cString: errPtr)
                        awoo_string_free(errPtr)
                    } else {
                        message = "unknown error"
                    }
                    continuation.resume(throwing: RustAsrError.loadFailed(message))
                }
            }
        }
    }

    public func start(
        langMode: String,
        startLang: String,
        beam: UInt32,
        stripEllipsis: Bool,
        stripPeriod: Bool,
        replacementsToml: String
    ) async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            queue.async {
                guard let engine = self.engine else {
                    continuation.resume(throwing: RustAsrError.notLoaded)
                    return
                }
                let rc = langMode.withCString { modePtr in
                    startLang.withCString { startPtr in
                        replacementsToml.withCString { tomlPtr in
                            awoo_engine_start(
                                engine,
                                modePtr,
                                startPtr,
                                beam,
                                stripEllipsis,
                                stripPeriod,
                                tomlPtr
                            )
                        }
                    }
                }
                if rc == 0 {
                    continuation.resume()
                } else {
                    continuation.resume(throwing: RustAsrError.startFailed)
                }
            }
        }
    }

    public func pushAudio(_ samples: [Float]) async throws -> RustPushSnapshot {
        try await withCheckedThrowingContinuation { continuation in
            queue.async {
                guard let engine = self.engine else {
                    continuation.resume(throwing: RustAsrError.notLoaded)
                    return
                }
                let res = samples.withUnsafeBufferPointer { buf in
                    awoo_engine_push_audio(engine, buf.baseAddress, buf.count)
                }
                defer { awoo_push_result_free(res) }
                let partial = res.partial_text.map { String(cString: $0) } ?? ""
                let snapshot = RustPushSnapshot(
                    partialText: partial,
                    speechProb: res.speech_prob,
                    silenceMs: res.silence_ms,
                    heardSpeech: res.heard_speech,
                    eouTriggered: res.eou_triggered
                )
                continuation.resume(returning: snapshot)
            }
        }
    }

    public func finish() async throws -> (text: String, lang: String?) {
        try await withCheckedThrowingContinuation { continuation in
            queue.async {
                guard let engine = self.engine else {
                    continuation.resume(throwing: RustAsrError.notLoaded)
                    return
                }
                let res = awoo_engine_finish(engine)
                defer { awoo_finish_result_free(res) }
                let text = res.text.map { String(cString: $0) } ?? ""
                let lang = res.detected_lang.map { String(cString: $0) }
                continuation.resume(returning: (text, lang))
            }
        }
    }

    public func cancel() async {
        await withCheckedContinuation { continuation in
            queue.async {
                if let engine = self.engine {
                    awoo_engine_cancel(engine)
                }
                continuation.resume()
            }
        }
    }

    public func unload() async {
        await withCheckedContinuation { continuation in
            queue.async {
                if let engine = self.engine {
                    awoo_engine_destroy(engine)
                    self.engine = nil
                }
                continuation.resume()
            }
        }
    }
}
