use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

use dictator_core::{AppConfig, DictatorEngine, EngineStatus};
use dictator_protocol::{
    HistoryEntry, HotkeyKind, HudCommand, InsertionMode, LangMode, MascotKind, APP_DISPLAY_NAME,
};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostQuitMessage, PostThreadMessageW, TranslateMessage, MSG,
    SW_SHOWNORMAL, WM_APP,
};

const WM_APP_TRAY_WAKE: u32 = WM_APP + 10;
const HISTORY_LABEL_MAX_CHARS: usize = 48;

/// Messages delivered onto the main GUI thread via `WM_APP_TRAY_WAKE`.
pub enum TrayWakeMsg {
    Status(EngineStatus),
    ConfigChanged(AppConfig),
    History(Vec<HistoryEntry>),
    Microphones(Vec<String>),
    RequestExit,
}

/// Callback endpoints + receiver pair marshalling core/HUD notifications to the main tray thread.
pub struct TrayChannels {
    pub status_cb: Arc<dyn Fn(EngineStatus) + Send + Sync>,
    pub config_cb: Arc<dyn Fn(AppConfig) + Send + Sync>,
    pub history_cb: Arc<dyn Fn(Vec<HistoryEntry>) + Send + Sync>,
    pub microphones_cb: Arc<dyn Fn(Vec<String>) + Send + Sync>,
    pub exit_cb: Arc<dyn Fn() + Send + Sync>,
    pub rx: Receiver<TrayWakeMsg>,
}

/// Creates thread-safe callbacks that wake the Win32 tray message loop on `main_tid`.
pub fn create_tray_channels(main_tid: u32) -> TrayChannels {
    let (tx, rx) = mpsc::channel::<TrayWakeMsg>();

    let tx_status = tx.clone();
    let status_cb: Arc<dyn Fn(EngineStatus) + Send + Sync> = Arc::new(move |status| {
        let _ = tx_status.send(TrayWakeMsg::Status(status));
        wake_main_thread(main_tid);
    });

    let tx_config = tx.clone();
    let config_cb: Arc<dyn Fn(AppConfig) + Send + Sync> = Arc::new(move |cfg| {
        let _ = tx_config.send(TrayWakeMsg::ConfigChanged(cfg));
        wake_main_thread(main_tid);
    });

    let tx_history = tx.clone();
    let history_cb: Arc<dyn Fn(Vec<HistoryEntry>) + Send + Sync> = Arc::new(move |entries| {
        let _ = tx_history.send(TrayWakeMsg::History(entries));
        wake_main_thread(main_tid);
    });

    let tx_mics = tx.clone();
    let microphones_cb: Arc<dyn Fn(Vec<String>) + Send + Sync> = Arc::new(move |devices| {
        let _ = tx_mics.send(TrayWakeMsg::Microphones(devices));
        wake_main_thread(main_tid);
    });

    let exit_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = tx.send(TrayWakeMsg::RequestExit);
        wake_main_thread(main_tid);
    });

    TrayChannels {
        status_cb,
        config_cb,
        history_cb,
        microphones_cb,
        exit_cb,
        rx,
    }
}

fn wake_main_thread(main_tid: u32) {
    unsafe {
        let _ = PostThreadMessageW(main_tid, WM_APP_TRAY_WAKE, WPARAM(0), LPARAM(0));
    }
}

struct TrayIcons {
    mascot: MascotKind,
    idle: Icon,
    listening: Icon,
    processing: Icon,
    error: Icon,
}

impl TrayIcons {
    fn generate(mascot: MascotKind) -> Result<Self, String> {
        Ok(Self {
            mascot,
            idle: generate_mascot_icon(mascot, BadgeKind::Idle)?,
            listening: generate_mascot_icon(mascot, BadgeKind::Listening)?,
            processing: generate_mascot_icon(mascot, BadgeKind::Processing)?,
            error: generate_mascot_icon(mascot, BadgeKind::Error)?,
        })
    }

    fn for_status(&self, status: EngineStatus) -> &Icon {
        match status {
            EngineStatus::Idle => &self.idle,
            EngineStatus::ListeningHold | EngineStatus::ListeningLocked => &self.listening,
            EngineStatus::Processing => &self.processing,
            EngineStatus::Error => &self.error,
        }
    }
}

#[derive(Clone, Copy)]
enum BadgeKind {
    Idle,
    Listening,
    Processing,
    Error,
}

struct MascotPalette {
    outline: [f32; 3],
    fur_top: [f32; 3],
    fur_bottom: [f32; 3],
    inner_ear: [f32; 3],
    muzzle: [f32; 3],
    nose: [f32; 3],
}

const fn rgb(r: u8, g: u8, b: u8) -> [f32; 3] {
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]
}

fn mascot_palette(mascot: MascotKind) -> MascotPalette {
    match mascot {
        MascotKind::Fox => MascotPalette {
            outline: rgb(64, 30, 12),
            fur_top: rgb(246, 124, 34),
            fur_bottom: rgb(206, 84, 18),
            inner_ear: rgb(255, 224, 192),
            muzzle: rgb(255, 242, 224),
            nose: rgb(32, 24, 20),
        },
        MascotKind::Cheetah => MascotPalette {
            outline: rgb(54, 32, 20),
            fur_top: rgb(244, 186, 72),
            fur_bottom: rgb(212, 148, 44),
            inner_ear: rgb(252, 212, 180),
            muzzle: rgb(255, 244, 222),
            nose: rgb(48, 30, 20),
        },
        MascotKind::Bear => MascotPalette {
            outline: rgb(56, 30, 13),
            fur_top: rgb(158, 98, 53),
            fur_bottom: rgb(116, 66, 31),
            inner_ear: rgb(232, 195, 150),
            muzzle: rgb(232, 195, 150),
            nose: rgb(36, 20, 10),
        },
        MascotKind::Capybara => MascotPalette {
            outline: rgb(59, 35, 19),
            fur_top: rgb(181, 128, 85),
            fur_bottom: rgb(140, 94, 58),
            inner_ear: rgb(112, 72, 44),
            muzzle: rgb(105, 67, 40),
            nose: rgb(46, 28, 16),
        },
        MascotKind::Piglet => MascotPalette {
            outline: rgb(109, 40, 73),
            fur_top: rgb(251, 207, 232),
            fur_bottom: rgb(244, 154, 194),
            inner_ear: rgb(244, 114, 182),
            muzzle: rgb(244, 114, 182),
            nose: rgb(88, 28, 58),
        },
        MascotKind::Cat => MascotPalette {
            outline: rgb(51, 65, 85),
            fur_top: rgb(241, 245, 249),
            fur_bottom: rgb(203, 213, 225),
            inner_ear: rgb(244, 114, 182),
            muzzle: rgb(255, 255, 255),
            nose: rgb(244, 114, 182),
        },
        MascotKind::Panda => MascotPalette {
            outline: rgb(30, 41, 59),
            fur_top: rgb(255, 255, 255),
            fur_bottom: rgb(226, 232, 240),
            inner_ear: rgb(30, 41, 59),
            muzzle: rgb(30, 41, 59),
            nose: rgb(24, 24, 27),
        },
        MascotKind::Dog => MascotPalette {
            outline: rgb(56, 38, 30),
            fur_top: rgb(252, 250, 246),
            fur_bottom: rgb(226, 222, 216),
            inner_ear: rgb(84, 72, 66),
            muzzle: rgb(52, 44, 40),
            nose: rgb(36, 28, 24),
        },
    }
}

