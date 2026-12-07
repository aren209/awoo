use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use dictator_protocol::{AccentColor, MascotKind, MascotStyle};
use tiny_skia::{
    Color, FillRule, FilterQuality, LineCap, LineJoin, Paint, Path as SkiaPath, PathBuilder,
    Pixmap, PixmapPaint, Stroke, Transform,
};

use crate::spring::Spring;

/// Sprite / expression pose for a mascot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MascotPose {
    Idle,
    Blink,
    Listen,
    Happy,
    Think,
    Sleep,
    HowlInhale,
    HowlStart,
    HowlPeak,
}

/// Decoded sprite sheet for one mascot character (6 base poses + optional 3-frame howl cycle).
#[derive(Clone)]
pub struct MascotSpriteSet {
    pub idle: Pixmap,
    pub blink: Pixmap,
    pub listen: Pixmap,
    pub happy: Pixmap,
    pub think: Pixmap,
    pub sleep: Pixmap,
    pub howl_inhale: Pixmap,
    pub howl_start: Pixmap,
    pub howl_peak: Pixmap,
}

impl MascotSpriteSet {
    /// Returns the sprite for the requested pose.
    pub fn pose(&self, pose: MascotPose) -> &Pixmap {
        match pose {
            MascotPose::Idle => &self.idle,
            MascotPose::Blink => &self.blink,
            MascotPose::Listen => &self.listen,
            MascotPose::Happy => &self.happy,
            MascotPose::Think => &self.think,
            MascotPose::Sleep => &self.sleep,
            MascotPose::HowlInhale => &self.howl_inhale,
            MascotPose::HowlStart => &self.howl_start,
            MascotPose::HowlPeak => &self.howl_peak,
        }
    }
}

macro_rules! load_embedded_species {
    ($slug:expr) => {{
        let idle = Pixmap::decode_png(include_bytes!(concat!(
            "../assets/mascots/",
            $slug,
            "/idle.png"
        )))
        .expect(concat!("decode ", $slug, "/idle.png"));
        let blink = Pixmap::decode_png(include_bytes!(concat!(
            "../assets/mascots/",
            $slug,
            "/blink.png"
        )))
        .expect(concat!("decode ", $slug, "/blink.png"));
        let listen = Pixmap::decode_png(include_bytes!(concat!(
            "../assets/mascots/",
            $slug,
            "/listen.png"
        )))
        .expect(concat!("decode ", $slug, "/listen.png"));
        let happy = Pixmap::decode_png(include_bytes!(concat!(
            "../assets/mascots/",
            $slug,
            "/happy.png"
        )))
        .expect(concat!("decode ", $slug, "/happy.png"));
        let think = Pixmap::decode_png(include_bytes!(concat!(
            "../assets/mascots/",
            $slug,
            "/think.png"
        )))
        .expect(concat!("decode ", $slug, "/think.png"));
        let sleep = Pixmap::decode_png(include_bytes!(concat!(
            "../assets/mascots/",
            $slug,
            "/sleep.png"
        )))
        .expect(concat!("decode ", $slug, "/sleep.png"));
        let howl_inhale = idle.clone();
        let howl_start = listen.clone();
        let howl_peak = listen.clone();
        MascotSpriteSet {
            idle,
            blink,
            listen,
            happy,
            think,
            sleep,
            howl_inhale,
            howl_start,
            howl_peak,
        }
    }};
}

struct BuiltinSprites {
    fox: MascotSpriteSet,
    cheetah: MascotSpriteSet,
    dog: MascotSpriteSet,
    bear: MascotSpriteSet,
    capybara: MascotSpriteSet,
    piglet: MascotSpriteSet,
    cat: MascotSpriteSet,
    panda: MascotSpriteSet,
}

impl BuiltinSprites {
    fn get(&self, kind: MascotKind) -> &MascotSpriteSet {
        match kind {
            MascotKind::Fox => &self.fox,
            MascotKind::Cheetah => &self.cheetah,
            MascotKind::Dog => &self.dog,
            MascotKind::Bear => &self.bear,
            MascotKind::Capybara => &self.capybara,
            MascotKind::Piglet => &self.piglet,
            MascotKind::Cat => &self.cat,
            MascotKind::Panda => &self.panda,
        }
    }
}

fn builtin_sprites() -> &'static BuiltinSprites {
    static CACHE: OnceLock<BuiltinSprites> = OnceLock::new();
    CACHE.get_or_init(|| {
        let mut fox = load_embedded_species!("fox");
        fox.howl_inhale =
            Pixmap::decode_png(include_bytes!("../assets/mascots/fox/howl_inhale.png"))
                .expect("decode fox/howl_inhale.png");
        fox.howl_start =
            Pixmap::decode_png(include_bytes!("../assets/mascots/fox/howl_start.png"))
                .expect("decode fox/howl_start.png");
        fox.howl_peak = Pixmap::decode_png(include_bytes!("../assets/mascots/fox/howl_peak.png"))
            .expect("decode fox/howl_peak.png");
        BuiltinSprites {
            fox,
            cheetah: load_embedded_species!("cheetah"),
            dog: load_embedded_species!("dog"),
            bear: load_embedded_species!("bear"),
            capybara: load_embedded_species!("capybara"),
            piglet: load_embedded_species!("piglet"),
            cat: load_embedded_species!("cat"),
            panda: load_embedded_species!("panda"),
        }
    })
}

/// Returns the built-in 6-pose sprite sheet for `kind`.
pub fn builtin_sprite_set(kind: MascotKind) -> &'static MascotSpriteSet {
    builtin_sprites().get(kind)
}

/// Returns `%LOCALAPPDATA%\Dictator\mascots` if `LOCALAPPDATA` is set.
pub fn custom_mascots_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("Dictator").join("mascots"))
}

fn is_valid_pack_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains(':')
}

/// Loads a custom 6-pose sprite pack from `<root>/<pack_name>/`.
///
/// `idle.png` is required; `blink.png`, `listen.png`, `happy.png`, and `think.png` fall back to
/// `idle.png`, while `sleep.png` falls back to `blink.png` (which falls back to `idle.png`).
pub fn load_custom_pack_from_dir(root: &std::path::Path, pack_name: &str) -> Option<MascotSpriteSet> {
    if !is_valid_pack_name(pack_name) {
        return None;
    }
    let dir = root.join(pack_name);
    let idle_bytes = std::fs::read(dir.join("idle.png")).ok()?;
    let idle = Pixmap::decode_png(&idle_bytes).ok()?;

    let load_or = |file: &str, fallback: &Pixmap| -> Pixmap {
        std::fs::read(dir.join(file))
            .ok()
            .and_then(|bytes| Pixmap::decode_png(&bytes).ok())
            .unwrap_or_else(|| fallback.clone())
    };

    let blink = load_or("blink.png", &idle);
    let listen = load_or("listen.png", &idle);
    let happy = load_or("happy.png", &idle);
    let think = load_or("think.png", &idle);
    let sleep = load_or("sleep.png", &blink);
    let howl_inhale = load_or("howl_inhale.png", &idle);
    let howl_start = load_or("howl_start.png", &listen);
    let howl_peak = load_or("howl_peak.png", &howl_start);

    Some(MascotSpriteSet {
        idle,
        blink,
        listen,
        happy,
        think,
        sleep,
        howl_inhale,
        howl_start,
        howl_peak,
    })
}

static CUSTOM_CACHE: OnceLock<Mutex<HashMap<String, Option<MascotSpriteSet>>>> = OnceLock::new();

fn custom_cache() -> &'static Mutex<HashMap<String, Option<MascotSpriteSet>>> {
    CUSTOM_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clears the cached custom mascot sprite packs so newly added or updated packs are reloaded.
pub fn clear_custom_pack_cache() {
    if let Ok(mut guard) = custom_cache().lock() {
        guard.clear();
    }
}

/// Lists valid custom mascot pack directory names under `root`, sorted alphabetically.
pub fn list_custom_packs_in(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut packs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(|s| s.to_string()) else {
            continue;
        };
        if is_valid_pack_name(&name) && path.join("idle.png").is_file() {
            packs.push(name);
        }
    }
    packs.sort();
    packs
}

/// Lists valid custom mascot pack names in `%LOCALAPPDATA%\Dictator\mascots`.
pub fn list_custom_packs() -> Vec<String> {
    custom_mascots_root()
        .map(|root| list_custom_packs_in(&root))
        .unwrap_or_default()
}

/// Returns the cached `idle.png` `Pixmap` for a custom mascot pack (for Settings previews).
pub fn custom_pack_idle_preview(pack_name: &str) -> Option<Pixmap> {
    cached_custom_pack(pack_name).map(|set| set.idle)
}

fn cached_custom_pack(pack_name: &str) -> Option<MascotSpriteSet> {
    if !is_valid_pack_name(pack_name) {
        return None;
    }
    let cache = custom_cache();
    let mut guard = cache.lock().ok()?;
    if let Some(entry) = guard.get(pack_name) {
        return entry.clone();
    }
    let loaded = custom_mascots_root().and_then(|root| load_custom_pack_from_dir(&root, pack_name));
    guard.insert(pack_name.to_string(), loaded.clone());
    loaded
}

/// High-level mascot activity mode driving `MascotRig`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MascotActivity {
    Idle,
    Listening,
    Processing,
    Done,
    Error,
}

/// Spring-driven procedural animation rig shared across all mascot styles and species.
#[derive(Debug, Clone)]
pub struct MascotRig {
    pub breath_phase: f32,
    pub blink_countdown_s: f32,
    pub blink_active_s: f32,
    blink_rng: u32,
    pub voice_bounce: Spring,
    pub tilt_rad: Spring,
    pub hover_pop: Spring,
    pub squash_x: Spring,
    pub stretch_y: Spring,
    pub gaze_x: Spring,
    pub celebrate: f32,
    pub celebrate_phase: f32,
    pub talk_energy: f32,
    pub idle_elapsed_s: f32,
    pub sleep_zzz_phase: f32,
    pub sleeping: bool,
    pub was_sleeping: bool,
    pub prev_pose: MascotPose,
    pub curr_pose: MascotPose,
    pub pose_blend: f32,
    pub pet_timer_s: f32,
    pub pet_phase: f32,
    pub moon_howl_timer_s: f32,
    pub moon_howl_phase: f32,
    pub moon_howl_from_sleep: bool,
    pub moon_howl_manual: bool,
    pub idle_howl_done: bool,
    pub sleep_howl_elapsed_s: f32,
    pub listen_elapsed_s: f32,
    pub howl_ring_phase: f32,
}

impl Default for MascotRig {
    fn default() -> Self {
        Self {
            breath_phase: 0.0,
            blink_countdown_s: 3.8,
            blink_active_s: 0.0,
            blink_rng: 0x9E37_79B9,
            voice_bounce: Spring::bouncy(0.0),
            tilt_rad: Spring::ui_morph(0.0),
            hover_pop: Spring::bouncy(0.0),
            squash_x: Spring::bouncy(1.0),
            stretch_y: Spring::bouncy(1.0),
            gaze_x: Spring::ui_morph(0.0),
            celebrate: 0.0,
            celebrate_phase: 0.0,
            talk_energy: 0.0,
            idle_elapsed_s: 0.0,
            sleep_zzz_phase: 0.0,
            sleeping: false,
            was_sleeping: false,
            prev_pose: MascotPose::Idle,
            curr_pose: MascotPose::Idle,
            pose_blend: 1.0,
            pet_timer_s: 0.0,
            pet_phase: 0.0,
            moon_howl_timer_s: 0.0,
            moon_howl_phase: 0.0,
            moon_howl_from_sleep: false,
            moon_howl_manual: false,
            idle_howl_done: false,
            sleep_howl_elapsed_s: 0.0,
            listen_elapsed_s: 0.0,
            howl_ring_phase: 0.0,
        }
    }
}

