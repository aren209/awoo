use serde::{Deserialize, Serialize};

/// Display name of the application shown in UI and tray.
pub const APP_DISPLAY_NAME: &str = "awoo";

/// Attribution subtitle shown in settings and about screens.
pub const APP_ATTRIBUTION: &str = "Powered by tinyasr (Telegram)";

fn default_true() -> bool {
    true
}

fn default_volume() -> u8 {
    80
}

fn default_silent_db() -> f32 {
    -120.0
}

/// Supported recognition language modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LangMode {
    #[default]
    RuEn,
    RuOnly,
    EnOnly,
}

impl LangMode {
    /// Language codes passed to `tinyasr`.
    pub fn as_langs(&self) -> &'static [&'static str] {
        match self {
            Self::RuEn => &["ru", "en"],
            Self::RuOnly => &["ru"],
            Self::EnOnly => &["en"],
        }
    }

    /// Human-readable label for tray and settings menus.
    pub fn label(&self) -> &'static str {
        match self {
            Self::RuEn => "RU + EN (авто)",
            Self::RuOnly => "Только русский (RU)",
            Self::EnOnly => "Только английский (EN)",
        }
    }

    /// Short serialized identifier.
    pub fn code(&self) -> &'static str {
        match self {
            Self::RuEn => "ru_en",
            Self::RuOnly => "ru",
            Self::EnOnly => "en",
        }
    }
}

/// Active capture gesture mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMode {
    #[default]
    Hold,
    Locked,
}

/// Available built-in mascot characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MascotKind {
    #[default]
    Fox,
    Cheetah,
    Dog,
    Bear,
    Capybara,
    Piglet,
    Cat,
    Panda,
}

impl MascotKind {
    /// All built-in mascot variants in display order.
    pub fn all() -> &'static [MascotKind] {
        &[
            Self::Fox,
            Self::Cheetah,
            Self::Dog,
            Self::Bear,
            Self::Capybara,
            Self::Piglet,
            Self::Cat,
            Self::Panda,
        ]
    }

    /// Built-in mascots currently exposed in the UI (other species remain in code/assets for future re-enabling).
    pub fn visible() -> &'static [MascotKind] {
        &[Self::Fox]
    }

    /// Human-readable label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Fox => "awoo",
            Self::Cheetah => "Чита",
            Self::Dog => "Пёсик",
            Self::Bear => "Медвежонок",
            Self::Capybara => "Капибара",
            Self::Piglet => "Поросёнок",
            Self::Cat => "Котёнок",
            Self::Panda => "Панда",
        }
    }

    /// Stable slug identifier used for pack lookup and serialization.
    pub fn slug(&self) -> &'static str {
        match self {
            Self::Fox => "fox",
            Self::Cheetah => "cheetah",
            Self::Dog => "dog",
            Self::Bear => "bear",
            Self::Capybara => "capybara",
            Self::Piglet => "piglet",
            Self::Cat => "cat",
            Self::Panda => "panda",
        }
    }
}

/// Supported global dictation hotkeys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyKind {
    #[default]
    RightAlt,
    RightCtrl,
    CapsLock,
    MouseX1,
    MouseX2,
}

impl HotkeyKind {
    /// All supported hotkeys in display order.
    pub fn all() -> &'static [HotkeyKind] {
        &[
            Self::RightAlt,
            Self::RightCtrl,
            Self::CapsLock,
            Self::MouseX1,
            Self::MouseX2,
        ]
    }

    /// Human-readable hotkey label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::RightAlt => "Right Alt",
            Self::RightCtrl => "Right Ctrl",
            Self::CapsLock => "Caps Lock",
            Self::MouseX1 => "Mouse 4",
            Self::MouseX2 => "Mouse 5",
        }
    }

    /// Returns true if the hotkey is a mouse side button.
    pub fn is_mouse(&self) -> bool {
        matches!(self, Self::MouseX1 | Self::MouseX2)
    }
}

/// Built-in feedback sound presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SoundPreset {
    #[default]
    SoftPop,
    WoodClick,
    Crystal,
}

