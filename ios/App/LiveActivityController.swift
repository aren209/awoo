import ActivityKit
import Foundation

@MainActor
public final class LiveActivityController {
    private var activity: Activity<AwooLiveActivityAttributes>?
    private var lastUpdateAt: Date = .distantPast
    private var lastPhase: AwooDictationPhase?
    private var dismissTask: Task<Void, Never>?

    public init() {}

    public func start(mascot: AwooMascot, statusNote: String = "Говорите...") {
        dismissTask?.cancel()
        dismissTask = nil

        for existing in Activity<AwooLiveActivityAttributes>.activities {
            Task {
                await existing.end(nil, dismissalPolicy: .immediate)
            }
        }
        activity = nil

        guard ActivityAuthorizationInfo().areActivitiesEnabled else {
            return
        }

        let attributes = AwooLiveActivityAttributes(mascot: mascot, startedAt: Date())
        let state = AwooLiveActivityAttributes.ContentState(
            phase: .listening,
            previewText: "",
            level: 0.15,
            statusNote: statusNote
        )

        do {
            activity = try Activity.request(
                attributes: attributes,
                content: ActivityContent(state: state, staleDate: nil),
                pushType: nil
            )
            lastUpdateAt = Date()
            lastPhase = .listening
        } catch {
            activity = nil
        }
    }

    public func update(
        phase: AwooDictationPhase,
        previewText: String,
        level: Double,
        statusNote: String = "",
        force: Bool = false
    ) {
        guard let activity else { return }

        let now = Date()
        if !force && phase == lastPhase && now.timeIntervalSince(lastUpdateAt) < 0.35 {
            return
        }

        lastUpdateAt = now
        lastPhase = phase

        let trimmed = Self.truncatePreview(previewText)
        let state = AwooLiveActivityAttributes.ContentState(
            phase: phase,
            previewText: trimmed,
            level: level,
            statusNote: statusNote
        )

        Task {
            await activity.update(ActivityContent(state: state, staleDate: nil))
        }
    }

    public func finishAndDismiss(
        phase: AwooDictationPhase,
        previewText: String,
        statusNote: String,
        delaySeconds: Double = 1.6
    ) {
        dismissTask?.cancel()
        let active = activity
        if let active {
            let trimmed = Self.truncatePreview(previewText)
            let state = AwooLiveActivityAttributes.ContentState(
                phase: phase,
                previewText: trimmed,
                level: 0.0,
                statusNote: statusNote
            )
            dismissTask = Task { [weak self] in
                await active.update(ActivityContent(state: state, staleDate: nil))
                try? await Task.sleep(nanoseconds: UInt64(max(0.2, delaySeconds) * 1_000_000_000))
                guard !Task.isCancelled else { return }
                await active.end(nil, dismissalPolicy: .immediate)
                await MainActor.run {
                    if self?.activity?.id == active.id {
                        self?.activity = nil
                    }
                }
            }
        }
        lastPhase = nil
        lastUpdateAt = .distantPast
    }

    public func endImmediately() async {
        dismissTask?.cancel()
        dismissTask = nil
        if let activity {
            await activity.end(nil, dismissalPolicy: .immediate)
            self.activity = nil
        }
        for existing in Activity<AwooLiveActivityAttributes>.activities {
            await existing.end(nil, dismissalPolicy: .immediate)
        }
        lastPhase = nil
        lastUpdateAt = .distantPast
    }

    private static func truncatePreview(_ text: String) -> String {
        let clean = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard clean.count > 120 else { return clean }
        return "..." + clean.suffix(117)
    }
}
