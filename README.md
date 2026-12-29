<div align="center">
  <img src="docs/assets/awoo-logo.png" alt="awoo Logo" width="128" />
  <h1>awoo — Оффлайн-диктовка для Windows</h1>
  <p>
    Быстрая голосовая диктовка полностью локально на CPU с живым вводом прямо у курсора,
    8 зверушками в стиле Gravity Falls и плавающим окном <strong>Windows 11 Liquid Glass</strong>.
  </p>
  <p>
    <strong>Powered by <a href="https://github.com/dkaraush/tinyasr">tinyasr</a> (Telegram)</strong>
    &nbsp;•&nbsp;
    <a href="#возможности">Возможности</a>
    &nbsp;•&nbsp;
    <a href="#быстрый-старт">Быстрый старт</a>
    &nbsp;•&nbsp;
    <a href="#управление-и-горячие-клавиши">Управление</a>
    &nbsp;•&nbsp;
    <a href="#сборка-и-предпросмотр">Сборка</a>
  </p>
  <p>
    <img src="docs/assets/awoo-demo.gif" alt="Демонстрация awoo Liquid Glass HUD" />
  </p>
</div>

---

## О проекте

**awoo** — лёгкое нативное Win32/DirectComposition приложение на Rust для мгновенной голосовой диктовки в любом окне Windows 10/11 без облачных API, подписки и отправки аудио в сеть.

При первом запуске встроенный загрузчик на базе **WinHTTP** автоматически скачивает и распаковывает компактные локальные модели (`en-ru-uk.tzf` и `silero_vad.onnx`) в `%LOCALAPPDATA%\Dictator\models`, а дальше всё работает на 100% оффлайн.

<div align="center">
  <img src="docs/assets/hud-showcase.png" alt="Состояния awoo HUD" />
</div>

## Возможности

- **100% оффлайн-распознавание (`tinyasr` + `silero_vad`):** билингвальная модель `RU + EN` (~38 МБ) и детектор речи Silero VAD (~2.2 МБ) работают локально на CPU с низкой задержкой.
- **Плавающий компаньон Windows 11 Liquid Glass:** живой размытый фон рабочего стола (`HostBackdropBrush`), пружинная физика капсулы, 9-полосный FFT-визуализатор (`Столбики`, `Волна`, `Точки`), 4 темы, 3 силы стекла и 6 акцентных цветов.
- **Маскот-лисичка в стиле Gravity Falls + свои паки:** анимированный персонаж **awoo** (мультяшный 2D-стиль с плавным 85 мс кроссфейдом поз `idle` / `blink` / `listen` / `howl_inhale` / `howl_start` / `howl_peak` / `happy` / `think` / `sleep`, 3-кадровым воем во время диктовки, «лунным воем» с полумесяцем в покое и поглаживанием по клику, либо векторный режим). Пользовательские PNG-паки подключаются из `%LOCALAPPDATA%\Dictator\mascots\<имя>\`.
- **5 глобальных горячих клавиш:** `Right Alt`, `Right Ctrl`, `Caps Lock`, `Mouse 4` и `Mouse 5` с поддержкой удержания и двойного нажатия для фиксации записи.
- **Живой ввод у курсора + искры полёта текста:** текст печатается прямо в активное поле по ходу речи с анимацией перелёта искр текста от маскота к каретке (или вставляется целиком в конце через `Ctrl+V`; для окон администратора работает безопасный fallback в буфер обмена).
- **Личный словарь замен и умная пунктуация:** файл `%LOCALAPPDATA%\Dictator\replacements.toml` с горячей перезагрузкой для автозамены терминов и имен, а также раздельные переключатели удаления финальной точки и многоточия `...`.
- **Тактильный звук и тест микрофона:** 3 синтезируемых звуковых пресета (`Мягкий поп`, `Деревянный клик`, `Кристалл`), регулятор громкости `0–100%`, автоматический мониторинг подключения WASAPI-микрофонов (hot-plug) и живой индикатор уровня сигнала в дБ.
- **Удобство каждый день:** история последних 18 диктовок в трее и на вкладке настроек «История» (клик копирует фразу; по умолчанию только в памяти, по желанию сохраняется между запусками), автозапуск с Windows, автоскрытие в полноэкранных играх/видео и автоматическая ротация лога (`dictator.log` -> `dictator.log.1`).

<div align="center">
  <img src="docs/assets/settings-showcase.png" alt="Окно настроек awoo" />
</div>

## Быстрый старт

### Вариант 1: Установка одной командой в терминале

Вставьте в **PowerShell** (установит `awoo.exe` и `tinyasr-cli.exe` в `%LOCALAPPDATA%\Programs\awoo`, добавит в `PATH`, создаст ярлык в меню «Пуск», проверит SHA-256 и сразу запустит приложение):

```powershell
irm https://raw.githubusercontent.com/aren209/awoo/main/install.ps1 | iex
```

Для обычной командной строки `cmd.exe`:

```bat
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/aren209/awoo/main/install.ps1 | iex"
```

<details>
<summary>Удаление одной командой</summary>

```powershell
irm https://raw.githubusercontent.com/aren209/awoo/main/uninstall.ps1 | iex
```

Чтобы удалить также локальные модели и настройки в `%LOCALAPPDATA%\Dictator`, запустите `.\uninstall.ps1 -PurgeData` из папки установки.

</details>

### Вариант 2: Готовый релиз

Скачайте `awoo-windows-x64.zip` со страницы **Releases**, распакуйте архив и запустите `awoo.exe`. При первом старте откроется окно загрузки локальных моделей — после скачивания приложение сразу готово к работе в системном трее.

### Вариант 3: Сборка из исходников

Требуется Windows 10/11 (x64), Rust (`stable-x64-pc-windows-msvc`) и Windows 10/11 SDK (`rc.exe` для встраивания иконки и метаданных).

```powershell
# 1. (Опционально) Скачать модели заранее в %LOCALAPPDATA%\Dictator\models
.\scripts\setup-models.ps1

