import SwiftUI
import UIKit

struct ContentView: View {
    @EnvironmentObject private var coordinator: DictationCoordinator
    @EnvironmentObject private var settings: AwooSettings
    @EnvironmentObject private var downloader: ModelDownloader

    var body: some View {
        TabView {
            DictationTabView()
                .tabItem {
                    Label("Диктовка", systemImage: "waveform")
                }

            ActionButtonGuideTabView()
                .tabItem {
                    Label("Action Button", systemImage: "button.vertical.left.press")
                }

            SettingsTabView()
                .tabItem {
                    Label("Настройки", systemImage: "slider.horizontal.3")
                }
        }
        .tint(Color(red: 1.0, green: 0.45, blue: 0.25))
    }
}

private struct DictationTabView: View {
    @EnvironmentObject private var coordinator: DictationCoordinator
    @EnvironmentObject private var settings: AwooSettings
    @EnvironmentObject private var downloader: ModelDownloader

    @State private var copiedBanner: String?
    @State private var pressStartDate: Date?
    @State private var holdTask: Task<Void, Never>?
    @State private var isHoldEngaged = false

    private var accentColor: Color {
        Color(red: 1.0, green: 0.45, blue: 0.25)
    }

    private var currentMascotImage: String {
        if let phase = coordinator.phase {
            return settings.mascot.imageName(for: phase)
        }
        return settings.mascot.idleImageName
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 16) {
                    if !downloader.modelsReady || downloader.isDownloading {
                        modelDownloadCard
                    }

                    if !coordinator.micPermissionGranted {
                        micPermissionBanner
                    }

                    mascotPadCard

                    if !coordinator.liveText.isEmpty || !coordinator.lastResult.isEmpty {
                        resultCard
                    }

                    historyCard
                }
                .padding()
            }
            .navigationTitle("awoo")
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    if let lang = settings.lastDetectedLang {
                        Text(lang.uppercased())
                            .font(.caption.weight(.bold))
                            .padding(.horizontal, 8)
                            .padding(.vertical, 4)
                            .background(Capsule().fill(accentColor.opacity(0.18)))
                            .foregroundStyle(accentColor)
                    }
                }
            }
            .overlay(alignment: .top) {
                if let copiedBanner {
                    Text(copiedBanner)
                        .font(.caption.weight(.semibold))
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                        .background(.ultraThinMaterial, in: Capsule())
                        .padding(.top, 8)
                        .transition(.move(edge: .top).combined(with: .opacity))
                }
            }
        }
    }

    private var modelDownloadCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Image(systemName: "arrow.down.circle.fill")
                    .font(.title3)
                    .foregroundStyle(accentColor)
                VStack(alignment: .leading, spacing: 2) {
                    Text("Оффлайн-модели (~40 МБ)")
                        .font(.headline)
                    Text("en-ru-uk.tzf + silero_vad.onnx")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
            }

            if downloader.isDownloading {
                ProgressView(value: downloader.progress)
                    .tint(accentColor)
                Text(downloader.statusText)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                if let err = downloader.errorMessage {
                    Text(err)
                        .font(.caption)
                        .foregroundStyle(.red)
                }
                Button {
                    Task { await coordinator.downloadModelsAndWarmUp() }
                } label: {
                    Text("Скачать модели и подготовить awoo")
                        .font(.subheadline.weight(.semibold))
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .tint(accentColor)
            }
        }
        .padding()
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
    }

    private var micPermissionBanner: some View {
        HStack(spacing: 12) {
            Image(systemName: "mic.slash.fill")
                .foregroundStyle(.orange)
            VStack(alignment: .leading, spacing: 2) {
                Text("Нужен доступ к микрофону")
                    .font(.subheadline.weight(.semibold))
                Text("Нажмите на маскота или разрешите в Настройках.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            Button("Открыть") {
                if let url = URL(string: UIApplication.openSettingsURLString) {
                    UIApplication.shared.open(url)
                }
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
        }
        .padding()
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
    }

    private var mascotPadCard: some View {
        VStack(spacing: 14) {
            ZStack {
                Circle()
                    .fill(
                        RadialGradient(
                            colors: [
                                (coordinator.phase != nil ? accentColor : Color.gray).opacity(0.28 + coordinator.audioLevel * 0.45),
                                .clear,
                            ],
                            center: .center,
                            startRadius: 20,
                            endRadius: 96
                        )
                    )
                    .frame(width: 176, height: 176)
                    .scaleEffect(1.0 + coordinator.audioLevel * 0.16)
                    .animation(.easeOut(duration: 0.12), value: coordinator.audioLevel)

                Image(currentMascotImage)
                    .resizable()
                    .scaledToFit()
                    .frame(width: 112, height: 112)
                    .scaleEffect(isHoldEngaged ? 0.94 : 1.0)
                    .animation(.spring(response: 0.25, dampingFraction: 0.7), value: isHoldEngaged)
            }
            .contentShape(Circle())
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { _ in
                        guard pressStartDate == nil else { return }
                        pressStartDate = Date()
                        isHoldEngaged = false
                        holdTask?.cancel()
                        holdTask = Task {
                            try? await Task.sleep(nanoseconds: 260_000_000)
                            guard !Task.isCancelled else { return }
                            await MainActor.run {
                                isHoldEngaged = true
                                coordinator.startHoldDictation()
                            }
                        }
                    }
                    .onEnded { _ in
                        holdTask?.cancel()
                        holdTask = nil
                        if isHoldEngaged {
                            isHoldEngaged = false
                            coordinator.endHoldDictation()
                        } else {
                            coordinator.toggleFromUI()
                        }
                        pressStartDate = nil
                    }
            )

            VStack(spacing: 4) {
                Text(coordinator.phase?.title ?? coordinator.statusMessage)
                    .font(.headline)
                    .foregroundStyle(coordinator.phase != nil ? accentColor : .primary)

                Text("Удерживайте для Push-to-Talk или тапните для Старт/Стоп")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
            }

            if coordinator.phase != nil {
                Button(role: .cancel) {
                    Task { await coordinator.requestCancel() }
                } label: {
                    Label("Отменить запись", systemImage: "xmark.circle")
                        .font(.caption.weight(.semibold))
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 18)
        .padding(.horizontal)
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 20, style: .continuous))
    }

    private var resultCard: some View {
        let shownText = coordinator.phase != nil && !coordinator.liveText.isEmpty
            ? coordinator.liveText
            : (coordinator.liveText.isEmpty ? coordinator.lastResult : coordinator.liveText)

        return VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(coordinator.phase != nil ? "Живой текст" : "Последний результат")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                Spacer()
                if !shownText.isEmpty {
                    Button {
                        copyWithBanner(shownText)
                    } label: {
                        Label("Копировать", systemImage: "doc.on.doc")
                            .font(.caption.weight(.semibold))
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.mini)
                }
            }

            Text(shownText)
                .font(.body)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding()
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
    }

    private var historyCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("История диктовок")
                    .font(.headline)
                Spacer()
                if !settings.history.isEmpty {
                    Button("Очистить", role: .destructive) {
                        settings.clearHistory()
                    }
                    .font(.caption)
                }
            }

            if settings.history.isEmpty {
                Text("Здесь появятся недавние фразы — нажмите на любую, чтобы скопировать.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(settings.history) { item in
                    Button {
                        copyWithBanner(item.text)
                    } label: {
                        HStack(alignment: .top, spacing: 10) {
                            VStack(alignment: .leading, spacing: 4) {
                                Text(item.text)
                                    .font(.subheadline)
                                    .foregroundStyle(.primary)
                                    .multilineTextAlignment(.leading)
                                HStack(spacing: 6) {
                                    Text(item.timestamp, style: .time)
                                    if let lang = item.lang {
                                        Text("• \(lang.uppercased())")
                                    }
                                }
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Image(systemName: "doc.on.doc")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        .padding(10)
                        .background(Color(.tertiarySystemBackground), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }
            }
        }
        .padding()
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
    }

    private func copyWithBanner(_ text: String) {
        coordinator.copyToClipboard(text)
        withAnimation {
            copiedBanner = "Скопировано в буфер обмена"
        }
        Task {
            try? await Task.sleep(nanoseconds: 1_400_000_000)
            await MainActor.run {
                withAnimation {
                    copiedBanner = nil
                }
            }
        }
    }
}

private struct ActionButtonGuideTabView: View {
    @EnvironmentObject private var coordinator: DictationCoordinator
    @State private var previewRunning = false

    private let accentColor = Color(red: 1.0, green: 0.45, blue: 0.25)

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("Невидима в покое — маскот в Dynamic Island")
                            .font(.headline)
                        Text("На iPhone awoo не висит поверх экрана постоянно. При нажатии Action Button маскот появляется в Dynamic Island, записывает фразу с автостопом по паузе, кладёт текст в буфер и исчезает.")
                            .font(.subheadline)
                            .foregroundStyle(.secondary)

                        Button {
                            guard !previewRunning else { return }
                            previewRunning = true
                            Task {
                                await coordinator.testDynamicIslandPreview()
                                previewRunning = false
                            }
                        } label: {
                            Label(
                                previewRunning ? "Показываю в Dynamic Island..." : "Тест Dynamic Island",
                                systemImage: "sparkles"
                            )
                            .font(.subheadline.weight(.semibold))
                            .frame(maxWidth: .infinity)
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(accentColor)
                        .disabled(previewRunning)
                    }
                    .padding()
                    .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 16, style: .continuous))

                    VStack(alignment: .leading, spacing: 12) {
                        Text("Настройка Action Button (1 минута)")
                            .font(.headline)

                        stepRow(
                            number: "1",
                            title: "Создайте команду из 2 шагов",
                            detail: "Откройте «Команды» (Shortcuts) → «+» → добавьте действие awoo «Диктовать фразу (автостоп)»."
                        )
                        stepRow(
                            number: "2",
                            title: "Добавьте копирование в буфер",
                            detail: "Ниже добавьте системное действие «Скопировать в буфер обмена» — оно примет текст из шага 1 и гарантированно положит его в буфер, не уводя вас из чата."
                        )
                        stepRow(
                            number: "3",
                            title: "Привяжите к кнопке",
                            detail: "Настройки iPhone → Кнопка действия (Action Button) → Быстрая команда → выберите вашу команду."
                        )
                        stepRow(
                            number: "4",
                            title: "Опционально: двойной тап по спинке",
                            detail: "Настройки → Универсальный доступ → Касание → Касание задней панели → Двойное касание → выберите ту же команду."
                        )
                    }
                    .padding()
                    .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                }
                .padding()
            }
            .navigationTitle("Action Button")
        }
    }

    private func stepRow(number: String, title: String, detail: String) -> some View {
        HStack(alignment: .top, spacing: 12) {
            Text(number)
                .font(.caption.weight(.bold))
                .foregroundStyle(.white)
                .frame(width: 24, height: 24)
                .background(Circle().fill(accentColor))

            VStack(alignment: .leading, spacing: 3) {
                Text(title)
                    .font(.subheadline.weight(.semibold))
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }
}

private struct SettingsTabView: View {
    @EnvironmentObject private var coordinator: DictationCoordinator
    @EnvironmentObject private var settings: AwooSettings
    @EnvironmentObject private var downloader: ModelDownloader

    private let accentColor = Color(red: 1.0, green: 0.45, blue: 0.25)
    private let columns = Array(repeating: GridItem(.flexible(), spacing: 10), count: 4)

    var body: some View {
        NavigationStack {
            Form {
                Section("Маскот в Dynamic Island") {
                    LazyVGrid(columns: columns, spacing: 10) {
                        ForEach(AwooMascot.allCases) { mascot in
                            let selected = settings.mascot == mascot
                            Button {
                                settings.mascot = mascot
                            } label: {
                                VStack(spacing: 4) {
                                    Image(mascot.idleImageName)
                                        .resizable()
                                        .scaledToFit()
                                        .frame(width: 44, height: 44)
                                    Text(mascot.displayName)
                                        .font(.caption2.weight(selected ? .bold : .regular))
                                        .lineLimit(1)
                                }
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 6)
                                .background(
                                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                                        .fill(selected ? accentColor.opacity(0.20) : Color(.tertiarySystemBackground))
                                )
                                .overlay(
                                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                                        .stroke(selected ? accentColor : .clear, lineWidth: 1.5)
                                )
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    .padding(.vertical, 4)
                }

                Section("Распознавание") {
                    Picker("Язык", selection: $settings.langMode) {
                        ForEach(AwooLangMode.allCases) { mode in
                            Text(mode.displayName).tag(mode)
                        }
                    }

                    Toggle("Автостоп по паузе (Silero VAD)", isOn: $settings.autoStopEnabled)

                    if settings.autoStopEnabled {
                        VStack(alignment: .leading, spacing: 4) {
                            HStack {
                                Text("Пауза до остановки")
                                Spacer()
                                Text(String(format: "%.1f с", settings.autoStopSilenceSeconds))
                                    .foregroundStyle(.secondary)
                                    .monospacedDigit()
                            }
                            Slider(value: $settings.autoStopSilenceSeconds, in: 0.7...3.0, step: 0.1)
                        }
                    }

                    Toggle("Убирать точку в конце", isOn: $settings.stripTrailingPeriod)
                    Toggle("Убирать «...» в конце", isOn: $settings.stripTrailingEllipsis)
                    Toggle("Тактильный отклик (Haptics)", isOn: $settings.hapticsEnabled)
                }

                Section {
                    TextEditor(text: $settings.replacementsToml)
                        .font(.system(.caption, design: .monospaced))
                        .frame(minHeight: 130)
                        .autocorrectionDisabled()
                        .textInputAutocapitalization(.never)

                    Button("Сбросить шаблон словаря") {
                        settings.resetReplacementsTemplate()
                    }
                    .font(.caption)
                } header: {
                    Text("Словарь замен (TOML)")
                } footer: {
                    Text("Регистронезависимая автозамена слов и фраз на лету (как replacements.toml на Windows).")
                }

                Section("Оффлайн-модели") {
                    HStack {
                        Text("Статус")
                        Spacer()
                        Text(downloader.modelsReady ? "Готовы" : "Не загружены")
                            .foregroundStyle(downloader.modelsReady ? .green : .orange)
                    }

                    Button("Перескачать модели", role: .destructive) {
                        Task {
                            await coordinator.deleteModels()
                            await coordinator.downloadModelsAndWarmUp()
                        }
                    }
                    .disabled(downloader.isDownloading)
                }

                Section {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("awoo для iOS • v0.1.0")
                            .font(.footnote.weight(.semibold))
                        Text("Powered by tinyasr (Telegram)")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
            }
            .navigationTitle("Настройки")
            .scrollDismissesKeyboard(.interactively)
        }
    }
}
