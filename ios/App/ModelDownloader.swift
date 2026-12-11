import Foundation

enum ModelDownloaderError: LocalizedError {
    case alreadyDownloading
    case badServerStatus(Int)
    case gunzipFailed(String)

    var errorDescription: String? {
        switch self {
        case .alreadyDownloading:
            return "Загрузка моделей уже выполняется"
        case .badServerStatus(let code):
            return "Ошибка загрузки моделей (HTTP \(code))"
        case .gunzipFailed(let msg):
            return "Не удалось распаковать модель: \(msg)"
        }
    }
}

private struct ModelFileSpec {
    let fileName: String
    let label: String
    let url: URL
}

@MainActor
public final class ModelDownloader: ObservableObject {
    public static let asrFileName = "en-ru-uk.tzf"
    public static let vadFileName = "silero_vad.onnx"

    private static let specs: [ModelFileSpec] = [
        ModelFileSpec(
            fileName: asrFileName,
            label: "Модель речи (en-ru-uk.tzf)",
            url: URL(string: "https://raw.githubusercontent.com/dkaraush/tinyasr/main/models/en-ru-uk.tzf.gz")!
        ),
        ModelFileSpec(
            fileName: vadFileName,
            label: "Детектор речи (silero_vad.onnx)",
            url: URL(string: "https://raw.githubusercontent.com/dkaraush/tinyasr/main/models/silero_vad.onnx.gz")!
        ),
    ]

    @Published public private(set) var isDownloading = false
    @Published public private(set) var progress: Double = 0.0
    @Published public private(set) var statusText = ""
    @Published public private(set) var errorMessage: String?
    @Published public private(set) var modelsReady = false

    public let modelsDirectory: URL

    public init() {
        let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        self.modelsDirectory = appSupport.appendingPathComponent("Dictator/models", isDirectory: true)
        refreshStatus()
    }

    public func refreshStatus() {
        modelsReady = Self.specs.allSatisfy { spec in
            let path = modelsDirectory.appendingPathComponent(spec.fileName).path
            guard let attrs = try? FileManager.default.attributesOfItem(atPath: path),
                  let size = attrs[.size] as? NSNumber else {
                return false
            }
            return size.int64Value > 0
        }
    }

    public func ensureModelsDownloaded() async throws {
        refreshStatus()
        if modelsReady {
            return
        }
        if isDownloading {
            throw ModelDownloaderError.alreadyDownloading
        }

        isDownloading = true
        errorMessage = nil
        progress = 0.0

        defer {
            isDownloading = false
            refreshStatus()
        }

        do {
            try FileManager.default.createDirectory(at: modelsDirectory, withIntermediateDirectories: true)

            let pending = Self.specs.filter { spec in
                let path = modelsDirectory.appendingPathComponent(spec.fileName).path
                guard let attrs = try? FileManager.default.attributesOfItem(atPath: path),
                      let size = attrs[.size] as? NSNumber else {
                    return true
                }
                return size.int64Value == 0
            }

            let totalSteps = max(1, pending.count)
            for (index, spec) in pending.enumerated() {
                statusText = "Скачиваю \(spec.label)..."
                let tempGzURL = try await downloadFile(from: spec.url) { fraction in
                    Task { @MainActor in
                        let base = Double(index) / Double(totalSteps)
                        let slice = (fraction * 0.9) / Double(totalSteps)
                        self.progress = min(1.0, base + slice)
                    }
                }
                defer { try? FileManager.default.removeItem(at: tempGzURL) }

                statusText = "Распаковываю \(spec.label)..."
                let destination = modelsDirectory.appendingPathComponent(spec.fileName)
                try await Task.detached(priority: .userInitiated) {
                    var errPtr: UnsafeMutablePointer<CChar>?
                    let rc = tempGzURL.path.withCString { srcPtr in
                        destination.path.withCString { dstPtr in
                            awoo_gunzip_file(srcPtr, dstPtr, &errPtr)
                        }
                    }
                    if rc != 0 {
                        let msg: String
                        if let errPtr {
                            msg = String(cString: errPtr)
                            awoo_string_free(errPtr)
                        } else {
                            msg = "unknown error"
                        }
                        throw ModelDownloaderError.gunzipFailed(msg)
                    }
                }.value

                progress = Double(index + 1) / Double(totalSteps)
            }

            statusText = "Модели готовы"
            progress = 1.0
        } catch {
            errorMessage = error.localizedDescription
            statusText = "Ошибка загрузки"
            throw error
        }
    }

    public func deleteModels() {
        for spec in Self.specs {
            let fileURL = modelsDirectory.appendingPathComponent(spec.fileName)
            try? FileManager.default.removeItem(at: fileURL)
        }
        progress = 0.0
        statusText = ""
        errorMessage = nil
        refreshStatus()
    }

    private func downloadFile(from url: URL, onProgress: @escaping @Sendable (Double) -> Void) async throws -> URL {
        try await withCheckedThrowingContinuation { continuation in
            let delegate = StreamingDownloadDelegate(onProgress: onProgress, continuation: continuation)
            let session = URLSession(configuration: .default, delegate: delegate, delegateQueue: nil)
            delegate.session = session
            let task = session.downloadTask(with: url)
            task.resume()
        }
    }
}

private final class StreamingDownloadDelegate: NSObject, URLSessionDownloadDelegate, @unchecked Sendable {
    private let onProgress: @Sendable (Double) -> Void
    private var continuation: CheckedContinuation<URL, Error>?
    private let lock = NSLock()
    var session: URLSession?

    init(
        onProgress: @escaping @Sendable (Double) -> Void,
        continuation: CheckedContinuation<URL, Error>
    ) {
        self.onProgress = onProgress
        self.continuation = continuation
    }

    private func complete(with result: Result<URL, Error>) {
        lock.lock()
        let cont = continuation
        continuation = nil
        let activeSession = session
        session = nil
        lock.unlock()

        activeSession?.finishTasksAndInvalidate()
        switch result {
        case .success(let url):
            cont?.resume(returning: url)
        case .failure(let error):
            cont?.resume(throwing: error)
        }
    }

    func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didWriteData bytesWritten: Int64,
        totalBytesWritten: Int64,
        totalBytesExpectedToWrite: Int64
    ) {
        if totalBytesExpectedToWrite > 0 {
            let fraction = Double(totalBytesWritten) / Double(totalBytesExpectedToWrite)
            onProgress(min(max(fraction, 0.0), 1.0))
        }
    }

    func urlSession(_ session: URLSession, downloadTask: URLSessionDownloadTask, didFinishDownloadingTo location: URL) {
        if let http = downloadTask.response as? HTTPURLResponse, !(200...299).contains(http.statusCode) {
            complete(with: .failure(ModelDownloaderError.badServerStatus(http.statusCode)))
            return
        }

        let stableTemp = FileManager.default.temporaryDirectory
            .appendingPathComponent("awoo-download-\(UUID().uuidString).gz")
        do {
            if FileManager.default.fileExists(atPath: stableTemp.path) {
                try FileManager.default.removeItem(at: stableTemp)
            }
            try FileManager.default.moveItem(at: location, to: stableTemp)
            complete(with: .success(stableTemp))
        } catch {
            complete(with: .failure(error))
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        if let error {
            complete(with: .failure(error))
        }
    }
}