impl SoundPreset {
    /// All built-in sound presets in display order.
    pub fn all() -> &'static [SoundPreset] {
        &[Self::SoftPop, Self::WoodClick, Self::Crystal]
    }

    /// Human-readable Russian label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::SoftPop => "Мягкий поп",
            Self::WoodClick => "Деревянный клик",
            Self::Crystal => "Кристалл",
        }
    }
}

/// Dictation history entry, kept in memory and optionally saved to `history.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: u64,
    pub text: String,
    pub timestamp_secs: u64,
}

/// Mascot rendering style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MascotStyle {
    #[default]
    Cartoon2d,
    VectorMinimal,
}

impl MascotStyle {
    /// Human-readable Russian label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Cartoon2d => "2D Мульт (Gravity Falls)",
            Self::VectorMinimal => "Векторный",
        }
    }
}

/// HUD surface color theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HudTheme {
    #[default]
    Auto,
    Dark,
    Light,
    Warm,
}

impl HudTheme {
    /// Human-readable Russian label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Auto => "Авто",
            Self::Dark => "Тёмное",
            Self::Light => "Светлое",
            Self::Warm => "Тёплое",
        }
    }
}

/// Glass / acrylic blur intensity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GlassStrength {
    Subtle,
    #[default]
    Balanced,
    Frosted,
}

impl GlassStrength {
    /// Human-readable Russian label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Subtle => "Лёгкое",
            Self::Balanced => "Баланс",
            Self::Frosted => "Матовое",
        }
    }
}

/// HUD pill size preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HudSize {
    Compact,
    #[default]
    Normal,
    Large,
}

impl HudSize {
    /// Human-readable Russian label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Compact => "Компакт",
            Self::Normal => "Стандарт",
            Self::Large => "Крупный",
        }
    }

    /// Logical height of the HUD pill in DIPs.
    pub fn pill_height_logical(&self) -> f32 {
        match self {
            Self::Compact => 38.0,
            Self::Normal => 44.0,
            Self::Large => 52.0,
        }
    }
}

/// Live transcript text pill ("bubble") size preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BubbleSize {
    #[default]
    Normal,
    Large,
    ExtraLarge,
}

impl BubbleSize {
    /// All supported live bubble size presets in display order.
    pub fn all() -> &'static [BubbleSize] {
        &[Self::Normal, Self::Large, Self::ExtraLarge]
    }

    /// Human-readable Russian label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Normal => "Стандарт",
            Self::Large => "Крупный",
            Self::ExtraLarge => "Макси",
        }
    }
}

/// Audio visualizer style inside the HUD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WaveformStyle {
    #[default]
    #[serde(alias = "dots")]
    DotScope,
    Bars,
    Tape,
    Ribbon,
    Wave,
    Pulse,
}

impl WaveformStyle {
    /// All supported waveform styles in display order.
    pub fn all() -> &'static [WaveformStyle] {
        &[
            Self::DotScope,
            Self::Bars,
            Self::Tape,
            Self::Ribbon,
            Self::Wave,
            Self::Pulse,
        ]
    }

    /// Human-readable Russian label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::DotScope => "DotScope",
            Self::Bars => "Эквалайзер",
            Self::Tape => "Лента речи",
            Self::Ribbon => "Сири",
            Self::Wave => "Волна",
            Self::Pulse => "Сияние",
        }
    }
}

/// Accent color presets for the HUD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccentColor {
    #[default]
    Sky,
    Mint,
    Amber,
    Coral,
    Lavender,
    Peach,
}

impl AccentColor {
    /// All accent color variants in display order.
    pub fn all() -> &'static [AccentColor] {
        &[
            Self::Sky,
            Self::Mint,
            Self::Amber,
            Self::Coral,
            Self::Lavender,
            Self::Peach,
        ]
    }

    /// Human-readable Russian label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Sky => "Небесный",
            Self::Mint => "Мятный",
            Self::Amber => "Янтарный",
            Self::Coral => "Коралловый",
            Self::Lavender => "Лавандовый",
            Self::Peach => "Персиковый",
        }
    }

    /// Accent color as an `(r, g, b)` byte tuple.
    pub fn rgb(&self) -> (u8, u8, u8) {
        match self {
            Self::Sky => (56, 189, 248),
            Self::Mint => (52, 211, 153),
            Self::Amber => (251, 191, 36),
            Self::Coral => (251, 113, 133),
            Self::Lavender => (167, 139, 250),
            Self::Peach => (253, 186, 116),
        }
    }
}

