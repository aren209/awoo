import ActivityKit
import Foundation

public enum AwooDictationPhase: String, Codable, Hashable, Sendable {
    case listening
    case speaking
    case processing
    case done
    case error

    public var title: String {
        switch self {
        case .listening:
            return "Слушаю..."
        case .speaking:
            return "Диктовка"
        case .processing:
            return "Распознаю..."
        case .done:
            return "Готово!"
        case .error:
            return "Ошибка"
        }
    }

    public var isActive: Bool {
        switch self {
        case .listening, .speaking, .processing:
            return true
        case .done, .error:
            return false
        }
    }
}

public enum AwooMascot: String, CaseIterable, Codable, Hashable, Identifiable, Sendable {
    case fox
    case cheetah
    case dog
    case bear
    case capybara
    case piglet
    case cat
    case panda

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .fox:
            return "awoo"
        case .cheetah:
            return "Чита"
        case .dog:
            return "Пёсик"
        case .bear:
            return "Медвежонок"
        case .capybara:
            return "Капибара"
        case .piglet:
            return "Поросёнок"
        case .cat:
            return "Котёнок"
        case .panda:
            return "Панда"
        }
    }

    public var idleImageName: String {
        "\(rawValue)_idle"
    }

    public func imageName(for phase: AwooDictationPhase) -> String {
        switch phase {
        case .listening:
            return "\(rawValue)_listen"
        case .speaking:
            // Only fox ships with howl_peak.png; other mascots use listen.png while speaking.
            return self == .fox ? "fox_howl_peak" : "\(rawValue)_listen"
        case .processing:
            return "\(rawValue)_think"
        case .done:
            return "\(rawValue)_happy"
        case .error:
            return "\(rawValue)_sleep"
        }
    }
}

public struct AwooLiveActivityAttributes: ActivityAttributes {
    public struct ContentState: Codable, Hashable {
        public var phase: AwooDictationPhase
        public var previewText: String
        public var level: Double
        public var statusNote: String

        public init(
            phase: AwooDictationPhase,
            previewText: String = "",
            level: Double = 0.0,
            statusNote: String = ""
        ) {
            self.phase = phase
            self.previewText = previewText
            self.level = level
            self.statusNote = statusNote
        }
    }

    public var mascotRaw: String
    public var startedAt: Date

    public var mascot: AwooMascot {
        AwooMascot(rawValue: mascotRaw) ?? .fox
    }

    public init(mascot: AwooMascot, startedAt: Date = Date()) {
        self.mascotRaw = mascot.rawValue
        self.startedAt = startedAt
    }
}
