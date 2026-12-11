# awoo для iOS (Dynamic Island + Action Button)

Локальная оффлайн-диктовка на базе `tinyasr` + `Silero VAD` для iPhone (iOS 18+, тестируется на iPhone 15 Pro) без App Store и без постоянного окна на экране:

- **Невидима в покое:** на экране ничего не висит.
- **Dynamic Island:** маскот (любой из 8 зверьков, по умолчанию лисичка `awoo`) появляется в острове только на время диктовки и сам исчезает после завершения.
- **Автостоп по паузе:** Silero VAD автоматически завершает запись после короткой паузы, а также в острове есть кнопки «Готово» и «Отмена».
- **100% оффлайн на устройстве:** ядро `crates/awoo-ios-core` компилируется под `aarch64-apple-ios`, использует те же модели `en-ru-uk.tzf` и `silero_vad.onnx` и тот же формат словаря замен TOML.

---

## 1. Где взять готовый `.ipa` без Mac

GitHub Actions workflow [`.github/workflows/ios.yml`](../.github/workflows/ios.yml) собирает неподписанный `awoo-ios-unsigned.ipa` на облачном `macos-latest`:

1. Откройте вкладку **Actions** в репозитории GitHub → выберите последний успешный запуск **Build iOS IPA**.
2. В разделе **Artifacts** скачайте **`awoo-ios-unsigned`** и распакуйте `awoo-ios-unsigned.ipa`.

---

## 2. Установка на iPhone (Sideloading с Windows)

### Вариант A: SideStore (рекомендуется — обновляет подпись прямо с iPhone по Wi-Fi)
1. Установите **SideStore** на iPhone с компьютера Windows по официальной инструкции SideStore.
2. Передайте `awoo-ios-unsigned.ipa` на iPhone (через «Файлы» / Telegram / iCloud).
3. Откройте **SideStore → My Apps → `+` → выберите `awoo-ios-unsigned.ipa`**.
4. Когда SideStore спросит про расширения, обязательно выберите **«Keep App Extensions»** — это сохранит виджет для **Dynamic Island**.

### Вариант B: Sideloadly (с Windows по кабелю / Wi-Fi)
1. Откройте **Sideloadly**, подключите iPhone и перетащите `awoo-ios-unsigned.ipa`.
2. Убедитесь, что не включено удаление расширений (App Extensions должны остаться для Dynamic Island).
3. Введите бесплатный Apple ID и нажмите **Start**.
4. На iPhone откройте **Настройки → Основные → VPN и управление устройством** и подтвердите доверие разработчику.

> С бесплатным Apple ID подпись действует **7 дней**. В SideStore её можно обновлять прямо с телефона (вручную или автоматизацией в «Командах» раз в 5–6 дней).

---

## 3. Первый запуск и настройка Action Button

1. Откройте **awoo** на iPhone, нажмите **«Скачать модели и подготовить awoo»** (~40 МБ) и разрешите доступ к микрофону.
2. При желании сразу нажмите во вкладке **Action Button** кнопку **«Тест Dynamic Island»**, чтобы увидеть маскота в острове.
3. Создайте команду в приложении **«Команды» (Shortcuts)**:
   - Нажмите **`+`** → добавьте действие от **awoo**: **`Диктовать фразу (автостоп)`**.
   - Ниже добавьте системное действие **`Скопировать в буфер обмена`** (оно автоматически подхватит текст из шага 1).
4. Привяжите к **Action Button**:
   - **Настройки iPhone → Кнопка действия → Быстрая команда** → выберите созданную команду.
5. *(Опционально для двойного тапа)*: **Настройки → Универсальный доступ → Касание → Касание задней панели → Двойное касание** → выберите ту же команду.

---

## Локальная сборка на Mac (если Mac под рукой)

```bash
rustup target add aarch64-apple-ios
cargo build --release -p awoo-ios-core --target aarch64-apple-ios --locked
mkdir -p ios/Vendor
cp target/aarch64-apple-ios/release/libawoo_ios_core.a ios/Vendor/libawoo_ios_core.a
bash ios/scripts/prepare_assets.sh
brew install xcodegen
cd ios && xcodegen generate && open Awoo.xcodeproj
```