/// Default screen anchor position for the HUD pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HudAnchor {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
    BottomCenter,
}

impl HudAnchor {
    /// Human-readable Russian label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::TopLeft => "Сверху слева",
            Self::TopRight => "Сверху справа",
            Self::BottomLeft => "Снизу слева",
            Self::BottomRight => "Снизу справа",
            Self::BottomCenter => "Снизу по центру",
        }
    }
}

/// Strategy for delivering recognized text to the active application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InsertionMode {
    #[default]
    LiveStable,
    BubblePhrases,
    ClipboardPaste,
    LiveInline,
}

impl InsertionMode {
    /// All supported insertion modes in display order.
    pub fn all() -> &'static [InsertionMode] {
        &[
            Self::LiveStable,
            Self::BubblePhrases,
            Self::ClipboardPaste,
            Self::LiveInline,
        ]
    }

    /// Human-readable Russian label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::LiveStable => "Как на Mac (плавно)",
            Self::BubblePhrases => "Целыми фразами",
            Self::ClipboardPaste => "Вставка (Ctrl+V)",
            Self::LiveInline => "Быстрый (с откатом)",
        }
    }

    /// Concise Russian description explaining how this mode works.
    pub fn description(&self) -> &'static str {
        match self {
            Self::LiveStable => {
                "Уверенные слова дописываются без стираний, черновик — в пилюле"
            }
            Self::BubblePhrases => {
                "Фраза набирается в пилюле и целиком улетает к курсору без откатов"
            }
            Self::ClipboardPaste => {
                "Весь текст виден в пилюле и целиком вставляется после диктовки"
            }
            Self::LiveInline => {
                "Мгновенный ввод у курсора с переписыванием (может стирать слова)"
            }
        }
    }
}

/// Persistent visual configuration for the HUD overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HudAppearance {
    #[serde(default)]
    pub mascot: MascotKind,
    #[serde(default)]
    pub mascot_style: MascotStyle,
    #[serde(default)]
    pub hud_theme: HudTheme,
    #[serde(default)]
    pub glass_strength: GlassStrength,
    #[serde(default)]
    pub hud_size: HudSize,
    #[serde(default)]
    pub bubble_size: BubbleSize,
    #[serde(default)]
    pub waveform_style: WaveformStyle,
    #[serde(default)]
    pub accent_color: AccentColor,
    #[serde(default = "default_true")]
    pub always_visible_idle: bool,
    #[serde(default)]
    pub default_anchor: HudAnchor,
    #[serde(default = "default_true")]
    pub flight_animation: bool,
    #[serde(default = "default_true")]
    pub hide_in_fullscreen: bool,
    #[serde(default)]
    pub custom_mascot_pack: Option<String>,
}

impl Default for HudAppearance {
    fn default() -> Self {
        Self {
            mascot: MascotKind::Fox,
            mascot_style: MascotStyle::Cartoon2d,
            hud_theme: HudTheme::Auto,
            glass_strength: GlassStrength::Balanced,
            hud_size: HudSize::Normal,
            bubble_size: BubbleSize::Normal,
            waveform_style: WaveformStyle::DotScope,
            accent_color: AccentColor::Sky,
            always_visible_idle: true,
            default_anchor: HudAnchor::BottomRight,
            flight_animation: true,
            hide_in_fullscreen: true,
            custom_mascot_pack: None,
        }
    }
}