fn mascot_sdfs(mascot: MascotKind, fx: f32, fy: f32) -> (f32, f32, f32) {
    let (head_d, outer_ears_d, inner_ears_d) = match mascot {
        MascotKind::Fox => {
            // Scruffy fox with tall perked left ear, tilted right ear, and crown hair tuft
            let head = ellipse_sdf(fx, fy, 15.0, 17.4, 9.8, 8.5)
                .min(triangle_sdf(fx, fy, (12.4, 10.2), (14.4, 6.1), (16.4, 9.9)));
            let l_ear = triangle_sdf(fx, fy, (5.6, 13.7), (6.9, 2.7), (12.3, 10.3));
            let r_ear = triangle_sdf(fx, fy, (24.3, 14.3), (23.2, 4.9), (17.5, 10.6));
            let l_in = triangle_sdf(fx, fy, (7.1, 12.2), (7.8, 5.4), (11.1, 10.2));
            let r_in = triangle_sdf(fx, fy, (22.7, 12.5), (22.0, 6.8), (18.8, 10.5));
            (head, l_ear.min(r_ear), l_in.min(r_in))
        }
        MascotKind::Cheetah => {
            let head = ellipse_sdf(fx, fy, 15.0, 17.3, 9.7, 8.6);
            let l_ear = ellipse_sdf(fx, fy, 7.6, 8.6, 3.6, 3.3);
            let r_ear = ellipse_sdf(fx, fy, 22.4, 8.6, 3.6, 3.3);
            let l_in = ellipse_sdf(fx, fy, 7.8, 8.9, 1.9, 1.7);
            let r_in = ellipse_sdf(fx, fy, 22.2, 8.9, 1.9, 1.7);
            (head, l_ear.min(r_ear), l_in.min(r_in))
        }
        MascotKind::Bear => {
            let head = ellipse_sdf(fx, fy, 15.0, 17.2, 9.8, 8.8);
            let l_ear = circle_sdf(fx, fy, 7.6, 8.6, 3.8);
            let r_ear = circle_sdf(fx, fy, 22.4, 8.6, 3.8);
            let l_in = circle_sdf(fx, fy, 7.6, 8.6, 2.0);
            let r_in = circle_sdf(fx, fy, 22.4, 8.6, 2.0);
            (head, l_ear.min(r_ear), l_in.min(r_in))
        }
        MascotKind::Capybara => {
            let head = rounded_box_sdf(fx, fy, 15.0, 16.8, 10.4, 8.4, 5.6);
            let l_ear = circle_sdf(fx, fy, 7.2, 9.6, 2.5);
            let r_ear = circle_sdf(fx, fy, 22.8, 9.6, 2.5);
            let l_in = circle_sdf(fx, fy, 7.2, 9.7, 1.2);
            let r_in = circle_sdf(fx, fy, 22.8, 9.7, 1.2);
            (head, l_ear.min(r_ear), l_in.min(r_in))
        }
        MascotKind::Piglet => {
            let head = ellipse_sdf(fx, fy, 15.0, 17.2, 9.8, 8.8);
            let l_ear = ellipse_sdf(fx - (fy - 8.5) * 0.25, fy, 6.8, 8.4, 3.4, 2.6);
            let r_ear = ellipse_sdf(fx + (fy - 8.5) * 0.25, fy, 23.2, 8.4, 3.4, 2.6);
            let l_in = ellipse_sdf(fx - (fy - 8.5) * 0.25, fy, 7.0, 8.6, 2.0, 1.5);
            let r_in = ellipse_sdf(fx + (fy - 8.5) * 0.25, fy, 23.0, 8.6, 2.0, 1.5);
            (head, l_ear.min(r_ear), l_in.min(r_in))
        }
        MascotKind::Cat => {
            let head = ellipse_sdf(fx, fy, 15.0, 17.4, 9.6, 8.4);
            let l_ear = triangle_sdf(fx, fy, (6.0, 14.0), (7.0, 4.4), (12.4, 10.4));
            let r_ear = triangle_sdf(fx, fy, (24.0, 14.0), (23.0, 4.4), (17.6, 10.4));
            let l_in = triangle_sdf(fx, fy, (7.3, 12.6), (7.8, 6.4), (11.2, 10.3));
            let r_in = triangle_sdf(fx, fy, (22.7, 12.6), (22.2, 6.4), (18.8, 10.3));
            (head, l_ear.min(r_ear), l_in.min(r_in))
        }
        MascotKind::Panda => {
            let head = ellipse_sdf(fx, fy, 15.0, 17.2, 9.9, 8.8);
            let l_ear = circle_sdf(fx, fy, 7.5, 8.2, 3.7);
            let r_ear = circle_sdf(fx, fy, 22.5, 8.2, 3.7);
            (head, l_ear.min(r_ear), l_ear.min(r_ear))
        }
        MascotKind::Dog => {
            let head = ellipse_sdf(fx, fy, 15.0, 17.3, 9.8, 8.6);
            let l_ear = triangle_sdf(fx, fy, (6.0, 13.8), (7.6, 3.6), (12.6, 10.2));
            let r_ear = ellipse_sdf(
                (fx - 22.6) * 0.86 + (fy - 9.8) * 0.5,
                -(fx - 22.6) * 0.5 + (fy - 9.8) * 0.86,
                0.0,
                0.0,
                4.2,
                2.7,
            );
            let l_in = triangle_sdf(fx, fy, (7.4, 12.2), (8.2, 5.8), (11.3, 10.2));
            (head, l_ear.min(r_ear), l_in)
        }
    };
    (head_d, outer_ears_d, inner_ears_d)
}

fn generate_mascot_icon(mascot: MascotKind, badge: BadgeKind) -> Result<Icon, String> {
    let rgba = render_mascot_rgba(mascot, badge);
    Icon::from_rgba(rgba, 32, 32).map_err(|e| format!("failed to build tray icon: {e}"))
}

