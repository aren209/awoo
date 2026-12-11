import AppIntents
import Foundation

@available(iOS 18.0, *)
public struct DictatePhraseIntent: AudioRecordingIntent {
    public static var title: LocalizedStringResource = "Диктовать фразу (автостоп)"
    public static var description = IntentDescription(
        "Запускает оффлайн-диктовку awoo в Dynamic Island, автоматически останавливается на паузе и возвращает распознанный текст."
    )
    public static var openAppWhenRun: Bool = false

    public init() {}

    public func perform() async throws -> some IntentResult & ReturnsValue<String> {
        let text = try await DictationCoordinator.shared.dictatePhraseForIntent()
        return .result(value: text)
    }
}

@available(iOS 18.0, *)
public struct ToggleDictationIntent: AudioRecordingIntent {
    public static var title: LocalizedStringResource = "Старт / стоп диктовки"
    public static var description = IntentDescription(
        "Запускает фоновую диктовку awoo в Dynamic Island или завершает текущую запись и возвращает текст."
    )
    public static var openAppWhenRun: Bool = false

    public init() {}

    public func perform() async throws -> some IntentResult & ReturnsValue<String> {
        let text = try await DictationCoordinator.shared.toggleDictation()
        return .result(value: text)
    }
}

public struct GetLastDictationIntent: AppIntent {
    public static var title: LocalizedStringResource = "Последняя диктовка"
    public static var description = IntentDescription("Возвращает последний распознанный текст из истории awoo.")
    public static var openAppWhenRun: Bool = false

    public init() {}

    public func perform() async throws -> some IntentResult & ReturnsValue<String> {
        let last = await MainActor.run {
            DictationCoordinator.shared.settings.history.first?.text ?? ""
        }
        return .result(value: last)
    }
}

@available(iOS 18.0, *)
public struct AwooShortcutsProvider: AppShortcutsProvider {
    public static var shortcutTileColor: ShortcutTileColor = .orange

    @AppShortcutsBuilder
    public static var appShortcuts: [AppShortcut] {
        AppShortcut(
            intent: DictatePhraseIntent(),
            phrases: [
                "Диктовать с \(.applicationName)",
                "Голосовая заметка в \(.applicationName)"
            ],
            shortTitle: "Диктовать (автостоп)",
            systemImageName: "mic.fill"
        )
        AppShortcut(
            intent: ToggleDictationIntent(),
            phrases: [
                "Переключить диктовку в \(.applicationName)"
            ],
            shortTitle: "Старт / стоп диктовки",
            systemImageName: "waveform.circle.fill"
        )
    }
}