/// Events emitted by the core engine toward the HUD overlay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HudEvent {
    Hidden,
    Idle,
    Listening {
        mode: CaptureMode,
        level: f32,
        #[serde(default = "default_silent_db")]
        db: f32,
        #[serde(default)]
        bands: [f32; 9],
        #[serde(default)]
        partial: String,
        #[serde(default)]
        committed: String,
        #[serde(default)]
        volatile: String,
        #[serde(default)]
        sent_words: usize,
    },
    Processing {
        #[serde(default)]
        partial: String,
        #[serde(default)]
        committed: String,
        #[serde(default)]
        volatile: String,
        #[serde(default)]
        sent_words: usize,
    },
    Done {
        text: String,
    },
    TextFlight {
        text: String,
        target_x: i32,
        target_y: i32,
        #[serde(default)]
        caret_height: Option<i32>,
        #[serde(default)]
        dbfs: Option<f32>,
        #[serde(default)]
        duration_s: Option<f32>,
        #[serde(default)]
        target_bounds: Option<(i32, i32, i32, i32)>,
        #[serde(default)]
        caret_exact: Option<bool>,
    },
    CopiedFallback {
        text: String,
        reason: String,
    },
    Cancelled,
    Error {
        message: String,
    },
    MicTestLevel {
        active: bool,
        level: f32,
        db: f32,
    },
    /// Full dictation history, newest first.
    HistoryUpdate {
        #[serde(default)]
        entries: Vec<HistoryEntry>,
    },
    ConfigUpdate {
        #[serde(default)]
        appearance: HudAppearance,
        #[serde(default)]
        insertion_mode: InsertionMode,
        #[serde(default)]
        lang_mode: LangMode,
        #[serde(default)]
        hotkey: HotkeyKind,
        #[serde(default = "default_true")]
        strip_trailing_ellipsis: bool,
        #[serde(default)]
        strip_trailing_period: bool,
        #[serde(default = "default_true")]
        sound_enabled: bool,
        #[serde(default)]
        sound_preset: SoundPreset,
        #[serde(default = "default_volume")]
        sound_volume: u8,
        #[serde(default)]
        autostart: bool,
        #[serde(default)]
        persist_history: bool,
        #[serde(default)]
        microphone: Option<String>,
        #[serde(default)]
        show_live_text: bool,
    },
}

/// Commands emitted by the HUD overlay back to the core engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum HudCommand {
    StopAndPaste,
    Cancel,
    StartLockedDictation,
    SetPosition { x: i32, y: i32 },
    ResetPosition,
    UpdateAppearance(HudAppearance),
    SetInsertionMode(InsertionMode),
    SetLangMode(LangMode),
    SetHotkey(HotkeyKind),
    SetStripTrailingEllipsis(bool),
    SetStripTrailingPeriod(bool),
    SetShowLiveText(bool),
    SetSoundEnabled(bool),
    SetSoundPreset(SoundPreset),
    SetSoundVolume(u8),
    PreviewSound,
    SetAutostart(bool),
    SetPersistHistory(bool),
    CopyHistoryItem(u64),
    ClearHistory,
    StartMicTest,
    StopMicTest,
    OpenSettings,
    TestAnimation,
    OpenDataDir,
    OpenReplacementsFile,
    OpenMascotsDir,
    RefreshCustomPacks,
    RequestExit,
}

/// Sink interface decoupling core engine state emissions from HUD presentation.
pub trait HudSink: Send + Sync {
    fn send(&self, event: HudEvent);
}

/// No-op HUD sink useful for headless operation and tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullHudSink;

impl HudSink for NullHudSink {
    fn send(&self, _event: HudEvent) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lang_mode_metadata_and_roundtrip() {
        assert_eq!(LangMode::default(), LangMode::RuEn);

        let cases = [
            (LangMode::RuEn, &["ru", "en"][..], "RU + EN (авто)", "ru_en", "\"ru_en\""),
            (LangMode::RuOnly, &["ru"][..], "Только русский (RU)", "ru", "\"ru_only\""),
            (LangMode::EnOnly, &["en"][..], "Только английский (EN)", "en", "\"en_only\""),
        ];

        for (mode, langs, label, code, json_expected) in cases {
            assert_eq!(mode.as_langs(), langs);
            assert_eq!(mode.label(), label);
            assert_eq!(mode.code(), code);

            let serialized = serde_json::to_string(&mode).expect("serialize LangMode");
            assert_eq!(serialized, json_expected);
            let deserialized: LangMode =
                serde_json::from_str(&serialized).expect("deserialize LangMode");
            assert_eq!(deserialized, mode);
        }
    }

