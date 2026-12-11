import AppIntents
import Foundation

public struct StopDictationIntent: LiveActivityIntent {
    public static var title: LocalizedStringResource = "Остановить диктовку"
    public static var openAppWhenRun: Bool = false

    public init() {}

    public func perform() async throws -> some IntentResult {
        #if !AWOO_WIDGET_EXTENSION
        await DictationCoordinator.shared.requestStop()
        #endif
        return .result()
    }
}

public struct CancelDictationIntent: LiveActivityIntent {
    public static var title: LocalizedStringResource = "Отменить диктовку"
    public static var openAppWhenRun: Bool = false

    public init() {}

    public func perform() async throws -> some IntentResult {
        #if !AWOO_WIDGET_EXTENSION
        await DictationCoordinator.shared.requestCancel()
        #endif
        return .result()
    }
}