# 2. Собрать release-бинарники (результат в %LOCALAPPDATA%\dictator-target\release)
.\scripts\build.ps1

# 3. Запустить awoo в системный трей
.\scripts\run.ps1
```

> Каталог сборки (`CARGO_TARGET_DIR`) в локальных скриптах вынесен в `%LOCALAPPDATA%\dictator-target`, чтобы не создавать тяжёлую папку `target/` внутри рабочего каталога.

## Управление и горячие клавиши

| Жест | Действие |
| --- | --- |
| **Удержание клавиши** (`≥ 250 мс`) | Запись активна, пока кнопка удерживается; при отпускании фраза дораспознаётся и завершает ввод. |
| **Двойное нажатие** (`≤ 300 мс`) | Фиксация записи без удержания; повторное нажатие (или клик по капсуле) останавливает запись. |
| **`Esc` во время записи** | Отмена диктовки и откат набранного за текущую фразу текста в Live-режиме. |
| **Клик / двойной клик в покое** | Одиночный клик — погладить маскота (пробуждает из сна с сердечками); быстрый второй клик — «лунный вой» (`Inhale → Aa- → Woo!` с полумесяцем). |
| **Перетаскивание / ПКМ по HUD** | Перемещение капсулы по экрану / открытие 5-вкладочного окна **«Настройки awoo»**. |

## Меню трея и настройки

В системном трее отображается иконка маскота с индикатором статуса (готов / запись / обработка / ошибка):

- **Настройки awoo...** — 5 вкладок: **«Диктовка»**, **«Компаньон»**, **«Оформление»**, **«Звук и система»** и **«История»**.
- **История диктовок** — до 18 последних фраз (клик копирует в буфер обмена) и кнопка очистки.
- **Словарь замен...** — открывает `%LOCALAPPDATA%\Dictator\replacements.toml` в редакторе.
- **Ввод текста**, **Микрофон** (с кнопкой **«Обновить список»** и hot-plug), **Язык**, переключатели **Всегда на экране**, **Запускать с Windows**, **Убирать точку в конце**, **Убирать «...»**, **Звуковые сигналы**, **Тест анимации** и **Открыть папку данных**.

## Структура данных и пользовательские маскоты

Все данные приложения хранятся в `%LOCALAPPDATA%\Dictator`:

- `config.toml` — конфигурация (маскот, стиль, тема, горячая клавиша, микрофон, звук, автозапуск).
- `replacements.toml` — пользовательский словарь автозамен (перечитывается на лету).
- `history.json` — история диктовок; создаётся, только если включено «Сохранять историю после перезапуска», и удаляется при выключении.
- `models\en-ru-uk.tzf` и `models\silero_vad.onnx` — локальные модели ASR и VAD.
- `mascots\<имя>\` — пользовательские паки с PNG-спрайтами (`idle.png` обязательно; `blink.png`, `listen.png`, `howl_inhale.png`, `howl_start.png`, `howl_peak.png`, `happy.png`, `think.png`, `sleep.png` опционально).
- `dictator.log` / `dictator.log.1` — ротируемый журнал работы (лимит 2 МБ).

## Сборка и предпросмотр

Воркспейс состоит из 5 крейтов: `dictator-protocol`, `dictator-core`, `dictator-hud`, `dictator-app` и `tinyasr-cli`.

```powershell
$env:CARGO_TARGET_DIR = "$env:LOCALAPPDATA\dictator-target"
cargo test --workspace
cargo build --release --workspace
```

Рендеринг промо-снимков и кадров анимации без микрофона и моделей:

```powershell
& "$env:LOCALAPPDATA\dictator-target\release\awoo.exe" --render-preview docs/assets/hud-showcase.png
& "$env:LOCALAPPDATA\dictator-target\release\awoo.exe" --render-settings-preview docs/assets/settings-showcase.png
& "$env:LOCALAPPDATA\dictator-target\release\awoo.exe" --render-settings-tab 2 settings-tab2.png
& "$env:LOCALAPPDATA\dictator-target\release\awoo.exe" --render-demo-frames demo-frames
```

## Лицензия

Проект распространяется под лицензией **GNU General Public License v3.0** — см. файл [LICENSE](LICENSE).
Распознавание речи основано на библиотеке [`tinyasr`](https://github.com/dkaraush/tinyasr) (Telegram).