    #[test]
    fn enum_defaults_labels_and_roundtrips() {
        assert_eq!(CaptureMode::default(), CaptureMode::Hold);
        for mode in [CaptureMode::Hold, CaptureMode::Locked] {
            let json = serde_json::to_string(&mode).unwrap();
            let back: CaptureMode = serde_json::from_str(&json).unwrap();
            assert_eq!(back, mode);
        }

        assert_eq!(APP_DISPLAY_NAME, "awoo");
        assert_eq!(APP_ATTRIBUTION, "Powered by tinyasr (Telegram)");

        assert_eq!(MascotKind::default(), MascotKind::Fox);
        assert_eq!(MascotKind::all().len(), 8);
        assert_eq!(MascotKind::visible(), &[MascotKind::Fox]);
        assert_eq!(MascotKind::Fox.label(), "awoo");
        assert_eq!(MascotKind::Cheetah.label(), "Чита");
        assert_eq!(MascotKind::Cheetah.slug(), "cheetah");
        for &mascot in MascotKind::all() {
            assert!(!mascot.label().is_empty());
            assert!(!mascot.slug().is_empty());
            let json = serde_json::to_string(&mascot).unwrap();
            let back: MascotKind = serde_json::from_str(&json).unwrap();
            assert_eq!(back, mascot);
        }

        assert_eq!(HotkeyKind::default(), HotkeyKind::RightAlt);
        assert_eq!(HotkeyKind::all().len(), 5);
        assert!(!HotkeyKind::RightAlt.is_mouse());
        assert!(!HotkeyKind::RightCtrl.is_mouse());
        assert!(!HotkeyKind::CapsLock.is_mouse());
        assert!(HotkeyKind::MouseX1.is_mouse());
        assert!(HotkeyKind::MouseX2.is_mouse());
        for &hotkey in HotkeyKind::all() {
            assert!(!hotkey.label().is_empty());
            let json = serde_json::to_string(&hotkey).unwrap();
            let back: HotkeyKind = serde_json::from_str(&json).unwrap();
            assert_eq!(back, hotkey);
        }

        assert_eq!(SoundPreset::default(), SoundPreset::SoftPop);
        assert_eq!(SoundPreset::all().len(), 3);
        for &preset in SoundPreset::all() {
            assert!(!preset.label().is_empty());
            let json = serde_json::to_string(&preset).unwrap();
            let back: SoundPreset = serde_json::from_str(&json).unwrap();
            assert_eq!(back, preset);
        }

        assert_eq!(MascotStyle::default(), MascotStyle::Cartoon2d);
        for style in [MascotStyle::Cartoon2d, MascotStyle::VectorMinimal] {
            assert!(!style.label().is_empty());
            let json = serde_json::to_string(&style).unwrap();
            let back: MascotStyle = serde_json::from_str(&json).unwrap();
            assert_eq!(back, style);
        }

        assert_eq!(HudTheme::default(), HudTheme::Auto);
        for theme in [HudTheme::Auto, HudTheme::Dark, HudTheme::Light, HudTheme::Warm] {
            assert!(!theme.label().is_empty());
            let json = serde_json::to_string(&theme).unwrap();
            let back: HudTheme = serde_json::from_str(&json).unwrap();
            assert_eq!(back, theme);
        }

        assert_eq!(GlassStrength::default(), GlassStrength::Balanced);
        for strength in [GlassStrength::Subtle, GlassStrength::Balanced, GlassStrength::Frosted] {
            assert!(!strength.label().is_empty());
            let json = serde_json::to_string(&strength).unwrap();
            let back: GlassStrength = serde_json::from_str(&json).unwrap();
            assert_eq!(back, strength);
        }

        assert_eq!(HudSize::default(), HudSize::Normal);
        assert_eq!(HudSize::Compact.pill_height_logical(), 38.0);
        assert_eq!(HudSize::Normal.pill_height_logical(), 44.0);
        assert_eq!(HudSize::Large.pill_height_logical(), 52.0);
        for size in [HudSize::Compact, HudSize::Normal, HudSize::Large] {
            assert!(!size.label().is_empty());
            let json = serde_json::to_string(&size).unwrap();
            let back: HudSize = serde_json::from_str(&json).unwrap();
            assert_eq!(back, size);
        }

        assert_eq!(BubbleSize::default(), BubbleSize::Normal);
        assert_eq!(BubbleSize::all().len(), 3);
        for &size in BubbleSize::all() {
            assert!(!size.label().is_empty());
            let json = serde_json::to_string(&size).unwrap();
            let back: BubbleSize = serde_json::from_str(&json).unwrap();
            assert_eq!(back, size);
        }

        assert_eq!(WaveformStyle::default(), WaveformStyle::DotScope);
        assert_eq!(WaveformStyle::all().len(), 6);
        assert_eq!(
            serde_json::from_str::<WaveformStyle>("\"dots\"").unwrap(),
            WaveformStyle::DotScope
        );
        for &wf in WaveformStyle::all() {
            assert!(!wf.label().is_empty());
            let json = serde_json::to_string(&wf).unwrap();
            let back: WaveformStyle = serde_json::from_str(&json).unwrap();
            assert_eq!(back, wf);
        }

        assert_eq!(AccentColor::default(), AccentColor::Sky);
        assert_eq!(AccentColor::all().len(), 6);
        for &accent in AccentColor::all() {
            assert!(!accent.label().is_empty());
            let (r, g, b) = accent.rgb();
            assert!(r > 0 || g > 0 || b > 0);
            let json = serde_json::to_string(&accent).unwrap();
            let back: AccentColor = serde_json::from_str(&json).unwrap();
            assert_eq!(back, accent);
        }

        assert_eq!(HudAnchor::default(), HudAnchor::BottomRight);
        for anchor in [
            HudAnchor::TopLeft,
            HudAnchor::TopRight,
            HudAnchor::BottomLeft,
            HudAnchor::BottomRight,
            HudAnchor::BottomCenter,
        ] {
            assert!(!anchor.label().is_empty());
            let json = serde_json::to_string(&anchor).unwrap();
            let back: HudAnchor = serde_json::from_str(&json).unwrap();
            assert_eq!(back, anchor);
        }

        assert_eq!(InsertionMode::default(), InsertionMode::LiveStable);
        assert_eq!(InsertionMode::all().len(), 4);
        for &mode in InsertionMode::all() {
            assert!(!mode.label().is_empty());
            assert!(!mode.description().is_empty());
            let json = serde_json::to_string(&mode).unwrap();
            let back: InsertionMode = serde_json::from_str(&json).unwrap();
            assert_eq!(back, mode);
        }
        assert_eq!(
            serde_json::from_str::<InsertionMode>("\"live_stable\"").unwrap(),
            InsertionMode::LiveStable
        );
        assert_eq!(
            serde_json::from_str::<InsertionMode>("\"live_inline\"").unwrap(),
            InsertionMode::LiveInline
        );
        assert_eq!(
            serde_json::from_str::<InsertionMode>("\"clipboard_paste\"").unwrap(),
            InsertionMode::ClipboardPaste
        );
    }

