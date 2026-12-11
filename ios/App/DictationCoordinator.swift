import Foundation
import SwiftUI
import UIKit

public enum DictationError: LocalizedError {
    case modelsNotDownloaded
    case microphonePermissionDenied
    case alreadyRecording
    case cancelled
    case engineFailure(String)

    public var errorDescription: String? {
        switch self {
        case .modelsNotDownloaded:
            return "Откройте приложение awoo один раз, чтобы скачать оффлайн-модели (~40 МБ)."
        case .microphonePermissionDenied:
            return "Нет доступа к микрофону. Разрешите доступ в Настройках iPhone."
        case .alreadyRecording:
            return "Диктовка уже запущена"
        case .cancelled:
            return "Диктовка отменена"
        case .engineFailure(let msg):
            return msg
        }
    }
}

@MainActor
public final class DictationCoordinator: ObservableObject {
    public static let shared = DictationCoordinator()

    public let settings: AwooSettings
    public let downloader: ModelDownloader

    private let asr = RustAsrBridge()
    private let audio = AudioCaptureManager()
    private let liveActivity = LiveActivityController()

    @Published public private(set) var phase: AwooDictationPhase? = nil
    @Published public private(set) var liveText: String = ""
    @Published public private(set) var lastResult: String = ""
    @Published public private(set) var audioLevel: Double = 0.0
    @Published public private(set) var statusMessage: String = "Готово к диктовке"
    @Published public private(set) var isModelLoaded: Bool = false
    @Published public private(set) var isBusy: Bool = false
    @Published public private(set) var micPermissionGranted: Bool = AudioCaptureManager.hasMicrophonePermission

    private var activeSessionId: UUID?
    private var isFinalizing = false
    private var streamContinuation: AsyncStream<([Float], Double)>.Continuation?
    private var consumerTask: Task<Void, Never>?
    private var timeoutTask: Task<Void, Never>?
    private var sessionWaiters: [CheckedContinuation<Result<String, Error>, Never>] = []
    private var holdPressed = false

    private init() {
        self.settings = AwooSettings()
        self.downloader = ModelDownloader()
        self.lastResult = settings.history.first?.text ?? ""
        self.isModelLoaded = asr.isLoaded
    }

    public func refreshPermissionsAndModels() {
        micPermissionGranted = AudioCaptureManager.hasMicrophonePermission
        downloader.refreshStatus()
        isModelLoaded = asr.isLoaded
    }

    public func downloadModelsAndWarmUp() async {
        do {
            statusMessage = "Скачивание моделей..."
            try await downloader.ensureModelsDownloaded()
            statusMessage = "Загрузка нейросети..."
            try await ensureEngineLoaded()
            statusMessage = "Готово к диктовке"
        } catch {
            statusMessage = error.localizedDescription
        }
    }

    public func deleteModels() async {
        if phase != nil {
            await requestCancel()
        }
        await asr.unload()
        isModelLoaded = false
        downloader.deleteModels()
        statusMessage = "Модели удалены"
    }

    public func ensureEngineLoaded() async throws {
        downloader.refreshStatus()
        guard downloader.modelsReady else {
            throw DictationError.modelsNotDownloaded
        }
        if asr.isLoaded {
            isModelLoaded = true
            return
        }
        isBusy = true
        defer { isBusy = false }
        try await asr.load(modelsDir: downloader.modelsDirectory.path, threads: 4)
        isModelLoaded = true
    }

    // MARK: - App Intent Entry Points

    public func dictatePhraseForIntent() async throws -> String {
        if phase != nil {
            throw DictationError.alreadyRecording
        }
        let sessionId = try await beginSession(autoStop: true)
        return try await waitForSessionResult(sessionId: sessionId)
    }

    public func toggleDictation() async throws -> String {
        if phase == nil && !isFinalizing {
            _ = try await beginSession(autoStop: settings.autoStopEnabled)
            return ""
        }
        let res = await finishCurrentSession(cancelled: false)
        return try res.get()
    }

    // MARK: - In-App Hold & Tap Gestures

    public func startHoldDictation() {
        holdPressed = true
        guard phase == nil, !isFinalizing else { return }
        Task {
            do {
                _ = try await beginSession(autoStop: false)
                if !self.holdPressed {
                    _ = await self.finishCurrentSession(cancelled: false)
                }
            } catch {
                self.statusMessage = error.localizedDescription
            }
        }
    }

    public func endHoldDictation() {
        holdPressed = false
        guard phase != nil else { return }
        Task {
            _ = await finishCurrentSession(cancelled: false)
        }
    }

    public func toggleFromUI() {
        Task {
            do {
                _ = try await toggleDictation()
            } catch {
                self.statusMessage = error.localizedDescription
            }
        }
    }

    public func requestStop() async {
        guard phase != nil || isFinalizing else { return }
        _ = await finishCurrentSession(cancelled: false)
    }