impl MascotRig {
    /// Seconds of unhovered idle before an autonomous moon howl plays.
    pub const IDLE_HOWL_DELAY_S: f32 = 30.0;
    /// Seconds of unhovered idle before the mascot drifts off to sleep.
    pub const IDLE_SLEEP_DELAY_S: f32 = 75.0;
    /// Seconds of continuous sleep before a dreamy companion moon howl plays.
    pub const SLEEP_HOWL_INTERVAL_S: f32 = 55.0;
    /// Total duration of a Moon Howl (`Inhale -> Aa- -> Woo!`) sequence in seconds.
    pub const MOON_HOWL_DURATION_S: f32 = 2.6;
    /// Duration of smooth pose crossfade in seconds (85ms).
    pub const POSE_CROSSFADE_S: f32 = 0.085;

    pub fn new() -> Self {
        Self::default()
    }

    fn next_blink_interval(&mut self) -> f32 {
        // Simple deterministic LCG mapped to 3.5..=5.5 seconds.
        self.blink_rng = self
            .blink_rng
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        let unit = ((self.blink_rng >> 16) as f32) / 65535.0;
        3.5 + unit * 2.0
    }

    /// Snaps pose crossfade immediately to the resolved pose for `activity`.
    pub fn snap_pose(&mut self, activity: MascotActivity) {
        let p = self.resolved_pose(activity);
        self.prev_pose = p;
        self.curr_pose = p;
        self.pose_blend = 1.0;
    }

    /// Triggers a celebration burst (e.g. on `HudEvent::Done`).
    pub fn trigger_celebrate(&mut self) {
        self.celebrate = 1.0;
        self.celebrate_phase = 0.0;
        self.voice_bounce.velocity += 24.0;
        self.squash_x.value = 1.12;
        self.stretch_y.value = 0.90;
    }

    /// Triggers an affectionate petting reaction in Idle (waking from sleep if needed).
    pub fn trigger_pet(&mut self) {
        self.idle_elapsed_s = 0.0;
        self.sleeping = false;
        self.was_sleeping = false;
        self.moon_howl_timer_s = 0.0;
        self.moon_howl_from_sleep = false;
        self.moon_howl_manual = false;
        self.idle_howl_done = false;
        self.sleep_howl_elapsed_s = 0.0;
        self.pet_timer_s = 0.65;
        self.pet_phase = 0.0;
        self.voice_bounce.velocity -= 36.0;
        self.squash_x.value = 1.13;
        self.stretch_y.value = 0.89;
        self.tilt_rad.velocity += 2.2;
    }

    /// Triggers a Moon Howl (`Inhale -> Aa- -> Woo!` with crescent moon, stars, rings, and `awoo`).
    pub fn trigger_moon_howl(&mut self) {
        self.idle_elapsed_s = 0.0;
        self.sleeping = false;
        self.was_sleeping = false;
        self.pet_timer_s = 0.0;
        self.moon_howl_from_sleep = false;
        self.moon_howl_manual = true;
        self.moon_howl_timer_s = Self::MOON_HOWL_DURATION_S;
        self.moon_howl_phase = 0.0;
        self.howl_ring_phase = 0.0;
        self.voice_bounce.velocity -= 18.0;
        self.stretch_y.value = 1.08;
        self.squash_x.value = 0.94;
    }

    /// Returns `true` when a Moon Howl sequence is currently active.
    pub fn is_moon_howling(&self) -> bool {
        self.moon_howl_timer_s > 0.0
    }

    /// Returns normalized Moon Howl progress (`0.0..=1.0`).
    pub fn moon_howl_progress(&self) -> f32 {
        if self.moon_howl_timer_s <= 0.0 {
            0.0
        } else {
            ((Self::MOON_HOWL_DURATION_S - self.moon_howl_timer_s) / Self::MOON_HOWL_DURATION_S)
                .clamp(0.0, 1.0)
        }
    }

    /// Advances rig springs, breath cycle, blink timer, idle sleep/moon-howl timers, and celebration envelope.
    pub fn step(
        &mut self,
        dt: f32,
        activity: MascotActivity,
        audio_level: f32,
        hovered: bool,
    ) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        // Keep wall-clock timers accurate across ~90ms idle ticks while clamping spring substeps.
        let clock_dt = dt.min(0.25);
        let dt = dt.min(0.05);
        let level = audio_level.clamp(0.0, 1.0);

        let was_sleeping = self.was_sleeping || self.sleeping;
        if matches!(activity, MascotActivity::Idle) && !hovered {
            self.idle_elapsed_s =
                (self.idle_elapsed_s + clock_dt).min(Self::IDLE_SLEEP_DELAY_S + 10.0);
            if self.idle_elapsed_s >= Self::IDLE_HOWL_DELAY_S
                && !self.idle_howl_done
                && self.moon_howl_timer_s <= 0.0
                && !self.sleeping
            {
                self.idle_howl_done = true;
                self.moon_howl_from_sleep = false;
                self.moon_howl_manual = false;
                self.moon_howl_timer_s = Self::MOON_HOWL_DURATION_S;
                self.moon_howl_phase = 0.0;
                self.howl_ring_phase = 0.0;
            }
        } else {
            self.idle_elapsed_s = 0.0;
            self.idle_howl_done = false;
            self.sleep_howl_elapsed_s = 0.0;
            if !matches!(activity, MascotActivity::Idle) {
                self.moon_howl_timer_s = 0.0;
                self.moon_howl_from_sleep = false;
                self.moon_howl_manual = false;
            } else if !self.moon_howl_manual {
                self.moon_howl_timer_s = 0.0;
                self.moon_howl_from_sleep = false;
            }
            if was_sleeping {
                self.voice_bounce.velocity -= 10.0;
                self.stretch_y.value = 1.07;
                self.squash_x.value = 0.95;
            }
        }

        let is_sleeping = matches!(activity, MascotActivity::Idle)
            && !hovered
            && self.idle_elapsed_s >= Self::IDLE_SLEEP_DELAY_S
            && !self.moon_howl_manual;
        self.sleeping = is_sleeping;
        self.was_sleeping = is_sleeping;

        if is_sleeping && self.moon_howl_timer_s <= 0.0 {
            self.sleep_howl_elapsed_s += clock_dt;
            if self.sleep_howl_elapsed_s >= Self::SLEEP_HOWL_INTERVAL_S {
                self.sleep_howl_elapsed_s = 0.0;
                self.moon_howl_from_sleep = true;
                self.moon_howl_manual = false;
                self.moon_howl_timer_s = Self::MOON_HOWL_DURATION_S;
                self.moon_howl_phase = 0.0;
                self.howl_ring_phase = 0.0;
            }
        } else if !is_sleeping {
            self.sleep_howl_elapsed_s = 0.0;
        }

        if matches!(activity, MascotActivity::Idle) && self.moon_howl_timer_s > 0.0 {
            self.moon_howl_timer_s = (self.moon_howl_timer_s - clock_dt).max(0.0);
            self.moon_howl_phase += clock_dt * 3.2;
            if self.moon_howl_timer_s <= 0.0 {
                self.moon_howl_from_sleep = false;
                self.moon_howl_manual = false;
            }
        }

        if matches!(activity, MascotActivity::Listening) {
            self.listen_elapsed_s = (self.listen_elapsed_s + clock_dt).min(60.0);
        } else {
            self.listen_elapsed_s = 0.0;
        }

        // Breathing cycle (~0.42 Hz in idle, slower peaceful breathing while sleeping)
        let breath_speed = if is_sleeping {
            1.35
        } else {
            match activity {
                MascotActivity::Idle => 2.6,
                MascotActivity::Listening => 5.2,
                MascotActivity::Processing => 4.2,
                MascotActivity::Done => 6.0,
                MascotActivity::Error => 3.0,
            }
        };
        self.breath_phase = (self.breath_phase + clock_dt * breath_speed) % TAU;

        // Blink timer (3.5..5.5s interval, 160ms blink duration; suppressed while sleeping, howling, or done)
        if is_sleeping && !self.is_moon_howling() {
            self.blink_active_s = 0.0;
            self.sleep_zzz_phase = (self.sleep_zzz_phase + clock_dt * 1.15) % TAU;
        } else if self.is_moon_howling() {
            self.blink_active_s = 0.0;
        } else {
            self.sleep_zzz_phase = 0.0;
            if matches!(activity, MascotActivity::Done) {
                self.blink_active_s = 0.0;
            } else if self.blink_active_s > 0.0 {
                self.blink_active_s = (self.blink_active_s - dt).max(0.0);
            } else {
                self.blink_countdown_s -= clock_dt;
                if self.blink_countdown_s <= 0.0 {
                    self.blink_active_s = 0.160;
                    self.blink_countdown_s = self.next_blink_interval();
                }
            }
        }

        // Smooth talk energy
        let target_talk = if matches!(activity, MascotActivity::Listening) {
            level
        } else {
            0.0
        };
        let talk_rate = if target_talk > self.talk_energy { 18.0 } else { 7.5 };
        self.talk_energy += (target_talk - self.talk_energy) * (talk_rate * dt).min(1.0);

        let spring_pose = self.resolved_pose(activity);
        if (matches!(activity, MascotActivity::Idle) && self.is_moon_howling())
            || (matches!(activity, MascotActivity::Listening)
                && matches!(spring_pose, MascotPose::HowlStart | MascotPose::HowlPeak))
        {
            self.howl_ring_phase = (self.howl_ring_phase + clock_dt * 3.8) % TAU;
        } else {
            self.howl_ring_phase = 0.0;
        }

        // Target spring states
        self.hover_pop.set_target(if hovered { 1.0 } else { 0.0 });
        self.gaze_x.set_target(match activity {
            MascotActivity::Listening => 1.0,
            MascotActivity::Processing => -0.35,
            _ => 0.0,
        });

        let target_tilt = match activity {
            MascotActivity::Listening => match spring_pose {
                MascotPose::HowlInhale => 0.015,
                MascotPose::HowlStart => -0.045 + self.breath_phase.sin() * (0.018 + level * 0.03),
                MascotPose::HowlPeak => -0.085 + self.breath_phase.sin() * (0.02 + level * 0.045),
                _ => -0.055 + (self.breath_phase.sin() * (0.02 + level * 0.045)),
            },
            MascotActivity::Processing => 0.11 + (self.breath_phase.sin() * 0.03),
            MascotActivity::Done => -0.04,
            MascotActivity::Error => 0.08,
            MascotActivity::Idle => {
                if self.is_moon_howling() {
                    match spring_pose {
                        MascotPose::HowlInhale => 0.02,
                        MascotPose::HowlStart => -0.045,
                        _ => -0.085 + (self.moon_howl_phase * 1.8).sin() * 0.015,
                    }
                } else if hovered {
                    -0.06
                } else if is_sleeping {
                    0.055 + self.breath_phase.sin() * 0.015
                } else {
                    self.breath_phase.sin() * 0.018
                }
            }
        };
        self.tilt_rad.set_target(target_tilt);

        let bounce_target = match activity {
            MascotActivity::Listening => -level * 2.2 + (self.breath_phase * 1.5).sin().abs() * level * 1.4,
            MascotActivity::Done => -self.celebrate * 3.0,
            MascotActivity::Idle if self.is_moon_howling() => match spring_pose {
                MascotPose::HowlInhale => 0.6,
                _ => -1.3,
            },
            MascotActivity::Idle if hovered => -1.5,
            _ => 0.0,
        };
        self.voice_bounce.set_target(bounce_target);