fn render_mascot_rgba(mascot: MascotKind, badge: BadgeKind) -> Vec<u8> {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let pal = mascot_palette(mascot);

    for y in 0..SIZE {
        for x in 0..SIZE {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let mut pixel = [0.0f32; 4];

            let (head_d, outer_ears_d, inner_ears_d) = mascot_sdfs(mascot, fx, fy);
            let silhouette_d = head_d.min(outer_ears_d);

            // Outer contour for contrast on light and dark Windows taskbars
            let outline_cov = smoothstep_cov(silhouette_d - 1.15);
            if outline_cov > 0.0 {
                blend_over(
                    &mut pixel,
                    [pal.outline[0], pal.outline[1], pal.outline[2], outline_cov],
                );
            }

            // Base fur / skin gradient
            let body_cov = smoothstep_cov(silhouette_d);
            if body_cov > 0.0 {
                let t = ((fy - 7.0) / 19.0).clamp(0.0, 1.0);
                let mut col = [
                    pal.fur_top[0] + (pal.fur_bottom[0] - pal.fur_top[0]) * t,
                    pal.fur_top[1] + (pal.fur_bottom[1] - pal.fur_top[1]) * t,
                    pal.fur_top[2] + (pal.fur_bottom[2] - pal.fur_top[2]) * t,
                ];
                // Panda & Dog ears are solid dark charcoal while head is white;
                // Cheetah ears have a dark outer rim.
                if matches!(mascot, MascotKind::Panda | MascotKind::Dog) && outer_ears_d < head_d + 0.3 {
                    let ear_mix = smoothstep_cov(outer_ears_d - head_d);
                    let ear_col = if mascot == MascotKind::Dog {
                        pal.muzzle
                    } else {
                        pal.inner_ear
                    };
                    col = [
                        col[0] * (1.0 - ear_mix) + ear_col[0] * ear_mix,
                        col[1] * (1.0 - ear_mix) + ear_col[1] * ear_mix,
                        col[2] * (1.0 - ear_mix) + ear_col[2] * ear_mix,
                    ];
                } else if mascot == MascotKind::Cheetah && outer_ears_d < head_d + 0.25 {
                    let rim = smoothstep_cov(outer_ears_d + 1.15).min(1.0 - smoothstep_cov(outer_ears_d));
                    let dark_rim = rgb(58, 40, 28);
                    let outer_ring = (1.0 - smoothstep_cov(outer_ears_d + 0.9)).max(rim * 0.5);
                    col = [
                        col[0] * (1.0 - outer_ring) + dark_rim[0] * outer_ring,
                        col[1] * (1.0 - outer_ring) + dark_rim[1] * outer_ring,
                        col[2] * (1.0 - outer_ring) + dark_rim[2] * outer_ring,
                    ];
                }
                blend_over(&mut pixel, [col[0], col[1], col[2], body_cov]);
            }

            // Inner ear accent (for non-Panda mascots)
            if mascot != MascotKind::Panda {
                let ear_in_cov = smoothstep_cov(inner_ears_d).min(body_cov);
                if ear_in_cov > 0.0 {
                    blend_over(
                        &mut pixel,
                        [pal.inner_ear[0], pal.inner_ear[1], pal.inner_ear[2], ear_in_cov],
                    );
                }
            }

            // Fox dark ear tips
            if mascot == MascotKind::Fox {
                let l_tip = circle_sdf(fx, fy, 7.1, 4.4, 2.2);
                let r_tip = circle_sdf(fx, fy, 22.9, 6.4, 2.0);
                let tip_cov = smoothstep_cov(l_tip.min(r_tip)).min(smoothstep_cov(outer_ears_d));
                if tip_cov > 0.0 {
                    let dark_tip = rgb(52, 34, 26);
                    blend_over(&mut pixel, [dark_tip[0], dark_tip[1], dark_tip[2], tip_cov]);
                }
            }

            // Species-specific facial markings & muzzle
            match mascot {
                MascotKind::Fox => {
                    // Cream cheeks & muzzle
                    let cheeks_d = ellipse_sdf(fx, fy, 10.6, 20.6, 4.5, 3.3)
                        .min(ellipse_sdf(fx, fy, 19.4, 20.6, 4.5, 3.3))
                        .min(ellipse_sdf(fx, fy, 15.0, 21.1, 4.0, 3.3));
                    let c_cov = smoothstep_cov(cheeks_d).min(smoothstep_cov(head_d));
                    if c_cov > 0.0 {
                        blend_over(&mut pixel, [pal.muzzle[0], pal.muzzle[1], pal.muzzle[2], c_cov]);
                    }
                    // Dark left drip patch over left eye & brow
                    let patch_d = ellipse_sdf(
                        (fx - 11.1) * 0.94 - (fy - 14.9) * 0.34,
                        (fx - 11.1) * 0.34 + (fy - 14.9) * 0.94,
                        0.0,
                        0.0,
                        2.8,
                        3.3,
                    )
                    .min(ellipse_sdf(fx, fy, 9.6, 17.9, 0.85, 1.55));
                    let p_cov = smoothstep_cov(patch_d).min(smoothstep_cov(head_d));
                    if p_cov > 0.0 {
                        let dark_patch = rgb(48, 34, 28);
                        blend_over(
                            &mut pixel,
                            [dark_patch[0], dark_patch[1], dark_patch[2], p_cov * 0.92],
                        );
                    }
                }
                MascotKind::Cheetah => {
                    // Cream muzzle
                    let muzzle_d = ellipse_sdf(fx, fy, 15.0, 20.4, 4.4, 3.2);
                    let m_cov = smoothstep_cov(muzzle_d);
                    if m_cov > 0.0 {
                        blend_over(&mut pixel, [pal.muzzle[0], pal.muzzle[1], pal.muzzle[2], m_cov]);
                    }
                    // Forehead & cheek spots
                    let spots_d = circle_sdf(fx, fy, 11.6, 11.5, 0.9)
                        .min(circle_sdf(fx, fy, 14.2, 10.4, 1.0))
                        .min(circle_sdf(fx, fy, 17.0, 10.8, 0.95))
                        .min(circle_sdf(fx, fy, 19.1, 12.1, 0.85))
                        .min(circle_sdf(fx, fy, 7.6, 17.8, 0.95))
                        .min(circle_sdf(fx, fy, 22.4, 17.8, 0.95));
                    let sp_cov = smoothstep_cov(spots_d).min(smoothstep_cov(head_d));
                    if sp_cov > 0.0 {
                        let spot_col = rgb(62, 42, 26);
                        blend_over(&mut pixel, [spot_col[0], spot_col[1], spot_col[2], sp_cov * 0.92]);
                    }
                    // Iconic curved cheetah tear-mark stripes
                    let l_tear = ellipse_sdf(
                        (fx - 11.8) * 0.95 - (fy - 18.2) * 0.30,
                        (fx - 11.8) * 0.30 + (fy - 18.2) * 0.95,
                        0.0,
                        0.0,
                        0.68,
                        2.55,
                    );
                    let r_tear = ellipse_sdf(
                        (fx - 18.2) * 0.95 + (fy - 18.2) * 0.30,
                        -(fx - 18.2) * 0.30 + (fy - 18.2) * 0.95,
                        0.0,
                        0.0,
                        0.68,
                        2.55,
                    );
                    let t_cov = smoothstep_cov(l_tear.min(r_tear));
                    if t_cov > 0.0 {
                        let tear_col = rgb(54, 34, 22);
                        blend_over(&mut pixel, [tear_col[0], tear_col[1], tear_col[2], t_cov * 0.95]);
                    }
                }
                MascotKind::Bear => {
                    let muzzle_d = ellipse_sdf(fx, fy, 15.0, 19.8, 4.5, 3.3);
                    let m_cov = smoothstep_cov(muzzle_d);
                    if m_cov > 0.0 {
                        blend_over(&mut pixel, [pal.muzzle[0], pal.muzzle[1], pal.muzzle[2], m_cov]);
                    }
                }
                MascotKind::Capybara => {
                    let snout_d = rounded_box_sdf(fx, fy, 15.0, 19.6, 4.6, 3.4, 2.2);
                    let s_cov = smoothstep_cov(snout_d);
                    if s_cov > 0.0 {
                        blend_over(&mut pixel, [pal.muzzle[0], pal.muzzle[1], pal.muzzle[2], s_cov]);
                    }
                }
                MascotKind::Piglet => {
                    let snout_d = ellipse_sdf(fx, fy, 15.0, 19.3, 4.3, 2.9);
                    let s_cov = smoothstep_cov(snout_d);
                    if s_cov > 0.0 {
                        blend_over(&mut pixel, [pal.muzzle[0], pal.muzzle[1], pal.muzzle[2], s_cov]);
                    }
                    let nostril_d = circle_sdf(fx, fy, 13.5, 19.3, 0.85)
                        .min(circle_sdf(fx, fy, 16.5, 19.3, 0.85));
                    let n_cov = smoothstep_cov(nostril_d);
                    if n_cov > 0.0 {
                        blend_over(&mut pixel, [pal.nose[0], pal.nose[1], pal.nose[2], n_cov]);
                    }
                }
                MascotKind::Cat => {
                    let stripe_d = ellipse_sdf(fx, fy, 13.5, 10.8, 0.7, 1.8)
                        .min(ellipse_sdf(fx, fy, 15.0, 10.4, 0.7, 2.0))
                        .min(ellipse_sdf(fx, fy, 16.5, 10.8, 0.7, 1.8));
                    let st_cov = smoothstep_cov(stripe_d).min(smoothstep_cov(head_d));
                    if st_cov > 0.0 {
                        blend_over(&mut pixel, [0.58, 0.64, 0.72, st_cov * 0.75]);
                    }
                    let whisker_d = ellipse_sdf(fx, fy, 7.6, 18.4, 2.2, 0.45)
                        .min(ellipse_sdf(fx, fy, 7.8, 20.1, 2.0, 0.45))
                        .min(ellipse_sdf(fx, fy, 22.4, 18.4, 2.2, 0.45))
                        .min(ellipse_sdf(fx, fy, 22.2, 20.1, 2.0, 0.45));
                    let w_cov = smoothstep_cov(whisker_d);
                    if w_cov > 0.0 {
                        blend_over(&mut pixel, [pal.outline[0], pal.outline[1], pal.outline[2], w_cov * 0.8]);
                    }
                }
                MascotKind::Panda => {
                    let l_patch = ellipse_sdf(
                        (fx - 11.2) * 0.92 - (fy - 15.8) * 0.38,
                        (fx - 11.2) * 0.38 + (fy - 15.8) * 0.92,
                        0.0,
                        0.0,
                        2.5,
                        3.1,
                    );
                    let r_patch = ellipse_sdf(
                        (fx - 18.8) * 0.92 + (fy - 15.8) * 0.38,
                        -(fx - 18.8) * 0.38 + (fy - 15.8) * 0.92,
                        0.0,
                        0.0,
                        2.5,
                        3.1,
                    );
                    let p_cov = smoothstep_cov(l_patch.min(r_patch));
                    if p_cov > 0.0 {
                        blend_over(&mut pixel, [pal.muzzle[0], pal.muzzle[1], pal.muzzle[2], p_cov]);
                    }
                }
                MascotKind::Dog => {
                    let l_patch = ellipse_sdf(
                        (fx - 11.2) * 0.94 - (fy - 15.6) * 0.34,
                        (fx - 11.2) * 0.34 + (fy - 15.6) * 0.94,
                        0.0,
                        0.0,
                        2.9,
                        3.4,
                    );
                    let p_cov = smoothstep_cov(l_patch);
                    if p_cov > 0.0 {
                        blend_over(&mut pixel, [pal.muzzle[0], pal.muzzle[1], pal.muzzle[2], p_cov]);
                    }
                    let bandage_d = rounded_box_sdf(fx, fy, 15.0, 17.3, 2.2, 0.85, 0.45);
                    let b_cov = smoothstep_cov(bandage_d);
                    if b_cov > 0.0 {
                        let [br, bg, bb] = rgb(230, 194, 152);
                        blend_over(&mut pixel, [br, bg, bb, b_cov]);
                    }
                }
            }

            // Eyes & glints
            let (eye_lx, eye_rx, eye_y, eye_r) = match mascot {
                MascotKind::Capybara => (11.2, 18.8, 14.8, 1.35),
                MascotKind::Panda => (11.3, 18.7, 15.6, 1.25),
                MascotKind::Dog => (11.3, 18.7, 15.5, 1.6),
                MascotKind::Fox => (11.2, 18.8, 15.4, 1.55),
                MascotKind::Cheetah => (11.3, 18.7, 15.3, 1.55),
                _ => (11.3, 18.7, 15.5, 1.55),
            };
            let eyes_d = circle_sdf(fx, fy, eye_lx, eye_y, eye_r)
                .min(circle_sdf(fx, fy, eye_rx, eye_y, eye_r));
            let eye_cov = smoothstep_cov(eyes_d);
            if eye_cov > 0.0 {
                let eye_col = if matches!(mascot, MascotKind::Panda | MascotKind::Dog) {
                    [1.0, 1.0, 1.0]
                } else {
                    [0.08, 0.08, 0.10]
                };
                blend_over(&mut pixel, [eye_col[0], eye_col[1], eye_col[2], eye_cov]);
            }
            if mascot == MascotKind::Fox {
                // Crisp amber/white highlight on dark left drip patch so left eye reads clearly
                let l_rim = smoothstep_cov(circle_sdf(fx, fy, eye_lx, eye_y, eye_r + 0.35))
                    * (1.0 - smoothstep_cov(circle_sdf(fx, fy, eye_lx, eye_y, eye_r - 0.15)));
                if l_rim > 0.0 {
                    let amber = rgb(252, 196, 108);
                    blend_over(&mut pixel, [amber[0], amber[1], amber[2], l_rim * 0.7]);
                }
                let glint_d = circle_sdf(fx, fy, eye_lx + 0.45, eye_y - 0.48, 0.6)
                    .min(circle_sdf(fx, fy, eye_rx + 0.45, eye_y - 0.48, 0.6));
                let glint_cov = smoothstep_cov(glint_d);
                if glint_cov > 0.0 {
                    blend_over(&mut pixel, [1.0, 1.0, 1.0, glint_cov * 0.95]);
                }
            } else if mascot == MascotKind::Panda {
                let pupil_d = circle_sdf(fx, fy, eye_lx, eye_y, 0.65)
                    .min(circle_sdf(fx, fy, eye_rx, eye_y, 0.65));
                let pupil_cov = smoothstep_cov(pupil_d);
                if pupil_cov > 0.0 {
                    blend_over(&mut pixel, [0.06, 0.06, 0.08, pupil_cov]);
                }
            } else if mascot == MascotKind::Dog {
                // Heterochromia irises: blue left, brown right
                let l_iris = smoothstep_cov(circle_sdf(fx, fy, eye_lx, eye_y, 1.05));
                if l_iris > 0.0 {
                    let [ir, ig, ib] = rgb(44, 152, 224);
                    blend_over(&mut pixel, [ir, ig, ib, l_iris]);
                }
                let r_iris = smoothstep_cov(circle_sdf(fx, fy, eye_rx, eye_y, 1.05));
                if r_iris > 0.0 {
                    let [ir, ig, ib] = rgb(124, 72, 38);
                    blend_over(&mut pixel, [ir, ig, ib, r_iris]);
                }
                let pupil_d = circle_sdf(fx, fy, eye_lx, eye_y, 0.55)
                    .min(circle_sdf(fx, fy, eye_rx, eye_y, 0.55));
                let pupil_cov = smoothstep_cov(pupil_d);
                if pupil_cov > 0.0 {
                    blend_over(&mut pixel, [0.06, 0.06, 0.08, pupil_cov]);
                }
                let glint_d = circle_sdf(fx, fy, eye_lx + 0.4, eye_y - 0.45, 0.42)
                    .min(circle_sdf(fx, fy, eye_rx + 0.4, eye_y - 0.45, 0.42));
                let glint_cov = smoothstep_cov(glint_d);
                if glint_cov > 0.0 {
                    blend_over(&mut pixel, [1.0, 1.0, 1.0, glint_cov * 0.9]);
                }
            } else {
                let glint_d = circle_sdf(fx, fy, eye_lx + 0.45, eye_y - 0.5, 0.55)
                    .min(circle_sdf(fx, fy, eye_rx + 0.45, eye_y - 0.5, 0.55));
                let glint_cov = smoothstep_cov(glint_d);
                if glint_cov > 0.0 {
                    blend_over(&mut pixel, [1.0, 1.0, 1.0, glint_cov * 0.9]);
                }
                if mascot == MascotKind::Capybara {
                    let lid_d = rounded_box_sdf(fx, fy, eye_lx, eye_y - 1.15, 1.7, 0.75, 0.2)
                        .min(rounded_box_sdf(fx, fy, eye_rx, eye_y - 1.15, 1.7, 0.75, 0.2));
                    let lid_cov = smoothstep_cov(lid_d);
                    if lid_cov > 0.0 {
                        blend_over(&mut pixel, [pal.fur_top[0], pal.fur_top[1], pal.fur_top[2], lid_cov]);
                    }
                }
            }

            // Nose (all mascots except Piglet whose snout already carries nostrils)
            if mascot != MascotKind::Piglet {
                let nose_y = match mascot {
                    MascotKind::Fox => 19.7,
                    MascotKind::Cheetah => 19.3,
                    MascotKind::Bear => 18.4,
                    MascotKind::Capybara => 18.4,
                    MascotKind::Cat => 18.6,
                    MascotKind::Panda => 19.1,
                    MascotKind::Dog => 19.0,
                    MascotKind::Piglet => 19.0,
                };
                let nose_d = ellipse_sdf(fx, fy, 15.0, nose_y, 1.65, 1.1);
                let n_cov = smoothstep_cov(nose_d);
                if n_cov > 0.0 {
                    blend_over(&mut pixel, [pal.nose[0], pal.nose[1], pal.nose[2], n_cov]);
                }
            }

            // Status badge dot at bottom-right
            let (bx, by, br, badge_rgb) = match badge {
                BadgeKind::Idle => (25.0, 25.0, 4.2, rgb(34, 197, 94)),
                BadgeKind::Listening => (24.5, 24.5, 5.2, rgb(239, 68, 68)),
                BadgeKind::Processing => (24.5, 24.5, 5.0, rgb(59, 130, 246)),
                BadgeKind::Error => (24.5, 24.5, 5.2, rgb(245, 158, 11)),
            };
            let badge_d = circle_sdf(fx, fy, bx, by, br);
            let ring_cov = smoothstep_cov(badge_d - 1.4);
            if ring_cov > 0.0 {
                blend_over(&mut pixel, [20.0 / 255.0, 24.0 / 255.0, 32.0 / 255.0, ring_cov]);
            }
            let badge_cov = smoothstep_cov(badge_d);
            if badge_cov > 0.0 {
                blend_over(
                    &mut pixel,
                    [badge_rgb[0], badge_rgb[1], badge_rgb[2], badge_cov],
                );
            }
            if matches!(badge, BadgeKind::Error) {
                let mark_d = ellipse_sdf(fx, fy, bx, by - 0.8, 0.9, 2.0)
                    .min(circle_sdf(fx, fy, bx, by + 2.4, 0.85));
                let mark_cov = smoothstep_cov(mark_d);
                if mark_cov > 0.0 {
                    blend_over(&mut pixel, [24.0 / 255.0, 24.0 / 255.0, 27.0 / 255.0, mark_cov]);
                }
            }

            let idx = (y * SIZE + x) * 4;
            let a = pixel[3].clamp(0.0, 1.0);
            if a > 1e-4 {
                rgba[idx] = ((pixel[0] / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba[idx + 1] = ((pixel[1] / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba[idx + 2] = ((pixel[2] / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba[idx + 3] = (a * 255.0).round() as u8;
            }
        }
    }

    rgba
}

fn circle_sdf(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> f32 {
    ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r
}

fn ellipse_sdf(x: f32, y: f32, cx: f32, cy: f32, rx: f32, ry: f32) -> f32 {
    let nx = (x - cx) / rx;
    let ny = (y - cy) / ry;
    ((nx * nx + ny * ny).sqrt() - 1.0) * rx.min(ry)
}

fn rounded_box_sdf(x: f32, y: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let dx = (x - cx).abs() - (hx - r);
    let dy = (y - cy).abs() - (hy - r);
    let ox = dx.max(0.0);
    let oy = dy.max(0.0);
    (ox * ox + oy * oy).sqrt() + dx.max(dy).min(0.0) - r
}

fn triangle_sdf(px: f32, py: f32, a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    let e0 = (b.0 - a.0, b.1 - a.1);
    let e1 = (c.0 - b.0, c.1 - b.1);
    let e2 = (a.0 - c.0, a.1 - c.1);

    let v0 = (px - a.0, py - a.1);
    let v1 = (px - b.0, py - b.1);
    let v2 = (px - c.0, py - c.1);

    let pq0 = edge_clamp(v0, e0);
    let pq1 = edge_clamp(v1, e1);
    let pq2 = edge_clamp(v2, e2);

    let s = (e0.0 * e2.1 - e0.1 * e2.0).signum();
    let d0 = (pq0.0 * pq0.0 + pq0.1 * pq0.1, s * (v0.0 * e0.1 - v0.1 * e0.0));
    let d1 = (pq1.0 * pq1.0 + pq1.1 * pq1.1, s * (v1.0 * e1.1 - v1.1 * e1.0));
    let d2 = (pq2.0 * pq2.0 + pq2.1 * pq2.1, s * (v2.0 * e2.1 - v2.1 * e2.0));

    let min_sq = d0.0.min(d1.0).min(d2.0);
    let min_cross = d0.1.min(d1.1).min(d2.1);
    -min_sq.sqrt() * min_cross.signum()
}

fn edge_clamp(v: (f32, f32), e: (f32, f32)) -> (f32, f32) {
    let denom = e.0 * e.0 + e.1 * e.1;
    let t = if denom > 1e-6 {
        ((v.0 * e.0 + v.1 * e.1) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (v.0 - e.0 * t, v.1 - e.1 * t)
}

fn smoothstep_cov(sdf: f32) -> f32 {
    (0.65 - sdf).clamp(0.0, 1.0)
}

fn blend_over(dst: &mut [f32; 4], src: [f32; 4]) {
    let sa = src[3].clamp(0.0, 1.0);
    let inv = 1.0 - sa;
    dst[0] = src[0] * sa + dst[0] * inv;
    dst[1] = src[1] * sa + dst[1] * inv;
    dst[2] = src[2] * sa + dst[2] * inv;
    dst[3] = sa + dst[3] * inv;
}

fn status_text(status: EngineStatus, hotkey: HotkeyKind) -> String {
    match status {
        EngineStatus::Idle => format!("{APP_DISPLAY_NAME} — Готов ({})", hotkey.label()),
        EngineStatus::ListeningHold => {
            format!("{APP_DISPLAY_NAME} — Запись (удержание)...")
        }
        EngineStatus::ListeningLocked => {
            format!("{APP_DISPLAY_NAME} — Запись (фиксация)...")
        }
        EngineStatus::Processing => format!("{APP_DISPLAY_NAME} — Распознавание..."),
        EngineStatus::Error => format!("{APP_DISPLAY_NAME} — Ошибка"),
    }
}

fn format_history_label(text: &str) -> String {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    let mut chars = normalized.chars();
    for ch in chars.by_ref().take(HISTORY_LABEL_MAX_CHARS) {
        if ch == '&' {
            out.push_str("&&");
        } else {
            out.push(ch);
        }
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

struct MascotOption {
    kind: MascotKind,
    item: CheckMenuItem,
}

struct HistoryOption {
    id: u64,
    item: MenuItem,
}

struct MicOption {
    device_name: Option<String>,
    item: CheckMenuItem,
}

struct LangOption {
    mode: LangMode,
    item: CheckMenuItem,
}

struct InsertionOption {
    mode: InsertionMode,
    item: CheckMenuItem,
}

pub struct TrayController {
    tray_icon: TrayIcon,
    icons: RefCell<TrayIcons>,
    status_item: MenuItem,
    settings_item: MenuItem,
    replacements_item: MenuItem,
    history_submenu: Submenu,
    history_options: RefCell<Vec<HistoryOption>>,
    history_clear_item: RefCell<Option<MenuItem>>,
    mascot_options: Vec<MascotOption>,
    insertion_options: Vec<InsertionOption>,
    always_visible_item: CheckMenuItem,
    autostart_item: CheckMenuItem,
    test_anim_item: MenuItem,
    mic_submenu: Submenu,
    mic_options: RefCell<Vec<MicOption>>,
    mic_refresh_item: RefCell<Option<MenuItem>>,
    selected_mic: RefCell<Option<String>>,
    lang_options: Vec<LangOption>,
    strip_period_item: CheckMenuItem,
    strip_ellipsis_item: CheckMenuItem,
    sound_item: CheckMenuItem,
    open_data_item: MenuItem,
    exit_item: MenuItem,
    menu_rx: Receiver<MenuEvent>,
    wake_rx: Receiver<TrayWakeMsg>,
    last_status: Cell<EngineStatus>,
    current_hotkey: Cell<HotkeyKind>,
    data_dir: PathBuf,
}

impl TrayController {
    pub fn new(
        engine: &DictatorEngine,
        cfg: &AppConfig,
        wake_rx: Receiver<TrayWakeMsg>,
        data_dir: PathBuf,
    ) -> Result<Self, String> {
        let icons = TrayIcons::generate(cfg.appearance.mascot)?;
        let initial_icon = icons.for_status(EngineStatus::Idle).clone();
        let menu = Menu::new();

        let initial_status = status_text(EngineStatus::Idle, cfg.hotkey);
        let status_item = MenuItem::new(&initial_status, false, None);
        let settings_item = MenuItem::new(format!("Настройки {APP_DISPLAY_NAME}..."), true, None);
        let replacements_item = MenuItem::new("Словарь замен...", true, None);

        let history_submenu = Submenu::new("История диктовок", true);
        let history_options = RefCell::new(Vec::new());
        let history_clear_item = RefCell::new(None);
        rebuild_history_submenu(
            &history_submenu,
            &history_options,
            &history_clear_item,
            &engine.history(),
        )?;

        // Quick Mascot submenu (exposed only when multiple built-in mascots are visible)
        let visible_mascots = MascotKind::visible();
        let mascot_submenu = Submenu::new("Маскот", true);
        let mut mascot_options = Vec::with_capacity(visible_mascots.len());
        for &kind in visible_mascots {
            let checked = cfg.appearance.custom_mascot_pack.is_none() && cfg.appearance.mascot == kind;
            let item = CheckMenuItem::new(kind.label(), true, checked, None);
            mascot_submenu
                .append(&item)
                .map_err(|e| format!("failed to append mascot item: {e}"))?;
            mascot_options.push(MascotOption { kind, item });
        }

        let insertion_submenu = Submenu::new("Ввод текста", true);
        let mut insertion_options = Vec::with_capacity(InsertionMode::all().len());
        for &mode in InsertionMode::all() {
            let item = CheckMenuItem::new(mode.label(), true, cfg.insertion_mode == mode, None);
            insertion_submenu
                .append(&item)
                .map_err(|e| format!("failed to append insertion mode item: {e}"))?;
            insertion_options.push(InsertionOption { mode, item });
        }
        let always_visible_item = CheckMenuItem::new(
            "Всегда на экране",
            true,
            cfg.appearance.always_visible_idle,
            None,
        );
        let autostart_item = CheckMenuItem::new("Запускать с Windows", true, cfg.autostart, None);
        let test_anim_item = MenuItem::new("Тест анимации", true, None);
        let sep_top = PredefinedMenuItem::separator();

        menu.append_items(&[
            &status_item,
            &settings_item,
            &replacements_item,
            &history_submenu,
        ])
        .map_err(|e| format!("failed to append top menu items: {e}"))?;
        if visible_mascots.len() > 1 {
            menu.append(&mascot_submenu)
                .map_err(|e| format!("failed to append mascot submenu: {e}"))?;
        }
        menu.append_items(&[
            &sep_top,
            &insertion_submenu,
            &always_visible_item,
            &autostart_item,
            &test_anim_item,
        ])
        .map_err(|e| format!("failed to append primary menu items: {e}"))?;

        let sep_mid = PredefinedMenuItem::separator();
        menu.append(&sep_mid)
            .map_err(|e| format!("failed to append separator: {e}"))?;

        // Microphone submenu (dynamically updated on WASAPI hot-plug)
        let mic_submenu = Submenu::new("Микрофон", true);
        let mic_options = RefCell::new(Vec::new());
        let mic_refresh_item = RefCell::new(None);
        let initial_devices = engine.list_microphones();
        let initial_mic_count = initial_devices.len();
        rebuild_mic_submenu(
            &mic_submenu,
            &mic_options,
            &mic_refresh_item,
            &initial_devices,
            cfg.microphone.as_deref(),
        )?;
        menu.append(&mic_submenu)
            .map_err(|e| format!("failed to append mic submenu: {e}"))?;

        // Language submenu (RU+EN, RU only, EN only)
        let lang_submenu = Submenu::new("Язык", true);
        let lang_modes = [LangMode::RuEn, LangMode::RuOnly, LangMode::EnOnly];
        let mut lang_options = Vec::with_capacity(lang_modes.len());
        for mode in lang_modes {
            let item = CheckMenuItem::new(mode.label(), true, cfg.lang_mode == mode, None);
            lang_submenu
                .append(&item)
                .map_err(|e| format!("failed to append lang item: {e}"))?;
            lang_options.push(LangOption { mode, item });
        }
        menu.append(&lang_submenu)
            .map_err(|e| format!("failed to append lang submenu: {e}"))?;

        let strip_period_item = CheckMenuItem::new(
            "Убирать точку в конце",
            true,
            cfg.strip_trailing_period,
            None,
        );
        let strip_ellipsis_item = CheckMenuItem::new(
            "Убирать «...» в конце фразы",
            true,
            cfg.strip_trailing_ellipsis,
            None,
        );
        let sound_item = CheckMenuItem::new("Звуковые сигналы", true, cfg.sound_enabled, None);
        let open_data_item = MenuItem::new("Открыть папку данных", true, None);
        let sep_exit = PredefinedMenuItem::separator();
        let exit_item = MenuItem::new("Выход", true, None);

        menu.append_items(&[
            &strip_period_item,
            &strip_ellipsis_item,
            &sound_item,
            &open_data_item,
            &sep_exit,
            &exit_item,
        ])
        .map_err(|e| format!("failed to append bottom menu items: {e}"))?;

        let (menu_tx, menu_rx) = mpsc::channel::<MenuEvent>();
        let main_tid = unsafe { GetCurrentThreadId() };
        MenuEvent::set_event_handler(Some(move |event| {
            let _ = menu_tx.send(event);
            wake_main_thread(main_tid);
        }));

        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(&initial_status)
            .with_icon(initial_icon)
            .build()
            .map_err(|e| format!("failed to create tray icon: {e}"))?;

        log::info!(
            "Tray icon initialized (mascot: {}, hotkey: {}, microphones: {})",
            cfg.appearance.mascot.slug(),
            cfg.hotkey.label(),
            initial_mic_count
        );

        Ok(Self {
            tray_icon,
            icons: RefCell::new(icons),
            status_item,
            settings_item,
            replacements_item,
            history_submenu,
            history_options,
            history_clear_item,
            mascot_options,
            insertion_options,
            always_visible_item,
            autostart_item,
            test_anim_item,
            mic_submenu,
            mic_options,
            mic_refresh_item,
            selected_mic: RefCell::new(cfg.microphone.clone()),
            lang_options,
            strip_period_item,
            strip_ellipsis_item,
            sound_item,
            open_data_item,
            exit_item,
            menu_rx,
            wake_rx,
            last_status: Cell::new(EngineStatus::Idle),
            current_hotkey: Cell::new(cfg.hotkey),
            data_dir,
        })
    }

    /// Runs the main Win32 message loop until `Выход` / `RequestExit` (`PostQuitMessage(0)`).
    pub fn run_event_loop(&self, engine: &DictatorEngine) {
        self.drain_wake_messages();

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                if msg.hwnd.0.is_null() && msg.message == WM_APP_TRAY_WAKE {
                    self.drain_wake_messages();
                    self.drain_menu_events(engine);
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                self.drain_wake_messages();
                self.drain_menu_events(engine);
            }
        }
    }

    fn drain_wake_messages(&self) {
        let mut latest_status = None;
        let mut latest_config = None;
        let mut latest_history = None;
        let mut latest_mics = None;
        let mut exit_requested = false;

        while let Ok(msg) = self.wake_rx.try_recv() {
            match msg {
                TrayWakeMsg::Status(status) => latest_status = Some(status),
                TrayWakeMsg::ConfigChanged(cfg) => latest_config = Some(cfg),
                TrayWakeMsg::History(entries) => latest_history = Some(entries),
                TrayWakeMsg::Microphones(devices) => latest_mics = Some(devices),
                TrayWakeMsg::RequestExit => exit_requested = true,
            }
        }

        if exit_requested {
            log::info!("Exit requested via callback");
            unsafe {
                PostQuitMessage(0);
            }
            return;
        }

        let mut mascot_changed = false;
        let mut hotkey_changed = false;
        if let Some(cfg) = latest_config {
            hotkey_changed = cfg.hotkey != self.current_hotkey.get();
            self.current_hotkey.set(cfg.hotkey);
            *self.selected_mic.borrow_mut() = cfg.microphone.clone();
            mascot_changed = self.apply_config_update(&cfg);
        }

        if let Some(entries) = latest_history {
            if let Err(err) = rebuild_history_submenu(
                &self.history_submenu,
                &self.history_options,
                &self.history_clear_item,
                &entries,
            ) {
                log::warn!("Failed to rebuild tray history submenu: {err}");
            }
        }

        if let Some(devices) = latest_mics {
            let selected = self.selected_mic.borrow().clone();
            if let Err(err) = rebuild_mic_submenu(
                &self.mic_submenu,
                &self.mic_options,
                &self.mic_refresh_item,
                &devices,
                selected.as_deref(),
            ) {
                log::warn!("Failed to rebuild tray mic submenu: {err}");
            }
        }

        let mut status_changed = false;
        if let Some(status) = latest_status {
            if status != self.last_status.get() {
                self.last_status.set(status);
                status_changed = true;
            }
        }

        if status_changed || hotkey_changed {
            let text = status_text(self.last_status.get(), self.current_hotkey.get());
            self.status_item.set_text(&text);
            if let Err(err) = self.tray_icon.set_tooltip(Some(&text)) {
                log::warn!("Failed to update tray tooltip: {err}");
            }
        }

        if mascot_changed || status_changed {
            let status = self.last_status.get();
            let icon = self.icons.borrow().for_status(status).clone();
            if let Err(err) = self.tray_icon.set_icon(Some(icon)) {
                log::warn!("Failed to update tray icon: {err}");
            }
        }
    }

    fn apply_config_update(&self, cfg: &AppConfig) -> bool {
        for opt in &self.mascot_options {
            let checked = cfg.appearance.custom_mascot_pack.is_none() && opt.kind == cfg.appearance.mascot;
            opt.item.set_checked(checked);
        }
        for opt in &self.insertion_options {
            opt.item.set_checked(opt.mode == cfg.insertion_mode);
        }
        self.always_visible_item
            .set_checked(cfg.appearance.always_visible_idle);
        self.autostart_item.set_checked(cfg.autostart);
        for opt in self.mic_options.borrow().iter() {
            opt.item.set_checked(opt.device_name == cfg.microphone);
        }
        for opt in &self.lang_options {
            opt.item.set_checked(opt.mode == cfg.lang_mode);
        }
        self.strip_period_item
            .set_checked(cfg.strip_trailing_period);
        self.strip_ellipsis_item
            .set_checked(cfg.strip_trailing_ellipsis);
        self.sound_item.set_checked(cfg.sound_enabled);

        let current_mascot = self.icons.borrow().mascot;
        if cfg.appearance.mascot != current_mascot {
            match TrayIcons::generate(cfg.appearance.mascot) {
                Ok(new_icons) => {
                    *self.icons.borrow_mut() = new_icons;
                    return true;
                }
                Err(err) => {
                    log::warn!("Failed to regenerate tray icons: {err}");
                }
            }
        }
        false
    }

    fn drain_menu_events(&self, engine: &DictatorEngine) {
        while let Ok(event) = self.menu_rx.try_recv() {
            let id = &event.id;

            if id == self.settings_item.id() {
                engine.handle_hud_command(HudCommand::OpenSettings);
                continue;
            }

            if id == self.replacements_item.id() {
                engine.handle_hud_command(HudCommand::OpenReplacementsFile);
                continue;
            }

            let clicked_history_id = self
                .history_options
                .borrow()
                .iter()
                .find(|opt| opt.item.id() == id)
                .map(|opt| opt.id);
            if let Some(entry_id) = clicked_history_id {
                if let Err(err) = engine.copy_history_item(entry_id) {
                    log::warn!("Failed to copy history item {entry_id}: {err}");
                }
                continue;
            }

            let clear_clicked = self
                .history_clear_item
                .borrow()
                .as_ref()
                .is_some_and(|item| item.id() == id);
            if clear_clicked {
                engine.clear_history();
                continue;
            }

            if let Some(clicked_idx) = self.mascot_options.iter().position(|opt| opt.item.id() == id) {
                for (idx, opt) in self.mascot_options.iter().enumerate() {
                    opt.item.set_checked(idx == clicked_idx);
                }
                let mut appearance = engine.current_config().appearance;
                appearance.mascot = self.mascot_options[clicked_idx].kind;
                appearance.custom_mascot_pack = None;
                if let Err(err) = engine.update_appearance(appearance) {
                    log::error!("Failed to set mascot: {err}");
                }
                continue;
            }

            if let Some(clicked_idx) = self
                .insertion_options
                .iter()
                .position(|opt| opt.item.id() == id)
            {
                for (idx, opt) in self.insertion_options.iter().enumerate() {
                    opt.item.set_checked(idx == clicked_idx);
                }
                let mode = self.insertion_options[clicked_idx].mode;
                if let Err(err) = engine.set_insertion_mode(mode) {
                    log::error!("Failed to set insertion_mode: {err}");
                }
                continue;
            }

            if id == self.always_visible_item.id() {
                let mut appearance = engine.current_config().appearance;
                appearance.always_visible_idle = self.always_visible_item.is_checked();
                if let Err(err) = engine.update_appearance(appearance) {
                    log::error!("Failed to set always_visible_idle: {err}");
                }
                continue;
            }

            if id == self.autostart_item.id() {
                let checked = self.autostart_item.is_checked();
                if let Err(err) = engine.set_autostart(checked) {
                    log::error!("Failed to set autostart: {err}");
                }
                continue;
            }

            if id == self.test_anim_item.id() {
                engine.trigger_test_animation();
                continue;
            }

            let refresh_clicked = self
                .mic_refresh_item
                .borrow()
                .as_ref()
                .is_some_and(|item| item.id() == id);
            if refresh_clicked {
                let _ = engine.refresh_microphones();
                continue;
            }

            let clicked_mic = {
                let opts = self.mic_options.borrow();
                if let Some(clicked_idx) = opts.iter().position(|opt| opt.item.id() == id) {
                    for (idx, opt) in opts.iter().enumerate() {
                        opt.item.set_checked(idx == clicked_idx);
                    }
                    Some(opts[clicked_idx].device_name.clone())
                } else {
                    None
                }
            };
            if let Some(selected) = clicked_mic {
                *self.selected_mic.borrow_mut() = selected.clone();
                if let Err(err) = engine.set_microphone(selected) {
                    log::error!("Failed to set microphone: {err}");
                }
                continue;
            }

            if let Some(clicked_idx) = self.lang_options.iter().position(|opt| opt.item.id() == id) {
                for (idx, opt) in self.lang_options.iter().enumerate() {
                    opt.item.set_checked(idx == clicked_idx);
                }
                let mode = self.lang_options[clicked_idx].mode;
                if let Err(err) = engine.set_lang_mode(mode) {
                    log::error!("Failed to set language mode: {err}");
                }
                continue;
            }

            if id == self.strip_period_item.id() {
                let checked = self.strip_period_item.is_checked();
                if let Err(err) = engine.set_strip_trailing_period(checked) {
                    log::error!("Failed to set strip_trailing_period: {err}");
                }
                continue;
            }

            if id == self.strip_ellipsis_item.id() {
                let checked = self.strip_ellipsis_item.is_checked();
                if let Err(err) = engine.set_strip_trailing_ellipsis(checked) {
                    log::error!("Failed to set strip_trailing_ellipsis: {err}");
                }
                continue;
            }

            if id == self.sound_item.id() {
                let checked = self.sound_item.is_checked();
                if let Err(err) = engine.set_sound_enabled(checked) {
                    log::error!("Failed to set sound_enabled: {err}");
                }
                continue;
            }

            if id == self.open_data_item.id() {
                open_data_directory(&self.data_dir);
                continue;
            }

            if id == self.exit_item.id() {
                log::info!("Exit requested from tray menu");
                unsafe {
                    PostQuitMessage(0);
                }
            }
        }
    }
}

fn rebuild_history_submenu(
    submenu: &Submenu,
    options_cell: &RefCell<Vec<HistoryOption>>,
    clear_item_cell: &RefCell<Option<MenuItem>>,
    entries: &[HistoryEntry],
) -> Result<(), String> {
    while submenu.remove_at(0).is_some() {}
    options_cell.borrow_mut().clear();
    *clear_item_cell.borrow_mut() = None;

    if entries.is_empty() {
        let empty_item = MenuItem::new("(Пусто)", false, None);
        submenu
            .append(&empty_item)
            .map_err(|e| format!("failed to append empty history item: {e}"))?;
        return Ok(());
    }

    let mut new_opts = Vec::with_capacity(entries.len().min(18));
    for entry in entries.iter().take(18) {
        let label = format_history_label(&entry.text);
        let item = MenuItem::new(label, true, None);
        submenu
            .append(&item)
            .map_err(|e| format!("failed to append history item: {e}"))?;
        new_opts.push(HistoryOption { id: entry.id, item });
    }

    let sep = PredefinedMenuItem::separator();
    let clear_item = MenuItem::new("Очистить историю", true, None);
    submenu
        .append_items(&[&sep, &clear_item])
        .map_err(|e| format!("failed to append history clear item: {e}"))?;

    *options_cell.borrow_mut() = new_opts;
    *clear_item_cell.borrow_mut() = Some(clear_item);
    Ok(())
}

fn rebuild_mic_submenu(
    submenu: &Submenu,
    options_cell: &RefCell<Vec<MicOption>>,
    refresh_item_cell: &RefCell<Option<MenuItem>>,
    devices: &[String],
    selected_mic: Option<&str>,
) -> Result<(), String> {
    while submenu.remove_at(0).is_some() {}
    options_cell.borrow_mut().clear();
    *refresh_item_cell.borrow_mut() = None;

    let mut new_opts = Vec::with_capacity(devices.len() + 2);
    let default_mic_item = CheckMenuItem::new("По умолчанию", true, selected_mic.is_none(), None);
    submenu
        .append(&default_mic_item)
        .map_err(|e| format!("failed to append default mic item: {e}"))?;
    new_opts.push(MicOption {
        device_name: None,
        item: default_mic_item,
    });

    let mut listed: Vec<String> = devices.to_vec();
    if let Some(saved) = selected_mic {
        if !listed.iter().any(|d| d == saved) {
            listed.push(saved.to_string());
        }
    }

    for dev in listed {
        let checked = selected_mic == Some(dev.as_str());
        let label = dev.replace('&', "&&");
        let item = CheckMenuItem::new(label, true, checked, None);
        submenu
            .append(&item)
            .map_err(|e| format!("failed to append mic item: {e}"))?;
        new_opts.push(MicOption {
            device_name: Some(dev),
            item,
        });
    }

    let sep = PredefinedMenuItem::separator();
    let refresh_item = MenuItem::new("Обновить список", true, None);
    submenu
        .append_items(&[&sep, &refresh_item])
        .map_err(|e| format!("failed to append mic refresh item: {e}"))?;

    *options_cell.borrow_mut() = new_opts;
    *refresh_item_cell.borrow_mut() = Some(refresh_item);
    Ok(())
}

pub(crate) fn open_data_directory(dir: &Path) {
    if let Err(err) = fs::create_dir_all(dir) {
        log::warn!("Failed to create directory {}: {err}", dir.display());
    }
    let dir_hstring = HSTRING::from(dir.as_os_str());
    let verb = HSTRING::from("open");
    let res = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(verb.as_ptr()),
            PCWSTR(dir_hstring.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) <= 32 {
        log::warn!(
            "ShellExecuteW failed for {}, falling back to explorer.exe",
            dir.display()
        );
        let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_distinct_rgba_tray_icons_for_all_mascots_and_statuses() {
        let mut idle_buffers = Vec::new();
        for &mascot in MascotKind::all() {
            let icons = TrayIcons::generate(mascot).expect("generate tray icons");
            let _ = icons.for_status(EngineStatus::Idle);
            let _ = icons.for_status(EngineStatus::ListeningHold);
            let _ = icons.for_status(EngineStatus::ListeningLocked);
            let _ = icons.for_status(EngineStatus::Processing);
            let _ = icons.for_status(EngineStatus::Error);

            let idle_rgba = render_mascot_rgba(mascot, BadgeKind::Idle);
            let listen_rgba = render_mascot_rgba(mascot, BadgeKind::Listening);
            let proc_rgba = render_mascot_rgba(mascot, BadgeKind::Processing);
            let err_rgba = render_mascot_rgba(mascot, BadgeKind::Error);

            assert_eq!(idle_rgba.len(), 32 * 32 * 4);
            assert_ne!(idle_rgba, listen_rgba);
            assert_ne!(idle_rgba, proc_rgba);
            assert_ne!(idle_rgba, err_rgba);
            assert_ne!(listen_rgba, proc_rgba);
            idle_buffers.push((mascot, idle_rgba));
        }

        for i in 0..idle_buffers.len() {
            for j in (i + 1)..idle_buffers.len() {
                assert_ne!(
                    idle_buffers[i].1, idle_buffers[j].1,
                    "mascots {:?} and {:?} must have distinct tray icons",
                    idle_buffers[i].0, idle_buffers[j].0
                );
            }
        }
    }

    #[test]
    fn status_labels_cover_all_variants_and_hotkeys() {
        let all = [
            EngineStatus::Idle,
            EngineStatus::ListeningHold,
            EngineStatus::ListeningLocked,
            EngineStatus::Processing,
            EngineStatus::Error,
        ];
        for st in all {
            assert!(!status_text(st, HotkeyKind::RightAlt).is_empty());
        }
        assert_eq!(
            status_text(EngineStatus::Idle, HotkeyKind::RightAlt),
            "awoo — Готов (Right Alt)"
        );
        assert_eq!(
            status_text(EngineStatus::Idle, HotkeyKind::MouseX1),
            "awoo — Готов (Mouse 4)"
        );
    }

    #[test]
    fn format_history_label_truncates_normalizes_and_escapes_ampersands() {
        assert_eq!(format_history_label("  Привет\nмир & всё  "), "Привет мир && всё");
        let long = "а".repeat(60);
        let formatted = format_history_label(&long);
        assert_eq!(formatted.chars().count(), HISTORY_LABEL_MAX_CHARS + 1);
        assert!(formatted.ends_with('…'));
    }
}