    #[test]
    fn hud_appearance_default_and_partial_deserialization() {
        let def = HudAppearance::default();
        assert_eq!(def.mascot, MascotKind::Fox);
        assert_eq!(def.mascot_style, MascotStyle::Cartoon2d);
        assert_eq!(def.hud_theme, HudTheme::Auto);
        assert_eq!(def.glass_strength, GlassStrength::Balanced);
        assert_eq!(def.hud_size, HudSize::Normal);
        assert_eq!(def.bubble_size, BubbleSize::Normal);
        assert_eq!(def.waveform_style, WaveformStyle::DotScope);
        assert_eq!(def.accent_color, AccentColor::Sky);
        assert!(def.always_visible_idle);
        assert_eq!(def.default_anchor, HudAnchor::BottomRight);
        assert!(def.flight_animation);
        assert!(def.hide_in_fullscreen);
        assert_eq!(def.custom_mascot_pack, None);

        let from_empty: HudAppearance = serde_json::from_str("{}").unwrap();
        assert_eq!(from_empty, def);

        let from_partial: HudAppearance = serde_json::from_str(
            r#"{"mascot":"cheetah","hud_size":"large","flight_animation":false,"hide_in_fullscreen":false,"custom_mascot_pack":"my-pack"}"#,
        )
        .unwrap();
        assert_eq!(from_partial.mascot, MascotKind::Cheetah);
        assert_eq!(from_partial.hud_size, HudSize::Large);
        assert_eq!(from_partial.bubble_size, BubbleSize::Normal);
        assert!(!from_partial.flight_animation);
        assert!(!from_partial.hide_in_fullscreen);
        assert!(from_partial.always_visible_idle);
        assert_eq!(from_partial.custom_mascot_pack.as_deref(), Some("my-pack"));
        assert_eq!(from_partial.accent_color, AccentColor::Sky);
    }