        let stretch_bias = if matches!(activity, MascotActivity::Listening) {
            match spring_pose {
                MascotPose::HowlInhale => -0.025,
                MascotPose::HowlPeak => 0.035 + level * 0.055,
                _ => level * 0.085,
            }
        } else if self.celebrate > 0.05 {
            self.celebrate * 0.07
        } else if matches!(activity, MascotActivity::Idle) && self.is_moon_howling() {
            match spring_pose {
                MascotPose::HowlInhale => -0.03,
                MascotPose::HowlStart => 0.03,
                _ => 0.075,
            }
        } else if hovered {
            0.04
        } else {
            self.breath_phase.sin() * 0.015
        };
        self.stretch_y.set_target(1.0 + stretch_bias);
        self.squash_x.set_target(1.0 - stretch_bias * 0.65);

        self.voice_bounce.step(dt);
        self.tilt_rad.step(dt);
        self.hover_pop.step(dt);
        self.squash_x.step(dt);
        self.stretch_y.step(dt);
        self.gaze_x.step(dt);

        if self.celebrate > 0.0 {
            self.celebrate = (self.celebrate - dt / 0.42).max(0.0);
            self.celebrate_phase += dt * 11.0;
        }

        if matches!(activity, MascotActivity::Idle) {
            if self.pet_timer_s > 0.0 {
                self.pet_timer_s = (self.pet_timer_s - clock_dt).max(0.0);
                self.pet_phase += clock_dt * 5.2;
            }
        } else {
            self.pet_timer_s = 0.0;
        }

        let next_pose = self.resolved_pose(activity);
        if next_pose != self.curr_pose {
            self.prev_pose = self.curr_pose;
            self.curr_pose = next_pose;
            self.pose_blend = 0.0;
        }
        if self.pose_blend < 1.0 {
            self.pose_blend = (self.pose_blend + dt / Self::POSE_CROSSFADE_S).min(1.0);
        }
    }

    pub fn is_blinking(&self) -> bool {
        self.blink_active_s > 0.0
    }

    /// Returns `true` when 60 Hz smoothness is helpful (blink, springs moving, celebrate, crossfade, petting, moon howl).
    pub fn needs_high_fps(&self) -> bool {
        self.is_blinking()
            || self.celebrate > 0.01
            || self.pose_blend < 0.999
            || self.pet_timer_s > 0.0
            || self.moon_howl_timer_s > 0.0
            || !self.hover_pop.is_settled(0.005, 0.01)
            || !self.voice_bounce.is_settled(0.03, 0.05)
            || !self.tilt_rad.is_settled(0.01, 0.06)
            || !self.squash_x.is_settled(0.01, 0.04)
    }

    pub fn resolved_pose(&self, activity: MascotActivity) -> MascotPose {
        if matches!(activity, MascotActivity::Done) || self.celebrate > 0.25 || self.pet_timer_s > 0.0 {
            MascotPose::Happy
        } else if matches!(activity, MascotActivity::Processing) {
            MascotPose::Think
        } else if matches!(activity, MascotActivity::Idle) && self.moon_howl_timer_s > 0.0 {
            let elapsed = (Self::MOON_HOWL_DURATION_S - self.moon_howl_timer_s).max(0.0);
            if elapsed < 0.32 {
                MascotPose::HowlInhale
            } else if elapsed < 0.72 {
                MascotPose::HowlStart
            } else {
                MascotPose::HowlPeak
            }
        } else if matches!(activity, MascotActivity::Idle) && self.sleeping {
            MascotPose::Sleep
        } else if self.is_blinking() {
            MascotPose::Blink
        } else if matches!(activity, MascotActivity::Listening) {
            if self.talk_energy > 0.44 {
                MascotPose::HowlPeak
            } else if self.talk_energy > 0.18 {
                MascotPose::HowlStart
            } else if self.talk_energy > 0.06 || self.listen_elapsed_s < 0.22 {
                MascotPose::HowlInhale
            } else {
                MascotPose::Idle
            }
        } else {
            MascotPose::Idle
        }
    }
}

/// Exact convex premultiplied RGBA byte blend into a thread-local scratch buffer.
/// Avoids the 25% background bleed / dark dip of sequential `(1-alpha)` + `alpha` compositing.
fn crossfade_premultiplied_sprites(
    prev: &Pixmap,
    curr: &Pixmap,
    smooth_alpha: f32,
) -> Option<Pixmap> {
    let w = prev.width();
    let h = prev.height();
    if w != curr.width() || h != curr.height() {
        return None;
    }
    let w_c = (smooth_alpha.clamp(0.0, 1.0) * 256.0).round() as u32;
    let w_p = 256 - w_c;

    thread_local! {
        static CROSSFADE_SCRATCH: RefCell<Option<Pixmap>> = const { RefCell::new(None) };
    }

    CROSSFADE_SCRATCH.with(|cell| {
        let mut slot = cell.borrow_mut();
        let needs_alloc = match slot.as_ref() {
            Some(pm) => pm.width() != w || pm.height() != h,
            None => true,
        };
        if needs_alloc {
            *slot = Pixmap::new(w, h);
        }
        let scratch = slot.as_mut()?;
        let p_bytes = prev.data();
        let c_bytes = curr.data();
        let out_bytes = scratch.data_mut();
        for ((&pb, &cb), ob) in p_bytes
            .iter()
            .zip(c_bytes.iter())
            .zip(out_bytes.iter_mut())
        {
            *ob = ((pb as u32 * w_p + cb as u32 * w_c + 128) >> 8) as u8;
        }
        Some(scratch.clone())
    })
}