    public func requestCancel() async {
        holdPressed = false
        guard phase != nil || isFinalizing else {
            await liveActivity.endImmediately()
            return
        }
        _ = await finishCurrentSession(cancelled: true)
    }

    public func copyToClipboard(_ text: String) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        UIPasteboard.general.string = trimmed
        triggerLightHaptic()
    }

    public func testDynamicIslandPreview() async {
        guard phase == nil, !isFinalizing else { return }
        liveActivity.start(mascot: settings.mascot, statusNote: "Демо Dynamic Island")
        try? await Task.sleep(nanoseconds: 900_000_000)
        liveActivity.update(
            phase: .speaking,
            previewText: "Привет! Это тестовый вой awoo в Dynamic Island",
            level: 0.82,
            statusNote: "Голос",
            force: true
        )
        try? await Task.sleep(nanoseconds: 1_200_000_000)
        liveActivity.update(
            phase: .processing,
            previewText: "Привет! Это тестовый вой awoo в Dynamic Island",
            level: 0.2,
            statusNote: "Обработка",
            force: true
        )
        try? await Task.sleep(nanoseconds: 700_000_000)
        liveActivity.finishAndDismiss(
            phase: .done,
            previewText: "Привет! Это тестовый вой awoo в Dynamic Island",
            statusNote: "Готово!",
            delaySeconds: 1.5
        )
    }

    // MARK: - Core Session Pipeline

    private func beginSession(autoStop: Bool) async throws -> UUID {
        downloader.refreshStatus()
        guard downloader.modelsReady else {
            liveActivity.start(mascot: settings.mascot, statusNote: "Нет моделей")
            liveActivity.finishAndDismiss(
                phase: .error,
                previewText: "",
                statusNote: "Скачайте модели в awoo",
                delaySeconds: 1.8
            )
            throw DictationError.modelsNotDownloaded
        }

        let granted = await AudioCaptureManager.requestMicrophonePermission()
        micPermissionGranted = granted
        guard granted else {
            throw DictationError.microphonePermissionDenied
        }

        // Start Live Activity right away to satisfy iOS 18 AudioRecordingIntent background rules.
        liveActivity.start(mascot: settings.mascot, statusNote: "Говорите...")
        phase = .listening
        liveText = ""
        audioLevel = 0.0
        statusMessage = "Слушаю..."
        triggerStartHaptic()

        do {
            try await ensureEngineLoaded()
            let startLang = settings.lastDetectedLang ?? ""
            try await asr.start(
                langMode: settings.langMode.rawValue,
                startLang: startLang,
                beam: 4,
                stripEllipsis: settings.stripTrailingEllipsis,
                stripPeriod: settings.stripTrailingPeriod,
                replacementsToml: settings.replacementsToml
            )
        } catch {
            phase = nil
            statusMessage = error.localizedDescription
            liveActivity.finishAndDismiss(
                phase: .error,
                previewText: "",
                statusNote: error.localizedDescription,
                delaySeconds: 1.8
            )
            throw error
        }

        let sessionId = UUID()
        activeSessionId = sessionId

        var capturedContinuation: AsyncStream<([Float], Double)>.Continuation?
        let stream = AsyncStream<([Float], Double)> { continuation in
            capturedContinuation = continuation
        }
        self.streamContinuation = capturedContinuation

        consumerTask = Task { [weak self] in
            guard let self else { return }
            for await (samples, level) in stream {
                guard !Task.isCancelled else { break }
                await self.processAudioBatch(samples, level: level, sessionId: sessionId, autoStop: autoStop)
            }
        }

        do {
            try audio.start { [weak self] samples, level in
                self?.streamContinuation?.yield((samples, level))
            }
        } catch {
            await abortFailedStart(error: error)
            throw error
        }

        timeoutTask?.cancel()
        timeoutTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: 90_000_000_000)
            guard !Task.isCancelled, let self else { return }
            if self.activeSessionId == sessionId {
                _ = await self.finishCurrentSession(cancelled: false)
            }
        }

        return sessionId
    }

    private func processAudioBatch(
        _ samples: [Float],
        level: Double,
        sessionId: UUID,
        autoStop: Bool
    ) async {
        guard activeSessionId == sessionId, !isFinalizing else { return }

        audioLevel = level
        do {
            let push = try await asr.pushAudio(samples)
            guard activeSessionId == sessionId, !isFinalizing else { return }

            if !push.partialText.isEmpty {
                liveText = push.partialText
            }
            let nextPhase: AwooDictationPhase = (push.speechProb >= 0.45 || level >= 0.14) ? .speaking : .listening
            phase = nextPhase
            liveActivity.update(
                phase: nextPhase,
                previewText: liveText,
                level: max(level, Double(push.speechProb)),
                statusNote: nextPhase == .speaking ? "Запись" : "Слушаю..."
            )

            if autoStop && push.heardSpeech {
                let thresholdMs = Float(settings.autoStopSilenceSeconds * 1000.0)
                let eouThresholdMs = max(650.0, thresholdMs * 0.6)
                if push.silenceMs >= thresholdMs || (push.eouTriggered && push.silenceMs >= eouThresholdMs) {
                    _ = await finishCurrentSession(cancelled: false)
                }
            }
        } catch {
            statusMessage = error.localizedDescription
        }
    }

    private func finishCurrentSession(cancelled: Bool) async -> Result<String, Error> {
        if isFinalizing {
            return await withCheckedContinuation { continuation in
                sessionWaiters.append(continuation)
            }
        }
        guard activeSessionId != nil else {
            return .success(lastResult)
        }

        isFinalizing = true
        timeoutTask?.cancel()
        timeoutTask = nil

        let tailSamples = audio.stop()
        streamContinuation?.finish()
        streamContinuation = nil
        await consumerTask?.value
        consumerTask = nil

        let outcome: Result<String, Error>
        if cancelled {
            await asr.cancel()
            phase = nil
            audioLevel = 0.0
            statusMessage = "Отменено"
            triggerErrorHaptic()
            await liveActivity.endImmediately()
            outcome = .failure(DictationError.cancelled)
        } else {
            phase = .processing
            audioLevel = 0.0
            statusMessage = "Финализирую текст..."
            liveActivity.update(
                phase: .processing,
                previewText: liveText,
                level: 0.2,
                statusNote: "Обработка",
                force: true
            )

            do {
                if !tailSamples.isEmpty {
                    _ = try? await asr.pushAudio(tailSamples)
                }
                let finished = try await asr.finish()
                let text = finished.text.trimmingCharacters(in: .whitespacesAndNewlines)

                if let lang = finished.detectedLang, !lang.isEmpty {
                    settings.lastDetectedLang = lang
                }

                phase = nil
                if text.isEmpty {
                    statusMessage = "Речь не распознана"
                    triggerErrorHaptic()
                    liveActivity.finishAndDismiss(
                        phase: .error,
                        previewText: "",
                        statusNote: "Речь не распознана",
                        delaySeconds: 1.4
                    )
                } else {
                    lastResult = text
                    liveText = text
                    settings.addHistory(text: text, lang: finished.detectedLang)
                    UIPasteboard.general.string = text
                    statusMessage = "Скопировано в буфер"
                    triggerSuccessHaptic()
                    liveActivity.finishAndDismiss(
                        phase: .done,
                        previewText: text,
                        statusNote: "Готово!",
                        delaySeconds: 1.5
                    )
                }
                outcome = .success(text)
            } catch {
                phase = nil
                statusMessage = error.localizedDescription
                triggerErrorHaptic()
                liveActivity.finishAndDismiss(
                    phase: .error,
                    previewText: "",
                    statusNote: "Ошибка распознавания",
                    delaySeconds: 1.6
                )
                outcome = .failure(error)
            }
        }

        activeSessionId = nil
        isFinalizing = false

        let waiters = sessionWaiters
        sessionWaiters.removeAll()
        for waiter in waiters {
            waiter.resume(returning: outcome)
        }
        return outcome
    }

    private func waitForSessionResult(sessionId: UUID) async throws -> String {
        if activeSessionId != sessionId && !isFinalizing {
            return lastResult
        }
        let result: Result<String, Error> = await withCheckedContinuation { continuation in
            sessionWaiters.append(continuation)
        }
        return try result.get()
    }

    private func abortFailedStart(error: Error) async {
        timeoutTask?.cancel()
        timeoutTask = nil
        _ = audio.stop()
        streamContinuation?.finish()
        streamContinuation = nil
        await consumerTask?.value
        consumerTask = nil
        await asr.cancel()
        activeSessionId = nil
        phase = nil
        audioLevel = 0.0
        statusMessage = error.localizedDescription
        triggerErrorHaptic()
        liveActivity.finishAndDismiss(
            phase: .error,
            previewText: "",
            statusNote: error.localizedDescription,
            delaySeconds: 1.6
        )
    }

    // MARK: - Haptics

    private func triggerStartHaptic() {
        guard settings.hapticsEnabled else { return }
        let generator = UIImpactFeedbackGenerator(style: .medium)
        generator.impactOccurred()
    }

    private func triggerLightHaptic() {
        guard settings.hapticsEnabled else { return }
        let generator = UIImpactFeedbackGenerator(style: .light)
        generator.impactOccurred()
    }

    private func triggerSuccessHaptic() {
        guard settings.hapticsEnabled else { return }
        let generator = UINotificationFeedbackGenerator()
        generator.notificationOccurred(.success)
    }

    private func triggerErrorHaptic() {
        guard settings.hapticsEnabled else { return }
        let generator = UINotificationFeedbackGenerator()
        generator.notificationOccurred(.warning)
    }
}