    #[test]
    fn history_entry_roundtrip() {
        let entry = HistoryEntry {
            id: 42,
            text: "Проверка истории".to_string(),
            timestamp_secs: 1_700_000_000,
        };
        let json = serde_json::to_string(&entry).expect("serialize HistoryEntry");
        let back: HistoryEntry = serde_json::from_str(&json).expect("deserialize HistoryEntry");
        assert_eq!(back, entry);
    }

    #[test]
    fn hud_event_roundtrip_all_variants() {
        let events = [
            HudEvent::Hidden,
            HudEvent::Idle,
            HudEvent::Listening {
                mode: CaptureMode::Hold,
                level: 0.42,
                db: -24.0,
                bands: [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9],
                partial: "привет".to_string(),
                committed: String::new(),
                volatile: "привет".to_string(),
                sent_words: 0,
            },
            HudEvent::Listening {
                mode: CaptureMode::Locked,
                level: 0.75,
                db: -14.0,
                bands: [0.0; 9],
                partial: "hello world".to_string(),
                committed: "hello".to_string(),
                volatile: "world".to_string(),
                sent_words: 1,
            },
            HudEvent::Processing {
                partial: "обработка".to_string(),
                committed: "обработка".to_string(),
                volatile: String::new(),
                sent_words: 1,
            },
            HudEvent::Done {
                text: "Готово.".to_string(),
            },
            HudEvent::TextFlight {
                text: "Летит".to_string(),
                target_x: 640,
                target_y: 480,
                caret_height: None,
                dbfs: None,
                duration_s: None,
                target_bounds: None,
                caret_exact: None,
            },
            HudEvent::TextFlight {
                text: "Искра".to_string(),
                target_x: 720,
                target_y: 320,
                caret_height: Some(22),
                dbfs: Some(-26.5),
                duration_s: Some(0.31),
                target_bounds: Some((120, 80, 920, 620)),
                caret_exact: Some(true),
            },
            HudEvent::CopiedFallback {
                text: "Текст".to_string(),
                reason: "Admin window".to_string(),
            },
            HudEvent::Cancelled,
            HudEvent::Error {
                message: "Mic missing".to_string(),
            },
            HudEvent::MicTestLevel {
                active: true,
                level: 0.65,
                db: -18.5,
            },
            HudEvent::HistoryUpdate {
                entries: vec![HistoryEntry {
                    id: 7,
                    text: "Привет".to_string(),
                    timestamp_secs: 1_700_000_000,
                }],
            },
            HudEvent::ConfigUpdate {
                appearance: HudAppearance::default(),
                insertion_mode: InsertionMode::ClipboardPaste,
                lang_mode: LangMode::RuOnly,
                hotkey: HotkeyKind::MouseX1,
                strip_trailing_ellipsis: true,
                strip_trailing_period: true,
                sound_enabled: true,
                sound_preset: SoundPreset::Crystal,
                sound_volume: 65,
                autostart: true,
                persist_history: true,
                microphone: Some("USB Mic".to_string()),
                show_live_text: true,
            },
        ];

        for event in events {
            let json = serde_json::to_string(&event).expect("serialize HudEvent");
            let back: HudEvent = serde_json::from_str(&json).expect("deserialize HudEvent");
            assert_eq!(back, event);
        }

        let legacy_listening: HudEvent =
            serde_json::from_str(r#"{"type":"listening","mode":"hold","level":0.5}"#)
                .expect("legacy Listening");
        assert_eq!(
            legacy_listening,
            HudEvent::Listening {
                mode: CaptureMode::Hold,
                level: 0.5,
                db: -120.0,
                bands: [0.0; 9],
                partial: String::new(),
                committed: String::new(),
                volatile: String::new(),
                sent_words: 0,
            }
        );

        let legacy_flight: HudEvent = serde_json::from_str(
            r#"{"type":"text_flight","text":"Старый","target_x":100,"target_y":200}"#,
        )
        .expect("legacy TextFlight");
        assert_eq!(
            legacy_flight,
            HudEvent::TextFlight {
                text: "Старый".to_string(),
                target_x: 100,
                target_y: 200,
                caret_height: None,
                dbfs: None,
                duration_s: None,
                target_bounds: None,
                caret_exact: None,
            }
        );

        let minimal_cfg: HudEvent =
            serde_json::from_str(r#"{"type":"config_update"}"#).expect("partial ConfigUpdate");
        assert_eq!(
            minimal_cfg,
            HudEvent::ConfigUpdate {
                appearance: HudAppearance::default(),
                insertion_mode: InsertionMode::default(),
                lang_mode: LangMode::default(),
                hotkey: HotkeyKind::default(),
                strip_trailing_ellipsis: true,
                strip_trailing_period: false,
                sound_enabled: true,
                sound_preset: SoundPreset::default(),
                sound_volume: 80,
                autostart: false,
                persist_history: false,
                microphone: None,
                show_live_text: false,
            }
        );
    }

    #[test]
    fn hud_command_roundtrip_all_variants() {
        let commands = [
            HudCommand::StopAndPaste,
            HudCommand::Cancel,
            HudCommand::StartLockedDictation,
            HudCommand::SetPosition { x: 120, y: -40 },
            HudCommand::ResetPosition,
            HudCommand::UpdateAppearance(HudAppearance::default()),
            HudCommand::SetInsertionMode(InsertionMode::ClipboardPaste),
            HudCommand::SetLangMode(LangMode::EnOnly),
            HudCommand::SetHotkey(HotkeyKind::CapsLock),
            HudCommand::SetStripTrailingEllipsis(false),
            HudCommand::SetStripTrailingPeriod(true),
            HudCommand::SetShowLiveText(true),
            HudCommand::SetSoundEnabled(true),
            HudCommand::SetSoundPreset(SoundPreset::WoodClick),
            HudCommand::SetSoundVolume(55),
            HudCommand::PreviewSound,
            HudCommand::SetAutostart(true),
            HudCommand::SetPersistHistory(true),
            HudCommand::CopyHistoryItem(7),
            HudCommand::ClearHistory,
            HudCommand::StartMicTest,
            HudCommand::StopMicTest,
            HudCommand::OpenSettings,
            HudCommand::TestAnimation,
            HudCommand::OpenDataDir,
            HudCommand::OpenReplacementsFile,
            HudCommand::OpenMascotsDir,
            HudCommand::RefreshCustomPacks,
            HudCommand::RequestExit,
        ];

        for cmd in commands {
            let json = serde_json::to_string(&cmd).expect("serialize HudCommand");
            let back: HudCommand = serde_json::from_str(&json).expect("deserialize HudCommand");
            assert_eq!(back, cmd);
        }
    }

    #[test]
    fn null_hud_sink_is_send_sync() {
        fn assert_sink<T: HudSink>() {}
        assert_sink::<NullHudSink>();
        let sink = NullHudSink;
        sink.send(HudEvent::Hidden);
    }
}