/// Renders the selected mascot cleanly inside `(cx, cy)` at `target_size` logical px.
///
/// Draws zero opaque frame or orange circle behind the mascot so the Liquid Glass pill
/// background shines cleanly around the character.
#[allow(clippy::too_many_arguments)]
pub fn draw_mascot(
    pixmap: &mut Pixmap,
    kind: MascotKind,
    style: MascotStyle,
    custom_pack: Option<&str>,
    rig: &MascotRig,
    activity: MascotActivity,
    accent: AccentColor,
    cx: f32,
    cy: f32,
    target_size: f32,
    dpi_scale: f32,
) {
    let breath_bob = rig.breath_phase.sin() * 0.65;
    let hover_scale = 1.0 + rig.hover_pop.value * 0.075;
    let sx = rig.squash_x.value * hover_scale;
    let sy = rig.stretch_y.value * hover_scale;
    let draw_cx = cx;
    let draw_cy = cy + rig.voice_bounce.value + breath_bob - rig.hover_pop.value * 0.8;

    match style {
        MascotStyle::Cartoon2d => {
            let custom = custom_pack.and_then(cached_custom_pack);
            let sprites = custom.as_ref().unwrap_or_else(|| builtin_sprite_set(kind));
            let target_pose = rig.resolved_pose(activity);
            let is_crossfading =
                rig.pose_blend < 0.999 && rig.prev_pose != rig.curr_pose && rig.curr_pose == target_pose;

            if is_crossfading {
                let t = rig.pose_blend.clamp(0.0, 1.0);
                let smooth_alpha = t * t * (3.0 - 2.0 * t);
                let prev_sprite = sprites.pose(rig.prev_pose);
                let curr_sprite = sprites.pose(rig.curr_pose);

                if let Some(blended) =
                    crossfade_premultiplied_sprites(prev_sprite, curr_sprite, smooth_alpha)
                {
                    let sw = blended.width().max(1) as f32;
                    let sh = blended.height().max(1) as f32;
                    let base_scale = (target_size / sw.max(sh)) * dpi_scale;
                    let xform = Transform::from_translate(draw_cx * dpi_scale, draw_cy * dpi_scale)
                        .pre_rotate(rig.tilt_rad.value.to_degrees())
                        .pre_scale(base_scale * sx, base_scale * sy)
                        .pre_translate(-sw * 0.5, -sh * 0.5);
                    let paint = PixmapPaint {
                        opacity: 1.0,
                        blend_mode: tiny_skia::BlendMode::SourceOver,
                        quality: FilterQuality::Bilinear,
                    };
                    pixmap.draw_pixmap(0, 0, blended.as_ref(), &paint, xform, None);
                } else {
                    // Dimension mismatch fallback for custom packs with irregular frame sizes.
                    for (sp, op) in [(prev_sprite, 1.0f32), (curr_sprite, smooth_alpha)] {
                        let sw = sp.width().max(1) as f32;
                        let sh = sp.height().max(1) as f32;
                        let base_scale = (target_size / sw.max(sh)) * dpi_scale;
                        let xform =
                            Transform::from_translate(draw_cx * dpi_scale, draw_cy * dpi_scale)
                                .pre_rotate(rig.tilt_rad.value.to_degrees())
                                .pre_scale(base_scale * sx, base_scale * sy)
                                .pre_translate(-sw * 0.5, -sh * 0.5);
                        let paint = PixmapPaint {
                            opacity: op,
                            blend_mode: tiny_skia::BlendMode::SourceOver,
                            quality: FilterQuality::Bilinear,
                        };
                        pixmap.draw_pixmap(0, 0, sp.as_ref(), &paint, xform, None);
                    }
                }
            } else {
                let sprite = sprites.pose(target_pose);
                let sw = sprite.width().max(1) as f32;
                let sh = sprite.height().max(1) as f32;
                let base_scale = (target_size / sw.max(sh)) * dpi_scale;

                let xform = Transform::from_translate(draw_cx * dpi_scale, draw_cy * dpi_scale)
                    .pre_rotate(rig.tilt_rad.value.to_degrees())
                    .pre_scale(base_scale * sx, base_scale * sy)
                    .pre_translate(-sw * 0.5, -sh * 0.5);

                let paint = PixmapPaint {
                    opacity: 1.0,
                    blend_mode: tiny_skia::BlendMode::SourceOver,
                    quality: FilterQuality::Bilinear,
                };
                pixmap.draw_pixmap(0, 0, sprite.as_ref(), &paint, xform, None);
            }
        }
        MascotStyle::VectorMinimal => {
            let unit_scale = (target_size / 36.0) * dpi_scale;
            let xform = Transform::from_translate(draw_cx * dpi_scale, draw_cy * dpi_scale)
                .pre_rotate(rig.tilt_rad.value.to_degrees())
                .pre_scale(unit_scale * sx, unit_scale * sy);

            draw_vector_critter(pixmap, kind, rig, activity, xform);
        }
    }

    if matches!(activity, MascotActivity::Done) || rig.celebrate > 0.08 {
        draw_celebration_sparkles(
            pixmap,
            draw_cx,
            draw_cy,
            target_size,
            rig.celebrate.max(0.6),
            rig.celebrate_phase,
            accent,
            dpi_scale,
        );
    }

    if rig.pet_timer_s > 0.0 {
        draw_pet_hearts_and_sparkles(
            pixmap,
            draw_cx,
            draw_cy,
            target_size,
            rig.pet_timer_s / 0.65,
            rig.pet_phase,
            accent,
            dpi_scale,
        );
    }

    let resolved_pose = rig.resolved_pose(activity);

    if matches!(resolved_pose, MascotPose::Sleep) {
        draw_sleep_zzz(
            pixmap,
            draw_cx,
            draw_cy,
            target_size,
            rig.sleep_zzz_phase,
            accent,
            dpi_scale,
        );
    }

    if matches!(activity, MascotActivity::Idle) && rig.moon_howl_timer_s > 0.0 {
        draw_moon_howl_effects(
            pixmap,
            draw_cx,
            draw_cy,
            target_size,
            rig.moon_howl_progress(),
            rig.moon_howl_phase,
            rig.howl_ring_phase,
            accent,
            dpi_scale,
        );
    } else if matches!(activity, MascotActivity::Listening)
        && matches!(resolved_pose, MascotPose::HowlStart | MascotPose::HowlPeak)
    {
        draw_howl_sound_rings(
            pixmap,
            draw_cx,
            draw_cy,
            target_size,
            rig.howl_ring_phase,
            rig.talk_energy.clamp(0.45, 1.0),
            accent,
            dpi_scale,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_pet_hearts_and_sparkles(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    remaining: f32,
    phase: f32,
    accent: AccentColor,
    dpi_scale: f32,
) {
    let progress = (1.0 - remaining.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    let fade = if progress < 0.10 {
        0.35 + (progress / 0.10) * 0.65
    } else {
        (1.0 - progress) / 0.90
    }
    .clamp(0.0, 1.0);
    if fade <= 0.02 {
        return;
    }

    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let unit = (size / 34.0).max(0.75);
    let hearts = [
        (-0.34f32, -0.44f32, 3.0f32, 0.0f32),
        (0.02, -0.52, 3.4, 0.9),
        (0.35, -0.42, 2.7, 1.7),
    ];

    for (ox, oy, hr, p) in hearts {
        let rise = progress * size * 0.34;
        let sway = (phase + p).sin() * 1.8 * unit;
        let hx = cx + ox * size + sway;
        let hy = cy + oy * size - rise;
        let alpha = (fade * 240.0).round().clamp(0.0, 255.0) as u8;
        if let Some(heart) = mini_heart_path(hx, hy, hr * unit * (0.9 + 0.15 * fade)) {
            let mut paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            paint.set_color_rgba8(251, 113, 133, alpha);
            pixmap.fill_path(&heart, &paint, FillRule::Winding, xform, None);
        }
    }

    let (ar, ag, ab) = accent.rgb();
    let spark_alpha = (fade * 225.0).round().clamp(0.0, 255.0) as u8;
    for (ox, oy, r_mul, p) in [(-0.46f32, -0.26f32, 2.6f32, 0.4f32), (0.46, -0.30, 2.3, 2.1)] {
        let pulse = 0.75 + 0.3 * (phase * 1.4 + p).sin();
        let sx = cx + ox * size;
        let sy = cy + oy * size - progress * size * 0.22;
        if let Some(star) = four_point_star_path(sx, sy, r_mul * unit * pulse, r_mul * 0.34 * unit * pulse) {
            let mut paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            paint.set_color_rgba8(ar, ag, ab, spark_alpha);
            pixmap.fill_path(&star, &paint, FillRule::Winding, xform, None);
        }
    }
}

fn mini_heart_path(cx: f32, cy: f32, r: f32) -> Option<SkiaPath> {
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy + r * 0.95);
    pb.cubic_to(
        cx - r * 1.25,
        cy + r * 0.20,
        cx - r * 1.05,
        cy - r * 0.90,
        cx,
        cy - r * 0.25,
    );
    pb.cubic_to(
        cx + r * 1.05,
        cy - r * 0.90,
        cx + r * 1.25,
        cy + r * 0.20,
        cx,
        cy + r * 0.95,
    );
    pb.close();
    pb.finish()
}

fn draw_sleep_zzz(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    phase: f32,
    accent: AccentColor,
    dpi_scale: f32,
) {
    let (ar, ag, ab) = accent.rgb();
    let r = ((ar as f32 * 0.68) + (238.0 * 0.32)).round().clamp(0.0, 255.0) as u8;
    let g = ((ag as f32 * 0.68) + (246.0 * 0.32)).round().clamp(0.0, 255.0) as u8;
    let b = ((ab as f32 * 0.68) + (255.0 * 0.32)).round().clamp(0.0, 255.0) as u8;

    let origin_x = cx + size * 0.28;
    let origin_y = cy - size * 0.30;
    let unit = (size / 34.0).max(0.75);
    let xform = Transform::from_scale(dpi_scale, dpi_scale);

    for i in 0..3usize {
        let t = ((phase / TAU) + (i as f32) / 3.0).rem_euclid(1.0);
        let fade = (t * std::f32::consts::PI).sin().powf(0.85);
        if fade < 0.06 {
            continue;
        }
        let alpha = (fade * 225.0).round().clamp(0.0, 255.0) as u8;
        let halo_alpha = (fade * 80.0).round().clamp(0.0, 255.0) as u8;

        let gx = origin_x + t * size * 0.28 + (t * 4.2 + i as f32).sin() * 0.9 * unit;
        let gy = origin_y - t * size * 0.36;
        let glyph_scale = (2.3 + t * 2.1) * unit;
        let hw = glyph_scale * 0.48;
        let hh = glyph_scale * 0.56;

        let mut pb = PathBuilder::new();
        pb.move_to(gx - hw, gy - hh);
        pb.line_to(gx + hw, gy - hh);
        pb.line_to(gx - hw, gy + hh);
        pb.line_to(gx + hw, gy + hh);

        if let Some(path) = pb.finish() {
            let stroke_w = (1.15 + t * 0.35) * unit;
            let mut halo_paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            halo_paint.set_color_rgba8(16, 24, 42, halo_alpha);
            pixmap.stroke_path(
                &path,
                &halo_paint,
                &Stroke {
                    width: stroke_w + 1.1 * unit,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                },
                xform,
                None,
            );

            let mut paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            paint.set_color_rgba8(r, g, b, alpha);
            pixmap.stroke_path(
                &path,
                &paint,
                &Stroke {
                    width: stroke_w,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                },
                xform,
                None,
            );
        }
    }
}

fn crescent_moon_path(cx: f32, cy: f32, r: f32) -> Option<SkiaPath> {
    let mut pb = PathBuilder::new();
    let tip_x = cx + r * 0.28;
    let tip_y = r * 0.94;
    pb.move_to(tip_x, cy - tip_y);
    pb.cubic_to(
        cx - r * 0.96,
        cy - r * 0.92,
        cx - r * 0.96,
        cy + r * 0.92,
        tip_x,
        cy + tip_y,
    );
    pb.cubic_to(
        cx - r * 0.26,
        cy + r * 0.56,
        cx - r * 0.26,
        cy - r * 0.56,
        tip_x,
        cy - tip_y,
    );
    pb.close();
    pb.finish()
}

#[allow(clippy::too_many_arguments)]
fn draw_howl_sound_rings(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    ring_phase: f32,
    strength: f32,
    accent: AccentColor,
    dpi_scale: f32,
) {
    let strength = strength.clamp(0.0, 1.0);
    if strength <= 0.02 {
        return;
    }

    let (ar, ag, ab) = accent.rgb();
    let unit = (size / 34.0).max(0.75);
    let origin_x = cx + size * 0.30;
    let origin_y = cy - size * 0.14;

    for i in 0..3usize {
        let t = ((ring_phase / TAU) + (i as f32) / 3.0).rem_euclid(1.0);
        let fade = (t * std::f32::consts::PI).sin().powf(0.8);
        if fade < 0.06 {
            continue;
        }
        let ring_alpha = (fade * strength * 205.0).round().clamp(0.0, 255.0) as u8;
        let rx = (1.9 + t * 3.1) * unit;
        let ry = (1.1 + t * 1.7) * unit;
        let center_x = origin_x + t * size * 0.28;
        let center_y = origin_y - t * size * 0.34;

        let mix = i as f32 / 2.0;
        let cr = ((ar as f32) * (1.0 - mix * 0.45) + 251.0 * (mix * 0.45))
            .round()
            .clamp(0.0, 255.0) as u8;
        let cg = ((ag as f32) * (1.0 - mix * 0.45) + 191.0 * (mix * 0.45))
            .round()
            .clamp(0.0, 255.0) as u8;
        let cb = ((ab as f32) * (1.0 - mix * 0.45) + 88.0 * (mix * 0.45))
            .round()
            .clamp(0.0, 255.0) as u8;

        if let Some(ring) = ellipse_path(0.0, 0.0, rx, ry) {
            let xf = Transform::from_translate(center_x * dpi_scale, center_y * dpi_scale)
                .pre_rotate(-24.0)
                .pre_scale(dpi_scale, dpi_scale);
            let mut paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            paint.set_color_rgba8(cr, cg, cb, ring_alpha);
            pixmap.stroke_path(
                &ring,
                &paint,
                &Stroke {
                    width: (1.05 + t * 0.35) * unit,
                    ..Default::default()
                },
                xf,
                None,
            );
        }
    }

    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let spark_alpha = (strength * 195.0).round().clamp(0.0, 255.0) as u8;
    for (ox, oy, sr, p) in [(0.44f32, -0.36f32, 2.0f32, 0.0f32), (0.52, -0.22, 1.6, 1.9)] {
        let pulse = 0.72 + 0.32 * (ring_phase + p).sin();
        if let Some(star) = four_point_star_path(
            cx + ox * size,
            cy + oy * size,
            sr * unit * pulse,
            sr * 0.34 * unit * pulse,
        ) {
            let mut paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            paint.set_color_rgba8(253, 224, 130, spark_alpha);
            pixmap.fill_path(&star, &paint, FillRule::Winding, xform, None);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_moon_howl_effects(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    progress: f32,
    phase: f32,
    ring_phase: f32,
    accent: AccentColor,
    dpi_scale: f32,
) {
    let progress = progress.clamp(0.0, 1.0);
    let fade = if progress < 0.10 {
        progress / 0.10
    } else if progress > 0.84 {
        (1.0 - progress) / 0.16
    } else {
        1.0
    }
    .clamp(0.0, 1.0);
    if fade <= 0.02 {
        return;
    }

    let unit = (size / 34.0).max(0.75);
    let xform = Transform::from_scale(dpi_scale, dpi_scale);

    // Golden crescent moon & twinkling stars crowning the fox
    let moon_x = cx + size * 0.02;
    let moon_y = cy - size * 0.62 + (phase * 0.65).sin() * 0.8 * unit;
    if let Some(glow) = PathBuilder::from_circle(moon_x, moon_y, 6.0 * unit) {
        let mut gp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        gp.set_color_rgba8(251, 191, 36, (fade * 58.0).round().clamp(0.0, 255.0) as u8);
        pixmap.fill_path(&glow, &gp, FillRule::Winding, xform, None);
    }
    if let Some(moon) = crescent_moon_path(moon_x, moon_y, 3.65 * unit) {
        let mut mp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        mp.set_color_rgba8(253, 224, 118, (fade * 245.0).round().clamp(0.0, 255.0) as u8);
        pixmap.fill_path(&moon, &mp, FillRule::Winding, xform, None);
    }

    let stars = [
        (-0.22f32, -0.54f32, 2.4f32, 0.3f32),
        (0.24, -0.54, 2.2, 1.8),
        (-0.08, -0.72, 1.8, 3.2),
    ];
    for (ox, oy, sr, p) in stars {
        let pulse = 0.72 + 0.34 * (phase * 1.3 + p).sin();
        let alpha = (fade * 230.0 * pulse.min(1.0)).round().clamp(0.0, 255.0) as u8;
        if let Some(star) = four_point_star_path(
            cx + ox * size,
            cy + oy * size,
            sr * unit * pulse,
            sr * 0.35 * unit * pulse,
        ) {
            let mut sp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            sp.set_color_rgba8(254, 240, 138, alpha);
            pixmap.fill_path(&star, &sp, FillRule::Winding, xform, None);
        }
    }

    // Rising sound rings & soft "awoo" text during Aa- / Woo! phases
    if progress >= 0.14 {
        let vocal_fade = (((progress - 0.14) / 0.14).min(1.0) * fade).clamp(0.0, 1.0);
        draw_howl_sound_rings(
            pixmap,
            cx,
            cy,
            size,
            ring_phase,
            vocal_fade,
            accent,
            dpi_scale,
        );

        if let Some(font) = crate::renderer::cached_semibold_font() {
            let rise = ((progress - 0.14) / 0.86).clamp(0.0, 1.0);
            let tx = cx + size * 0.24 + rise * size * 0.12;
            let ty = cy - size * 0.22 - rise * size * 0.18;
            let font_px = 6.6 * unit;
            crate::renderer::draw_text_line(
                pixmap,
                font,
                "awoo",
                tx + 0.45,
                ty + 0.45,
                font_px,
                dpi_scale,
                (16, 24, 42),
                vocal_fade * 0.55,
            );
            crate::renderer::draw_text_line(
                pixmap,
                font,
                "awoo",
                tx,
                ty,
                font_px,
                dpi_scale,
                (253, 224, 130),
                vocal_fade * 0.95,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_celebration_sparkles(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    strength: f32,
    phase: f32,
    accent: AccentColor,
    dpi_scale: f32,
) {
    let (ar, ag, ab) = accent.rgb();
    let alpha = (strength.clamp(0.0, 1.0) * 235.0) as u8;
    let r = size * 0.48;
    let offsets = [
        (-r * 0.78, -r * 0.65, 3.2, 0.0),
        (r * 0.80, -r * 0.58, 2.8, 1.8),
        (r * 0.68, r * 0.52, 2.3, 3.5),
    ];

    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    for (ox, oy, star_r, p) in offsets {
        let pulse = 0.75 + 0.35 * (phase + p).sin();
        let sx = cx + ox;
        let sy = cy + oy - (1.0 - strength) * 2.5;
        if let Some(star) = four_point_star_path(sx, sy, star_r * pulse, star_r * 0.34 * pulse) {
            let mut paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            paint.set_color_rgba8(ar, ag, ab, alpha);
            pixmap.fill_path(&star, &paint, FillRule::Winding, xform, None);
        }
    }
}

fn four_point_star_path(cx: f32, cy: f32, outer: f32, inner: f32) -> Option<SkiaPath> {
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - outer);
    pb.line_to(cx + inner, cy - inner);
    pb.line_to(cx + outer, cy);
    pb.line_to(cx + inner, cy + inner);
    pb.line_to(cx, cy + outer);
    pb.line_to(cx - inner, cy + inner);
    pb.line_to(cx - outer, cy);
    pb.line_to(cx - inner, cy - inner);
    pb.close();
    pb.finish()
}

struct SpeciesPalette {
    base: (u8, u8, u8),
    cel_shade: (u8, u8, u8),
    muzzle: (u8, u8, u8),
    inner_ear: (u8, u8, u8),
    ear_tip: (u8, u8, u8),
}

fn palette_for(kind: MascotKind) -> SpeciesPalette {
    match kind {
        MascotKind::Fox => SpeciesPalette {
            base: (238, 120, 46),
            cel_shade: (196, 86, 28),
            muzzle: (254, 240, 222),
            inner_ear: (252, 208, 174),
            ear_tip: (52, 34, 26),
        },
        MascotKind::Cheetah => SpeciesPalette {
            base: (242, 184, 72),
            cel_shade: (212, 148, 46),
            muzzle: (255, 244, 222),
            inner_ear: (252, 208, 178),
            ear_tip: (58, 40, 28),
        },
        MascotKind::Bear => SpeciesPalette {
            base: (186, 118, 66),
            cel_shade: (146, 86, 44),
            muzzle: (244, 219, 188),
            inner_ear: (236, 178, 148),
            ear_tip: (146, 86, 44),
        },
        MascotKind::Capybara => SpeciesPalette {
            base: (181, 137, 98),
            cel_shade: (142, 102, 68),
            muzzle: (212, 172, 134),
            inner_ear: (126, 88, 58),
            ear_tip: (116, 80, 52),
        },
        MascotKind::Piglet => SpeciesPalette {
            base: (255, 194, 204),
            cel_shade: (240, 152, 168),
            muzzle: (255, 148, 168),
            inner_ear: (242, 132, 154),
            ear_tip: (240, 152, 168),
        },
        MascotKind::Cat => SpeciesPalette {
            base: (244, 170, 82),
            cel_shade: (212, 132, 48),
            muzzle: (255, 245, 232),
            inner_ear: (249, 176, 184),
            ear_tip: (212, 132, 48),
        },
        MascotKind::Panda => SpeciesPalette {
            base: (250, 246, 238),
            cel_shade: (223, 216, 206),
            muzzle: (255, 252, 248),
            inner_ear: (59, 45, 40),
            ear_tip: (59, 45, 40),
        },
        MascotKind::Dog => SpeciesPalette {
            base: (248, 246, 242),
            cel_shade: (218, 214, 208),
            muzzle: (255, 253, 250),
            inner_ear: (86, 76, 70),
            ear_tip: (50, 42, 38),
        },
    }
}

/// Gravity Falls inspired procedural cel-shaded vector mascot (`-18..+18` local coords).
fn draw_vector_critter(
    pixmap: &mut Pixmap,
    kind: MascotKind,
    rig: &MascotRig,
    activity: MascotActivity,
    xform: Transform,
) {
    let pal = palette_for(kind);
    let ink = Color::from_rgba8(54, 32, 22, 248);
    let ink_stroke = Stroke {
        width: 1.45,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    let thin_ink = Stroke {
        width: 1.0,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };

    // 1. Ears (species-specific silhouette)
    draw_critter_ears(pixmap, kind, &pal, ink, &ink_stroke, xform);

    // 2. Main head silhouette + 2-tone cel crescent
    let head_rx = match kind {
        MascotKind::Capybara => 13.6,
        MascotKind::Piglet => 13.2,
        MascotKind::Fox => 12.8,
        _ => 12.6,
    };
    let head_ry = match kind {
        MascotKind::Capybara => 10.6,
        _ => 11.4,
    };
    let head_cy = 1.6;

    if let Some(head_path) = ellipse_path(0.0, head_cy, head_rx, head_ry) {
        let mut base_paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        base_paint.set_color_rgba8(pal.base.0, pal.base.1, pal.base.2, 255);
        pixmap.fill_path(&head_path, &base_paint, FillRule::Winding, xform, None);

        // Lower-right cel shadow crescent
        if let Some(shade_path) = ellipse_path(1.6, head_cy + 2.4, head_rx * 0.92, head_ry * 0.85) {
            let mut shade_paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            shade_paint.set_color_rgba8(pal.cel_shade.0, pal.cel_shade.1, pal.cel_shade.2, 195);
            pixmap.fill_path(&shade_path, &shade_paint, FillRule::Winding, xform, None);
        }
        // Re-fill upper-left lit dome so cel boundary stays crisp inside head
        if let Some(lit_path) = ellipse_path(-1.2, head_cy - 1.3, head_rx * 0.92, head_ry * 0.86) {
            pixmap.fill_path(&lit_path, &base_paint, FillRule::Winding, xform, None);
        }

        // Fox fluffy cheek tufts & scruffy crown tuft
        if matches!(kind, MascotKind::Fox) {
            draw_fox_cheek_tufts(pixmap, &pal, ink, &thin_ink, xform);
            draw_fox_head_tuft(pixmap, &pal, ink, &thin_ink, xform);
        }

        // Cheetah golden spots & tear-mark stripes
        if matches!(kind, MascotKind::Cheetah) {
            draw_cheetah_markings(pixmap, xform);
        }

        // Panda dark eye patches
        if matches!(kind, MascotKind::Panda) {
            draw_panda_patches(pixmap, xform);
        }

        // Dog left dark eye patch
        if matches!(kind, MascotKind::Dog) {
            draw_dog_patch(pixmap, xform);
        }

        // Cat forehead tabby marks
        if matches!(kind, MascotKind::Cat) {
            draw_cat_markings(pixmap, xform);
        }

        // Head outline
        let mut ink_paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        ink_paint.set_color(ink);
        pixmap.stroke_path(&head_path, &ink_paint, &ink_stroke, xform, None);
    }

    // 3. Rosy cheeks
    for side in [-1.0f32, 1.0] {
        if let Some(cheek) = ellipse_path(side * 7.6, 4.3, 2.5, 1.55) {
            let mut blush = Paint {
                anti_alias: true,
                ..Default::default()
            };
            blush.set_color_rgba8(255, 134, 118, 155);
            pixmap.fill_path(&cheek, &blush, FillRule::Winding, xform, None);
        }
    }

    // 4. Muzzle / snout
    draw_critter_muzzle(pixmap, kind, &pal, rig, activity, ink, &thin_ink, xform);

    // 4b. Dog nose-bridge bandage
    if matches!(kind, MascotKind::Dog) {
        draw_dog_bandage(pixmap, ink, &thin_ink, xform);
    }

    // 5. Eyes
    draw_critter_eyes(pixmap, kind, rig, activity, ink, &ink_stroke, xform);

    // 6. Capybara bouncing tangerine on head!
    if matches!(kind, MascotKind::Capybara) {
        let bounce = rig.talk_energy * 2.1 + (rig.breath_phase * 2.0).sin() * 0.35;
        let ty = -10.8 - bounce;
        if let Some(yuzu) = PathBuilder::from_circle(0.5, ty, 3.3) {
            let mut ypaint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            ypaint.set_color_rgba8(248, 148, 32, 255);
            pixmap.fill_path(&yuzu, &ypaint, FillRule::Winding, xform, None);
            let mut opaint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            opaint.set_color(ink);
            pixmap.stroke_path(&yuzu, &opaint, &thin_ink, xform, None);
        }
        if let Some(leaf) = ellipse_path(2.7, ty - 2.8, 2.0, 1.0) {
            let mut lpaint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            lpaint.set_color_rgba8(82, 178, 72, 255);
            pixmap.fill_path(&leaf, &lpaint, FillRule::Winding, xform, None);
        }
    }
}

fn draw_critter_ears(
    pixmap: &mut Pixmap,
    kind: MascotKind,
    pal: &SpeciesPalette,
    ink: Color,
    ink_stroke: &Stroke,
    xform: Transform,
) {
    let mut base_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    base_paint.set_color_rgba8(pal.base.0, pal.base.1, pal.base.2, 255);

    let mut inner_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    inner_paint.set_color_rgba8(pal.inner_ear.0, pal.inner_ear.1, pal.inner_ear.2, 255);

    let mut tip_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    tip_paint.set_color_rgba8(pal.ear_tip.0, pal.ear_tip.1, pal.ear_tip.2, 255);

    let mut ink_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    ink_paint.set_color(ink);

    match kind {
        MascotKind::Bear | MascotKind::Panda => {
            for side in [-1.0f32, 1.0] {
                if let Some(outer) = PathBuilder::from_circle(side * 9.2, -7.8, 4.4) {
                    let paint = if matches!(kind, MascotKind::Panda) {
                        &tip_paint
                    } else {
                        &base_paint
                    };
                    pixmap.fill_path(&outer, paint, FillRule::Winding, xform, None);
                    pixmap.stroke_path(&outer, &ink_paint, ink_stroke, xform, None);
                }
                if matches!(kind, MascotKind::Bear) {
                    if let Some(inner) = PathBuilder::from_circle(side * 9.2, -7.6, 2.3) {
                        pixmap.fill_path(&inner, &inner_paint, FillRule::Winding, xform, None);
                    }
                }
            }
        }
        MascotKind::Capybara => {
            for side in [-1.0f32, 1.0] {
                if let Some(ear) = ellipse_path(side * 10.6, -6.2, 3.0, 2.4) {
                    pixmap.fill_path(&ear, &tip_paint, FillRule::Winding, xform, None);
                    pixmap.stroke_path(&ear, &ink_paint, ink_stroke, xform, None);
                }
            }
        }
        MascotKind::Piglet => {
            for side in [-1.0f32, 1.0] {
                let mut pb = PathBuilder::new();
                pb.move_to(side * 6.0, -7.8);
                pb.quad_to(side * 12.6, -12.6, side * 13.5, -5.2);
                pb.quad_to(side * 10.2, -4.4, side * 7.8, -6.4);
                pb.close();
                if let Some(ear) = pb.finish() {
                    pixmap.fill_path(&ear, &base_paint, FillRule::Winding, xform, None);
                    pixmap.stroke_path(&ear, &ink_paint, ink_stroke, xform, None);
                }
            }
        }
        MascotKind::Fox => {
            // Asymmetric ears: tall perked left ear + slightly tilted scruffy right ear
            let ear_specs = [(-1.0f32, -15.6f32, 10.8f32), (1.0f32, -13.2f32, 12.2f32)];
            for (side, tip_y, tip_x_abs) in ear_specs {
                let mut pb = PathBuilder::new();
                pb.move_to(side * 4.2, -7.5);
                pb.line_to(side * tip_x_abs, tip_y);
                pb.line_to(side * 12.4, -4.4);
                pb.close();
                if let Some(ear) = pb.finish() {
                    pixmap.fill_path(&ear, &base_paint, FillRule::Winding, xform, None);
                    let mut tip = PathBuilder::new();
                    tip.move_to(side * (tip_x_abs - 2.4), tip_y + 3.1);
                    tip.line_to(side * tip_x_abs, tip_y);
                    tip.line_to(side * (tip_x_abs + 0.7), tip_y + 4.1);
                    tip.close();
                    if let Some(tpath) = tip.finish() {
                        pixmap.fill_path(&tpath, &tip_paint, FillRule::Winding, xform, None);
                    }
                    pixmap.stroke_path(&ear, &ink_paint, ink_stroke, xform, None);
                }
                let mut ipb = PathBuilder::new();
                ipb.move_to(side * 6.0, -7.3);
                ipb.line_to(side * (tip_x_abs - 0.8), tip_y + 3.4);
                ipb.line_to(side * 10.5, -5.8);
                ipb.close();
                if let Some(inner) = ipb.finish() {
                    pixmap.fill_path(&inner, &inner_paint, FillRule::Winding, xform, None);
                }
            }
        }
        MascotKind::Cheetah => {
            // Rounded cheetah ears with dark outer rim and warm cream inner ear
            for side in [-1.0f32, 1.0] {
                if let Some(outer) = ellipse_path(side * 9.5, -8.3, 4.1, 3.8) {
                    pixmap.fill_path(&outer, &tip_paint, FillRule::Winding, xform, None);
                    pixmap.stroke_path(&outer, &ink_paint, ink_stroke, xform, None);
                }
                if let Some(mid) = ellipse_path(side * 9.2, -8.0, 3.0, 2.7) {
                    pixmap.fill_path(&mid, &base_paint, FillRule::Winding, xform, None);
                }
                if let Some(inner) = ellipse_path(side * 9.0, -7.7, 2.0, 1.8) {
                    pixmap.fill_path(&inner, &inner_paint, FillRule::Winding, xform, None);
                }
            }
        }
        MascotKind::Cat => {
            let ear_h = -14.0;
            for side in [-1.0f32, 1.0] {
                let mut pb = PathBuilder::new();
                pb.move_to(side * 4.2, -7.5);
                pb.line_to(side * 10.8, ear_h);
                pb.line_to(side * 12.2, -4.6);
                pb.close();
                if let Some(ear) = pb.finish() {
                    pixmap.fill_path(&ear, &base_paint, FillRule::Winding, xform, None);
                    pixmap.stroke_path(&ear, &ink_paint, ink_stroke, xform, None);
                }
                let mut ipb = PathBuilder::new();
                ipb.move_to(side * 6.0, -7.3);
                ipb.line_to(side * 9.8, ear_h + 3.4);
                ipb.line_to(side * 10.4, -5.8);
                ipb.close();
                if let Some(inner) = ipb.finish() {
                    pixmap.fill_path(&inner, &inner_paint, FillRule::Winding, xform, None);
                }
            }
        }
        MascotKind::Dog => {
            // Left ear: tall perked charcoal ear
            let mut lpb = PathBuilder::new();
            lpb.move_to(-4.5, -7.8);
            lpb.line_to(-10.8, -15.6);
            lpb.line_to(-12.2, -4.4);
            lpb.close();
            if let Some(ear) = lpb.finish() {
                pixmap.fill_path(&ear, &tip_paint, FillRule::Winding, xform, None);
                pixmap.stroke_path(&ear, &ink_paint, ink_stroke, xform, None);
            }
            let mut lipb = PathBuilder::new();
            lipb.move_to(-6.2, -7.4);
            lipb.line_to(-9.8, -12.0);
            lipb.line_to(-10.4, -5.8);
            lipb.close();
            if let Some(inner) = lipb.finish() {
                pixmap.fill_path(&inner, &inner_paint, FillRule::Winding, xform, None);
            }

            // Right ear: cute folded/floppy charcoal ear
            let mut rpb = PathBuilder::new();
            rpb.move_to(5.4, -8.4);
            rpb.quad_to(11.8, -13.8, 14.5, -7.4);
            rpb.quad_to(13.2, -4.6, 10.6, -6.2);
            rpb.quad_to(8.8, -6.6, 7.6, -6.8);
            rpb.close();
            if let Some(flop) = rpb.finish() {
                pixmap.fill_path(&flop, &tip_paint, FillRule::Winding, xform, None);
                pixmap.stroke_path(&flop, &ink_paint, ink_stroke, xform, None);
            }
        }
    }
}

fn draw_fox_cheek_tufts(
    pixmap: &mut Pixmap,
    pal: &SpeciesPalette,
    ink: Color,
    thin_ink: &Stroke,
    xform: Transform,
) {
    let mut paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    paint.set_color_rgba8(pal.muzzle.0, pal.muzzle.1, pal.muzzle.2, 245);
    let mut ink_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    ink_paint.set_color(ink);

    for side in [-1.0f32, 1.0] {
        let mut pb = PathBuilder::new();
        pb.move_to(side * 6.0, 2.2);
        pb.quad_to(side * 14.5, 2.8, side * 13.8, 6.2);
        pb.quad_to(side * 10.5, 9.8, side * 4.5, 9.5);
        pb.close();
        if let Some(tuft) = pb.finish() {
            pixmap.fill_path(&tuft, &paint, FillRule::Winding, xform, None);
            pixmap.stroke_path(&tuft, &ink_paint, thin_ink, xform, None);
        }
    }
}

fn draw_fox_head_tuft(
    pixmap: &mut Pixmap,
    pal: &SpeciesPalette,
    ink: Color,
    thin_ink: &Stroke,
    xform: Transform,
) {
    let mut paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    paint.set_color_rgba8(pal.base.0, pal.base.1, pal.base.2, 255);
    let mut ink_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    ink_paint.set_color(ink);

    let mut pb = PathBuilder::new();
    pb.move_to(-3.2, -9.2);
    pb.quad_to(-1.2, -13.6, 0.8, -10.5);
    pb.quad_to(2.4, -14.2, 3.8, -9.0);
    pb.close();
    if let Some(tuft) = pb.finish() {
        pixmap.fill_path(&tuft, &paint, FillRule::Winding, xform, None);
        pixmap.stroke_path(&tuft, &ink_paint, thin_ink, xform, None);
    }
}

fn draw_cheetah_markings(pixmap: &mut Pixmap, xform: Transform) {
    let mut spot_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    spot_paint.set_color_rgba8(62, 42, 26, 225);

    // Baby cheetah spots on forehead and cheeks
    let spots = [
        (-4.2f32, -5.8f32, 1.0f32),
        (-1.4, -7.2, 1.15),
        (1.9, -6.9, 1.05),
        (4.5, -5.4, 0.95),
        (-8.8, -1.6, 0.9),
        (8.9, -1.5, 0.9),
        (-9.2, 2.2, 1.05),
        (9.2, 2.2, 1.05),
    ];
    for (sx, sy, sr) in spots {
        if let Some(dot) = PathBuilder::from_circle(sx, sy, sr) {
            pixmap.fill_path(&dot, &spot_paint, FillRule::Winding, xform, None);
        }
    }

    // Iconic dark tear-mark stripes curving from inner eyes down past the muzzle
    let tear_stroke = Stroke {
        width: 1.35,
        line_cap: LineCap::Round,
        ..Default::default()
    };
    for side in [-1.0f32, 1.0] {
        let mut pb = PathBuilder::new();
        pb.move_to(side * 3.1, 1.0);
        pb.quad_to(side * 3.9, 3.6, side * 3.0, 6.4);
        if let Some(tear) = pb.finish() {
            pixmap.stroke_path(&tear, &spot_paint, &tear_stroke, xform, None);
        }
    }
}

fn draw_panda_patches(pixmap: &mut Pixmap, xform: Transform) {
    let mut paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    paint.set_color_rgba8(56, 42, 37, 240);
    for side in [-1.0f32, 1.0] {
        if let Some(patch) = ellipse_path(side * 4.7, 0.2, 3.6, 4.1) {
            pixmap.fill_path(&patch, &paint, FillRule::Winding, xform, None);
        }
    }
}

fn draw_dog_patch(pixmap: &mut Pixmap, xform: Transform) {
    let mut paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    paint.set_color_rgba8(50, 42, 38, 245);
    if let Some(patch) = ellipse_path(-4.7, 0.1, 3.7, 4.0) {
        pixmap.fill_path(&patch, &paint, FillRule::Winding, xform, None);
    }
    if let Some(tuft) = ellipse_path(-6.6, 3.4, 0.9, 1.5) {
        pixmap.fill_path(&tuft, &paint, FillRule::Winding, xform, None);
    }
}

fn draw_dog_bandage(pixmap: &mut Pixmap, ink: Color, thin_ink: &Stroke, xform: Transform) {
    let mut fill = Paint {
        anti_alias: true,
        ..Default::default()
    };
    fill.set_color_rgba8(230, 194, 152, 255);
    let mut ink_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    ink_paint.set_color(ink);

    let mut pb = PathBuilder::new();
    pb.move_to(-2.3, 1.0);
    pb.quad_to(0.0, 0.2, 2.3, 1.0);
    pb.quad_to(2.6, 1.8, 2.3, 2.4);
    pb.quad_to(0.0, 1.8, -2.3, 2.4);
    pb.quad_to(-2.6, 1.8, -2.3, 1.0);
    pb.close();
    if let Some(bandage) = pb.finish() {
        pixmap.fill_path(&bandage, &fill, FillRule::Winding, xform, None);
        pixmap.stroke_path(&bandage, &ink_paint, thin_ink, xform, None);
    }
}

fn draw_cat_markings(pixmap: &mut Pixmap, xform: Transform) {
    let mut paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    paint.set_color_rgba8(194, 108, 34, 210);
    let stroke = Stroke {
        width: 1.35,
        line_cap: LineCap::Round,
        ..Default::default()
    };
    for ox in [-2.4f32, 0.0, 2.4] {
        let mut pb = PathBuilder::new();
        pb.move_to(ox, -9.0);
        pb.line_to(ox * 0.8, -5.8);
        if let Some(p) = pb.finish() {
            pixmap.stroke_path(&p, &paint, &stroke, xform, None);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_critter_muzzle(
    pixmap: &mut Pixmap,
    kind: MascotKind,
    pal: &SpeciesPalette,
    rig: &MascotRig,
    activity: MascotActivity,
    ink: Color,
    thin_ink: &Stroke,
    xform: Transform,
) {
    let mut muzzle_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    muzzle_paint.set_color_rgba8(pal.muzzle.0, pal.muzzle.1, pal.muzzle.2, 248);

    let mut ink_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    ink_paint.set_color(ink);

    match kind {
        MascotKind::Piglet => {
            if let Some(snout) = ellipse_path(0.0, 4.2, 4.7, 3.2) {
                pixmap.fill_path(&snout, &muzzle_paint, FillRule::Winding, xform, None);
                pixmap.stroke_path(&snout, &ink_paint, thin_ink, xform, None);
            }
            for side in [-1.0f32, 1.0] {
                if let Some(nostril) = ellipse_path(side * 1.6, 4.1, 0.8, 1.2) {
                    pixmap.fill_path(&nostril, &ink_paint, FillRule::Winding, xform, None);
                }
            }
        }
        MascotKind::Capybara => {
            if let Some(snout) = ellipse_path(0.0, 4.6, 5.4, 3.8) {
                pixmap.fill_path(&snout, &muzzle_paint, FillRule::Winding, xform, None);
                pixmap.stroke_path(&snout, &ink_paint, thin_ink, xform, None);
            }
            for side in [-1.0f32, 1.0] {
                if let Some(nostril) = PathBuilder::from_circle(side * 2.1, 2.7, 0.75) {
                    pixmap.fill_path(&nostril, &ink_paint, FillRule::Winding, xform, None);
                }
            }
        }
        _ => {
            if let Some(muzzle) = ellipse_path(0.0, 4.6, 5.0, 3.6) {
                pixmap.fill_path(&muzzle, &muzzle_paint, FillRule::Winding, xform, None);
            }
            if let Some(nose) = ellipse_path(0.0, 3.0, 2.1, 1.35) {
                pixmap.fill_path(&nose, &ink_paint, FillRule::Winding, xform, None);
            }
        }
    }

    // Mouth (opens when listening energetically, pensive on Think, calm tiny on Sleep, happy smile otherwise)
    let pose = rig.resolved_pose(activity);
    let open = if matches!(pose, MascotPose::HowlPeak) {
        2.0
    } else if matches!(pose, MascotPose::HowlStart) {
        1.25
    } else if matches!(activity, MascotActivity::Listening) {
        (rig.talk_energy * 2.4).clamp(0.0, 2.4)
    } else {
        0.0
    };

    if open > 0.45 {
        let rx = if matches!(pose, MascotPose::HowlPeak) {
            1.75
        } else {
            2.1
        };
        if let Some(mouth) = ellipse_path(0.0, 6.8 + open * 0.25, rx, 0.8 + open * 0.7) {
            let mut mp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            mp.set_color_rgba8(148, 48, 42, 245);
            pixmap.fill_path(&mouth, &mp, FillRule::Winding, xform, None);
            pixmap.stroke_path(&mouth, &ink_paint, thin_ink, xform, None);
        }
    } else if !matches!(kind, MascotKind::Piglet) {
        let mut pb = PathBuilder::new();
        match pose {
            MascotPose::Think => {
                pb.move_to(-1.5, 6.5);
                pb.quad_to(0.2, 5.9, 1.8, 6.6);
            }
            MascotPose::HowlInhale => {
                pb.move_to(-1.1, 6.6);
                pb.quad_to(0.0, 5.8, 1.1, 6.6);
            }
            MascotPose::Sleep => {
                pb.move_to(-1.2, 6.4);
                pb.quad_to(0.0, 7.0, 1.2, 6.4);
            }
            _ => {
                pb.move_to(-2.6, 6.2);
                pb.quad_to(-1.2, 7.6, 0.0, 5.9);
                pb.quad_to(1.2, 7.6, 2.6, 6.2);
            }
        }
        if let Some(smile) = pb.finish() {
            pixmap.stroke_path(&smile, &ink_paint, thin_ink, xform, None);
        }
    }

    if matches!(kind, MascotKind::Cat) {
        for side in [-1.0f32, 1.0] {
            for wy in [3.2f32, 5.0] {
                let mut wpb = PathBuilder::new();
                wpb.move_to(side * 6.5, wy);
                wpb.line_to(side * 12.6, wy - 0.5);
                if let Some(w) = wpb.finish() {
                    pixmap.stroke_path(&w, &ink_paint, thin_ink, xform, None);
                }
            }
        }
    }
}

fn draw_critter_eyes(
    pixmap: &mut Pixmap,
    kind: MascotKind,
    rig: &MascotRig,
    activity: MascotActivity,
    ink: Color,
    ink_stroke: &Stroke,
    xform: Transform,
) {
    let mut ink_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    ink_paint.set_color(ink);

    let pose = rig.resolved_pose(activity);
    let happy = matches!(pose, MascotPose::Happy | MascotPose::HowlPeak);
    let sleeping = matches!(pose, MascotPose::Sleep);
    let blinking = matches!(pose, MascotPose::Blink | MascotPose::HowlStart);
    let thinking = matches!(pose, MascotPose::Think);

    for side in [-1.0f32, 1.0] {
        let ex = side * 4.6;
        let ey = 0.1;

        if happy {
            let mut pb = PathBuilder::new();
            pb.move_to(ex - 2.3, ey + 0.6);
            pb.quad_to(ex, ey - 2.5, ex + 2.3, ey + 0.6);
            if let Some(arc) = pb.finish() {
                pixmap.stroke_path(&arc, &ink_paint, ink_stroke, xform, None);
            }
            continue;
        }

        if sleeping {
            let mut pb = PathBuilder::new();
            pb.move_to(ex - 2.4, ey - 0.1);
            pb.quad_to(ex, ey + 1.9, ex + 2.4, ey - 0.1);
            if let Some(arc) = pb.finish() {
                pixmap.stroke_path(&arc, &ink_paint, ink_stroke, xform, None);
            }
            let mut lash = PathBuilder::new();
            lash.move_to(ex + side * 2.1, ey + 0.2);
            lash.line_to(ex + side * 2.9, ey + 0.9);
            if let Some(l) = lash.finish() {
                pixmap.stroke_path(
                    &l,
                    &ink_paint,
                    &Stroke {
                        width: 0.9,
                        line_cap: LineCap::Round,
                        ..Default::default()
                    },
                    xform,
                    None,
                );
            }
            continue;
        }

        if blinking {
            let mut pb = PathBuilder::new();
            pb.move_to(ex - 2.3, ey + 0.2);
            pb.quad_to(ex, ey + 1.5, ex + 2.3, ey + 0.2);
            if let Some(arc) = pb.finish() {
                pixmap.stroke_path(&arc, &ink_paint, ink_stroke, xform, None);
            }
            continue;
        }

        // Big Gravity Falls expressive sclera + pupil + dual catchlight
        let eye_r = if matches!(kind, MascotKind::Capybara) {
            2.15
        } else {
            2.55
        };
        if let Some(sclera) = PathBuilder::from_circle(ex, ey, eye_r) {
            let mut sp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            sp.set_color_rgba8(255, 253, 247, 255);
            pixmap.fill_path(&sclera, &sp, FillRule::Winding, xform, None);
            pixmap.stroke_path(
                &sclera,
                &ink_paint,
                &Stroke {
                    width: 0.9,
                    ..Default::default()
                },
                xform,
                None,
            );
        }

        let px = ex + rig.gaze_x.value * 0.65 + if thinking { 0.35 } else { 0.0 };
        let py = ey + if thinking { -0.75 } else { 0.1 };
        if matches!(kind, MascotKind::Dog) {
            // Heterochromia: sky-blue left eye, warm brown right eye
            let mut iris_paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            if side < 0.0 {
                iris_paint.set_color_rgba8(44, 152, 224, 255);
            } else {
                iris_paint.set_color_rgba8(124, 72, 38, 255);
            }
            if let Some(iris) = PathBuilder::from_circle(px, py, eye_r * 0.64) {
                pixmap.fill_path(&iris, &iris_paint, FillRule::Winding, xform, None);
            }
            if let Some(pupil) = PathBuilder::from_circle(px, py, eye_r * 0.36) {
                pixmap.fill_path(&pupil, &ink_paint, FillRule::Winding, xform, None);
            }
        } else if let Some(pupil) = PathBuilder::from_circle(px, py, eye_r * 0.58) {
            pixmap.fill_path(&pupil, &ink_paint, FillRule::Winding, xform, None);
        }
        if let Some(glint) = PathBuilder::from_circle(px - 0.5, py - 0.6, 0.72) {
            let mut gp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            gp.set_color_rgba8(255, 255, 255, 250);
            pixmap.fill_path(&glint, &gp, FillRule::Winding, xform, None);
        }

        if thinking {
            // Inquisitive asymmetric brow for Think pose
            let mut brow = PathBuilder::new();
            if side < 0.0 {
                brow.move_to(ex - 2.3, ey - 3.3);
                brow.quad_to(ex, ey - 4.4, ex + 2.2, ey - 3.2);
            } else {
                brow.move_to(ex - 2.2, ey - 3.0);
                brow.quad_to(ex + 0.2, ey - 3.4, ex + 2.3, ey - 3.9);
            }
            if let Some(b) = brow.finish() {
                pixmap.stroke_path(
                    &b,
                    &ink_paint,
                    &Stroke {
                        width: 1.15,
                        line_cap: LineCap::Round,
                        ..Default::default()
                    },
                    xform,
                    None,
                );
            }
        } else if matches!(kind, MascotKind::Capybara) {
            // Chill half-lidded brow on Capybara
            let mut lid = PathBuilder::new();
            lid.move_to(ex - 2.4, ey - 1.1);
            lid.line_to(ex + 2.4, ey - 1.1);
            if let Some(l) = lid.finish() {
                pixmap.stroke_path(&l, &ink_paint, ink_stroke, xform, None);
            }
        }
    }
}

fn ellipse_path(cx: f32, cy: f32, rx: f32, ry: f32) -> Option<SkiaPath> {
    let kx = rx * 0.552_284_8;
    let ky = ry * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - ry);
    pb.cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
    pb.cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
    pb.cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
    pb.cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_48_builtin_mascot_poses_decode_128x128() {
        assert_eq!(MascotKind::all().len(), 8);
        for &kind in MascotKind::all() {
            let set = builtin_sprite_set(kind);
            for pose in [
                MascotPose::Idle,
                MascotPose::Blink,
                MascotPose::Listen,
                MascotPose::Happy,
                MascotPose::Think,
                MascotPose::Sleep,
            ] {
                let pm = set.pose(pose);
                assert_eq!(pm.width(), 128, "{kind:?}/{pose:?} width");
                assert_eq!(pm.height(), 128, "{kind:?}/{pose:?} height");
                let non_empty = pm.pixels().iter().filter(|p| p.alpha() > 16).count();
                assert!(
                    non_empty > 1000,
                    "{kind:?}/{pose:?} should have visible opaque pixels, got {non_empty}"
                );
            }
        }
    }

    #[test]
    fn crossfade_preserves_opaque_interior_alpha_without_dip() {
        let set = builtin_sprite_set(MascotKind::Fox);
        let idle = set.pose(MascotPose::Idle);
        let blink = set.pose(MascotPose::Blink);

        // Verify midpoint crossfade keeps shared opaque interior pixels >= 254 (no dip/flash)
        let blended = crossfade_premultiplied_sprites(idle, blink, 0.5).expect("crossfade");
        let shared_opaque = idle
            .pixels()
            .iter()
            .zip(blink.pixels().iter())
            .zip(blended.pixels().iter())
            .filter(|((p, q), _)| p.alpha() == 255 && q.alpha() == 255)
            .collect::<Vec<_>>();
        assert!(shared_opaque.len() > 1000);
        for ((_, _), out) in shared_opaque {
            assert!(
                out.alpha() >= 254,
                "expected no alpha dip in shared opaque interior, got {}",
                out.alpha()
            );
        }

        // Verify MascotRig pose crossfade runs at 85ms and triggers needs_high_fps()
        let mut rig = MascotRig::new();
        rig.trigger_pet();
        rig.step(0.03, MascotActivity::Idle, 0.0, false);
        assert_eq!(rig.prev_pose, MascotPose::Idle);
        assert_eq!(rig.curr_pose, MascotPose::Happy);
        assert!(rig.pose_blend > 0.0 && rig.pose_blend < 0.999);
        assert!(rig.needs_high_fps());
    }

    #[test]
    fn trigger_pet_wakes_from_sleep_into_happy_and_renders_hearts() {
        let mut rig = MascotRig::new();
        rig.idle_elapsed_s = MascotRig::IDLE_SLEEP_DELAY_S + 5.0;
        rig.sleeping = true;
        rig.was_sleeping = true;
        rig.snap_pose(MascotActivity::Idle);
        assert_eq!(rig.resolved_pose(MascotActivity::Idle), MascotPose::Sleep);

        rig.trigger_pet();
        assert!(!rig.sleeping);
        assert!(!rig.was_sleeping);
        assert_eq!(rig.idle_elapsed_s, 0.0);
        assert!(rig.pet_timer_s > 0.5);
        assert_eq!(rig.resolved_pose(MascotActivity::Idle), MascotPose::Happy);
        assert!(rig.needs_high_fps());

        for _ in 0..8 {
            rig.step(0.016, MascotActivity::Idle, 0.0, false);
        }

        let mut pm = Pixmap::new(96, 96).unwrap();
        draw_mascot(
            &mut pm,
            MascotKind::Cheetah,
            MascotStyle::Cartoon2d,
            None,
            &rig,
            MascotActivity::Idle,
            AccentColor::Amber,
            48.0,
            56.0,
            34.0,
            1.0,
        );
        // Check coral heart pixels (251, 113, 133) exist in top margin above mascot
        let top_coral = pm
            .pixels()
            .iter()
            .take(96 * 38)
            .filter(|p| p.red() > 180 && p.green() < 150 && p.alpha() > 40)
            .count();
        assert!(top_coral > 5, "expected rising coral heart pixels in top margin, got {top_coral}");
    }

    #[test]
    fn list_custom_packs_in_and_clear_cache() {
        let tmp = std::env::temp_dir().join("dictator-list-custom-packs-test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("zeta")).unwrap();
        std::fs::create_dir_all(tmp.join("alpha")).unwrap();
        std::fs::create_dir_all(tmp.join("invalid_no_idle")).unwrap();

        let fox_idle = include_bytes!("../assets/mascots/fox/idle.png");
        std::fs::write(tmp.join("zeta").join("idle.png"), fox_idle).unwrap();
        std::fs::write(tmp.join("alpha").join("idle.png"), fox_idle).unwrap();

        let packs = list_custom_packs_in(&tmp);
        assert_eq!(packs, vec!["alpha".to_string(), "zeta".to_string()]);

        clear_custom_pack_cache();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn custom_pack_loads_with_fallbacks_and_rejects_traversal() {
        assert!(load_custom_pack_from_dir(std::path::Path::new("."), "../bad").is_none());
        assert!(load_custom_pack_from_dir(std::path::Path::new("."), "a/b").is_none());

        let tmp = std::env::temp_dir().join("dictator-custom-pack-test");
        let pack_dir = tmp.join("demo");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&pack_dir).unwrap();

        let fox_idle = include_bytes!("../assets/mascots/fox/idle.png");
        let fox_blink = include_bytes!("../assets/mascots/fox/blink.png");
        std::fs::write(pack_dir.join("idle.png"), fox_idle).unwrap();

        // Only idle.png present: all other poses (including think & sleep) fall back to idle.
        let loaded = load_custom_pack_from_dir(&tmp, "demo").expect("load custom pack");
        assert_eq!(loaded.idle.width(), 128);
        assert_eq!(loaded.blink.width(), 128);
        assert_eq!(loaded.listen.width(), 128);
        assert_eq!(loaded.happy.width(), 128);
        assert_eq!(loaded.think.width(), 128);
        assert_eq!(loaded.sleep.width(), 128);
        assert_eq!(loaded.think.data(), loaded.idle.data());
        assert_eq!(loaded.sleep.data(), loaded.idle.data());
        assert_eq!(loaded.howl_inhale.data(), loaded.idle.data());
        assert_eq!(loaded.howl_start.data(), loaded.idle.data());
        assert_eq!(loaded.howl_peak.data(), loaded.idle.data());

        // When blink.png exists without sleep.png, sleep falls back to blink (and think still to idle).
        std::fs::write(pack_dir.join("blink.png"), fox_blink).unwrap();
        let loaded_with_blink =
            load_custom_pack_from_dir(&tmp, "demo").expect("load custom pack with blink");
        assert_eq!(loaded_with_blink.think.data(), loaded_with_blink.idle.data());
        assert_eq!(loaded_with_blink.sleep.data(), loaded_with_blink.blink.data());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn processing_resolves_to_think_pose() {
        let mut rig = MascotRig::new();
        rig.step(0.016, MascotActivity::Processing, 0.0, false);
        assert_eq!(rig.resolved_pose(MascotActivity::Processing), MascotPose::Think);
    }

    #[test]
    fn unhovered_idle_sleeps_after_delay_and_wakes_on_hover_or_listening() {
        let mut rig = MascotRig::new();
        // Step at 90ms idle cadence for 76 seconds -> should enter Sleep.
        let steps = ((MascotRig::IDLE_SLEEP_DELAY_S + 1.0) / 0.09).ceil() as usize;
        for _ in 0..steps {
            rig.step(0.09, MascotActivity::Idle, 0.0, false);
        }
        assert!(rig.sleeping);
        assert!(!rig.is_blinking());
        assert_eq!(rig.resolved_pose(MascotActivity::Idle), MascotPose::Sleep);
        assert!(rig.sleep_zzz_phase > 0.0);
        assert!(
            !rig.needs_high_fps(),
            "settled sleeping mascot should stay on resting ~11 Hz timer"
        );

        // Hover wakes mascot back to Idle with gentle wake-up hop.
        rig.step(0.016, MascotActivity::Idle, 0.0, true);
        assert!(!rig.sleeping);
        assert_eq!(rig.idle_elapsed_s, 0.0);
        assert_eq!(rig.resolved_pose(MascotActivity::Idle), MascotPose::Idle);
        assert!(rig.voice_bounce.velocity < 0.0);

        // Sleep again, then wake via Listening.
        for _ in 0..steps {
            rig.step(0.09, MascotActivity::Idle, 0.0, false);
        }
        assert!(rig.sleeping);
        rig.step(0.016, MascotActivity::Listening, 0.5, false);
        assert!(!rig.sleeping);
        assert_eq!(rig.idle_elapsed_s, 0.0);
        assert_ne!(rig.resolved_pose(MascotActivity::Listening), MascotPose::Sleep);
    }

    #[test]
    fn fox_howl_sprites_decode_128x128() {
        let fox = builtin_sprite_set(MascotKind::Fox);
        for pose in [
            MascotPose::HowlInhale,
            MascotPose::HowlStart,
            MascotPose::HowlPeak,
        ] {
            let pm = fox.pose(pose);
            assert_eq!(pm.width(), 128, "Fox/{pose:?} width");
            assert_eq!(pm.height(), 128, "Fox/{pose:?} height");
            let non_empty = pm.pixels().iter().filter(|p| p.alpha() > 16).count();
            assert!(non_empty > 1500, "Fox/{pose:?} expected opaque pixels, got {non_empty}");
        }
    }

    #[test]
    fn moon_howl_cycles_inhale_start_peak_and_renders_moon_and_rings() {
        let mut rig = MascotRig::new();
        rig.trigger_moon_howl();
        assert!(rig.is_moon_howling());
        assert!(rig.needs_high_fps());
        assert_eq!(rig.resolved_pose(MascotActivity::Idle), MascotPose::HowlInhale);

        // Advance into Aa- (0.32..0.72s)
        for _ in 0..9 {
            rig.step(0.05, MascotActivity::Idle, 0.0, false);
        }
        assert_eq!(rig.resolved_pose(MascotActivity::Idle), MascotPose::HowlStart);

        // Advance into Woo! (>= 0.72s)
        for _ in 0..10 {
            rig.step(0.05, MascotActivity::Idle, 0.0, false);
        }
        assert_eq!(rig.resolved_pose(MascotActivity::Idle), MascotPose::HowlPeak);

        let mut pm = Pixmap::new(96, 96).unwrap();
        draw_mascot(
            &mut pm,
            MascotKind::Fox,
            MascotStyle::Cartoon2d,
            None,
            &rig,
            MascotActivity::Idle,
            AccentColor::Amber,
            48.0,
            56.0,
            34.0,
            1.0,
        );
        // Golden crescent moon & stars sit in the top margin above the fox
        let top_gold = pm
            .pixels()
            .iter()
            .take(96 * 39)
            .filter(|p| p.red() > 190 && p.green() > 150 && p.alpha() > 40)
            .count();
        assert!(top_gold > 8, "expected golden crescent moon/stars in top margin, got {top_gold}");

        // Finish remaining Moon Howl duration -> returns to Idle
        for _ in 0..45 {
            rig.step(0.05, MascotActivity::Idle, 0.0, false);
        }
        assert!(!rig.is_moon_howling());
        assert_eq!(rig.resolved_pose(MascotActivity::Idle), MascotPose::Idle);
    }

    #[test]
    fn listening_voice_energy_drives_three_stage_howl_cycle() {
        let mut rig = MascotRig::new();
        rig.step(0.05, MascotActivity::Listening, 0.08, false);
        assert_eq!(rig.resolved_pose(MascotActivity::Listening), MascotPose::HowlInhale);

        for _ in 0..15 {
            rig.step(0.05, MascotActivity::Listening, 0.28, false);
        }
        assert_eq!(rig.resolved_pose(MascotActivity::Listening), MascotPose::HowlStart);

        for _ in 0..20 {
            rig.step(0.05, MascotActivity::Listening, 0.85, false);
        }
        assert_eq!(rig.resolved_pose(MascotActivity::Listening), MascotPose::HowlPeak);
    }

    #[test]
    fn autonomous_idle_moon_howl_plays_before_sleep_and_returns_cleanly() {
        let mut rig = MascotRig::new();
        let steps_to_howl = ((MascotRig::IDLE_HOWL_DELAY_S + 0.5) / 0.09).ceil() as usize;
        for _ in 0..steps_to_howl {
            rig.step(0.09, MascotActivity::Idle, 0.0, false);
        }
        assert!(rig.is_moon_howling(), "expected autonomous moon howl at ~30s idle");
        assert!(!rig.sleeping);

        let remaining_to_sleep = ((MascotRig::IDLE_SLEEP_DELAY_S + 1.0) / 0.09).ceil() as usize - steps_to_howl;
        for _ in 0..remaining_to_sleep {
            rig.step(0.09, MascotActivity::Idle, 0.0, false);
        }
        assert!(!rig.is_moon_howling());
        assert!(rig.sleeping);
        assert_eq!(rig.resolved_pose(MascotActivity::Idle), MascotPose::Sleep);
    }

    #[test]
    fn renders_both_styles_for_all_species_and_poses() {
        let mut rig = MascotRig::new();
        rig.step(0.016, MascotActivity::Listening, 0.7, true);
        let mut sleep_rig = MascotRig::new();
        sleep_rig.sleeping = true;
        sleep_rig.sleep_zzz_phase = 1.4;

        for &kind in MascotKind::all() {
            for style in [MascotStyle::Cartoon2d, MascotStyle::VectorMinimal] {
                for (r, act) in [
                    (&rig, MascotActivity::Done),
                    (&rig, MascotActivity::Processing),
                    (&sleep_rig, MascotActivity::Idle),
                ] {
                    let mut pm = Pixmap::new(64, 64).unwrap();
                    draw_mascot(
                        &mut pm,
                        kind,
                        style,
                        None,
                        r,
                        act,
                        AccentColor::Sky,
                        32.0,
                        32.0,
                        40.0,
                        1.0,
                    );
                    let px = pm.pixels().iter().filter(|p| p.alpha() > 0).count();
                    assert!(
                        px > 200,
                        "{kind:?}/{style:?}/{act:?} produced too few pixels: {px}"
                    );
                }
            }
        }
    }
}
