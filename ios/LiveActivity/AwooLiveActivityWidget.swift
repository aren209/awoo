import ActivityKit
import AppIntents
import SwiftUI
import WidgetKit

struct AwooLiveActivityWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: AwooLiveActivityAttributes.self) { context in
            LockScreenLiveActivityView(context: context)
                .activityBackgroundTint(Color.black.opacity(0.84))
                .activitySystemActionForegroundColor(Color(red: 1.0, green: 0.45, blue: 0.25))
        } dynamicIsland: { context in
            let mascot = context.attributes.mascot
            let state = context.state

            return DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    Image(mascot.imageName(for: state.phase))
                        .resizable()
                        .scaledToFit()
                        .frame(width: 44, height: 44)
                        .background(
                            RoundedRectangle(cornerRadius: 12, style: .continuous)
                                .fill(Color.white.opacity(0.08))
                        )
                }

                DynamicIslandExpandedRegion(.trailing) {
                    VStack(alignment: .trailing, spacing: 2) {
                        Text(state.phase.title)
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(phaseAccent(state.phase))

                        if state.phase == .listening || state.phase == .speaking {
                            Text(context.attributes.startedAt, style: .timer)
                                .font(.caption2.monospacedDigit())
                                .foregroundStyle(.secondary)
                        } else if !state.statusNote.isEmpty {
                            Text(state.statusNote)
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                        }
                    }
                    .padding(.top, 2)
                }

                DynamicIslandExpandedRegion(.bottom) {
                    VStack(alignment: .leading, spacing: 8) {
                        Text(displaySummary(for: state))
                            .font(.subheadline)
                            .foregroundStyle(.white)
                            .lineLimit(2)
                            .frame(maxWidth: .infinity, alignment: .leading)

                        if state.phase == .listening || state.phase == .speaking {
                            HStack(spacing: 8) {
                                Button(intent: StopDictationIntent()) {
                                    Label("Готово", systemImage: "checkmark.circle.fill")
                                        .font(.caption.weight(.semibold))
                                        .frame(maxWidth: .infinity)
                                }
                                .buttonStyle(.borderedProminent)
                                .tint(Color(red: 1.0, green: 0.45, blue: 0.25))

                                Button(intent: CancelDictationIntent()) {
                                    Label("Отмена", systemImage: "xmark")
                                        .font(.caption.weight(.semibold))
                                }
                                .buttonStyle(.bordered)
                                .tint(.gray)
                            }
                            .controlSize(.small)
                        }
                    }
                    .padding(.top, 4)
                }
            } compactLeading: {
                Image(mascot.imageName(for: state.phase))
                    .resizable()
                    .scaledToFit()
                    .frame(width: 24, height: 24)
                    .clipShape(Circle())
            } compactTrailing: {
                CompactTrailingIndicator(state: state)
            } minimal: {
                Image(mascot.imageName(for: state.phase))
                    .resizable()
                    .scaledToFit()
                    .frame(width: 22, height: 22)
                    .clipShape(Circle())
            }
            .keylineTint(phaseAccent(state.phase))
        }
    }
}

private struct LockScreenLiveActivityView: View {
    let context: ActivityViewContext<AwooLiveActivityAttributes>

    var body: some View {
        let mascot = context.attributes.mascot
        let state = context.state

        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 12) {
                Image(mascot.imageName(for: state.phase))
                    .resizable()
                    .scaledToFit()
                    .frame(width: 44, height: 44)
                    .background(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .fill(Color.white.opacity(0.08))
                    )

                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Text(mascot.displayName)
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(.white)
                        Text("• \(state.phase.title)")
                            .font(.caption.weight(.medium))
                            .foregroundStyle(phaseAccent(state.phase))
                    }

                    Text(displaySummary(for: state))
                        .font(.footnote)
                        .foregroundStyle(.white.opacity(0.88))
                        .lineLimit(2)
                }

                Spacer(minLength: 4)

                if state.phase == .listening || state.phase == .speaking {
                    Text(context.attributes.startedAt, style: .timer)
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(.secondary)
                }
            }

            if state.phase == .listening || state.phase == .speaking {
                HStack(spacing: 8) {
                    Button(intent: StopDictationIntent()) {
                        Label("Готово", systemImage: "checkmark.circle.fill")
                            .font(.caption.weight(.semibold))
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(Color(red: 1.0, green: 0.45, blue: 0.25))

                    Button(intent: CancelDictationIntent()) {
                        Label("Отмена", systemImage: "xmark")
                            .font(.caption.weight(.semibold))
                    }
                    .buttonStyle(.bordered)
                    .tint(.gray)
                }
                .controlSize(.small)
            }
        }
        .padding(14)
    }
}

private struct CompactTrailingIndicator: View {
    let state: AwooLiveActivityAttributes.ContentState

    var body: some View {
        switch state.phase {
        case .listening, .speaking:
            HStack(spacing: 2) {
                let normalized = min(max(state.level, 0.12), 1.0)
                ForEach(0..<4, id: \.self) { idx in
                    let factor = idx == 1 || idx == 2 ? 1.0 : 0.65
                    let height = max(4.0, 14.0 * normalized * factor)
                    Capsule()
                        .fill(phaseAccent(state.phase))
                        .frame(width: 2.5, height: height)
                }
            }
            .frame(width: 20, height: 16)
        case .processing:
            Image(systemName: "ellipsis")
                .font(.caption.weight(.bold))
                .foregroundStyle(.orange)
        case .done:
            Image(systemName: "checkmark.circle.fill")
                .font(.caption.weight(.semibold))
                .foregroundStyle(.green)
        case .error:
            Image(systemName: "exclamationmark.triangle.fill")
                .font(.caption.weight(.semibold))
                .foregroundStyle(.red)
        }
    }
}

private func phaseAccent(_ phase: AwooDictationPhase) -> Color {
    switch phase {
    case .listening:
        return Color(red: 1.0, green: 0.58, blue: 0.30)
    case .speaking:
        return Color(red: 1.0, green: 0.38, blue: 0.24)
    case .processing:
        return Color.orange
    case .done:
        return Color.green
    case .error:
        return Color.red
    }
}

private func displaySummary(for state: AwooLiveActivityAttributes.ContentState) -> String {
    let text = state.previewText.trimmingCharacters(in: .whitespacesAndNewlines)
    if !text.isEmpty {
        return text
    }
    if !state.statusNote.isEmpty {
        return state.statusNote
    }
    switch state.phase {
    case .listening:
        return "Говорите..."
    case .speaking:
        return "Слушаю речь..."
    case .processing:
        return "Завершаю распознавание..."
    case .done:
        return "Текст готов"
    case .error:
        return "Не удалось распознать речь"
    }
}
