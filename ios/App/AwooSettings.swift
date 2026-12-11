import Foundation
import SwiftUI

public enum AwooLangMode: String, CaseIterable, Codable, Identifiable, Sendable {
    case ruEn = "ru_en"
    case ru = "ru"
    case en = "en"

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .ruEn:
            return "RU + EN (авто)"
        case .ru:
            return "Только русский (RU)"
        case .en:
            return "Только английский (EN)"
        }
    }
}

public struct DictationHistoryItem: Identifiable, Codable, Equatable, Sendable {
    public let id: UUID
    public let text: String
    public let timestamp: Date
    public let lang: String?

    public init(id: UUID = UUID(), text: String, timestamp: Date = Date(), lang: String? = nil) {
        self.id = id
        self.text = text
        self.timestamp = timestamp
        self.lang = lang
    }
}

@MainActor
public final class AwooSettings: ObservableObject {
    public static let defaultReplacementsTemplate = """
    # Личный словарь автозамен awoo
    # Формат: "что заменить" = "на что заменить"

    [replacements]
    # "тайни аср" = "tinyasr"
    # "апи" = "API"
    # "гитхаб" = "GitHub"
    """

    private enum Keys {
        static let mascot = "awoo.mascot"
        static let langMode = "awoo.langMode"
        static let autoStopEnabled = "awoo.autoStopEnabled"
        static let autoStopSilenceSeconds = "awoo.autoStopSilenceSeconds"
        static let stripTrailingPeriod = "awoo.stripTrailingPeriod"
        static let stripTrailingEllipsis = "awoo.stripTrailingEllipsis"
        static let hapticsEnabled = "awoo.hapticsEnabled"
        static let replacementsToml = "awoo.replacementsToml"
        static let lastDetectedLang = "awoo.lastDetectedLang"
        static let history = "awoo.history"
    }

    private let defaults: UserDefaults

    @Published public var mascot: AwooMascot {
        didSet { defaults.set(mascot.rawValue, forKey: Keys.mascot) }
    }

    @Published public var langMode: AwooLangMode {
        didSet { defaults.set(langMode.rawValue, forKey: Keys.langMode) }
    }

    @Published public var autoStopEnabled: Bool {
        didSet { defaults.set(autoStopEnabled, forKey: Keys.autoStopEnabled) }
    }

    @Published public var autoStopSilenceSeconds: Double {
        didSet {
            let clamped = min(max(autoStopSilenceSeconds, 0.7), 3.5)
            if clamped != autoStopSilenceSeconds {
                autoStopSilenceSeconds = clamped
                return
            }
            defaults.set(clamped, forKey: Keys.autoStopSilenceSeconds)
        }
    }

    @Published public var stripTrailingPeriod: Bool {
        didSet { defaults.set(stripTrailingPeriod, forKey: Keys.stripTrailingPeriod) }
    }

    @Published public var stripTrailingEllipsis: Bool {
        didSet { defaults.set(stripTrailingEllipsis, forKey: Keys.stripTrailingEllipsis) }
    }

    @Published public var hapticsEnabled: Bool {
        didSet { defaults.set(hapticsEnabled, forKey: Keys.hapticsEnabled) }
    }

    @Published public var replacementsToml: String {
        didSet { defaults.set(replacementsToml, forKey: Keys.replacementsToml) }
    }

    @Published public var lastDetectedLang: String? {
        didSet { defaults.set(lastDetectedLang, forKey: Keys.lastDetectedLang) }
    }

    @Published public private(set) var history: [DictationHistoryItem]

    public init(defaults: UserDefaults = .standard) {
        self.defaults = defaults

        let rawMascot = defaults.string(forKey: Keys.mascot) ?? AwooMascot.fox.rawValue
        self.mascot = AwooMascot(rawValue: rawMascot) ?? .fox

        let rawLang = defaults.string(forKey: Keys.langMode) ?? AwooLangMode.ruEn.rawValue
        self.langMode = AwooLangMode(rawValue: rawLang) ?? .ruEn

        self.autoStopEnabled = defaults.object(forKey: Keys.autoStopEnabled) as? Bool ?? true
        let savedSilence = defaults.object(forKey: Keys.autoStopSilenceSeconds) as? Double ?? 1.4
        self.autoStopSilenceSeconds = min(max(savedSilence, 0.7), 3.5)

        self.stripTrailingPeriod = defaults.object(forKey: Keys.stripTrailingPeriod) as? Bool ?? true
        self.stripTrailingEllipsis = defaults.object(forKey: Keys.stripTrailingEllipsis) as? Bool ?? true
        self.hapticsEnabled = defaults.object(forKey: Keys.hapticsEnabled) as? Bool ?? true

        self.replacementsToml = defaults.string(forKey: Keys.replacementsToml) ?? Self.defaultReplacementsTemplate
        self.lastDetectedLang = defaults.string(forKey: Keys.lastDetectedLang)

        if let data = defaults.data(forKey: Keys.history),
           let decoded = try? JSONDecoder().decode([DictationHistoryItem].self, from: data) {
            self.history = decoded
        } else {
            self.history = []
        }
    }

    public func addHistory(text: String, lang: String?) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }

        var updated = history
        if updated.first?.text == trimmed {
            updated.removeFirst()
        }
        updated.insert(DictationHistoryItem(text: trimmed, timestamp: Date(), lang: lang), at: 0)
        if updated.count > 30 {
            updated = Array(updated.prefix(30))
        }
        history = updated
        saveHistory()
    }

    public func clearHistory() {
        history = []
        defaults.removeObject(forKey: Keys.history)
    }

    public func resetReplacementsTemplate() {
        replacementsToml = Self.defaultReplacementsTemplate
    }

    private func saveHistory() {
        if let encoded = try? JSONEncoder().encode(history) {
            defaults.set(encoded, forKey: Keys.history)
        }
    }
}
