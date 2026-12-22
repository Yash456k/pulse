//! Pulse backend (Tauri v2).
//!
//! Module map:
//! - `config`        stored vs public config, atomic persistence, change watchers
//! - `events`        IPC event names + the `EventSink` the loops emit through
//! - `geometry`      hit testing and snapping math (pure)
//! - `t3_model`      T3 protocol frames, pairing parsing, shell store, status events (pure)
//! - `t3_client`     T3 pairing, WebSocket shell loop, prompt sends
//! - `window_ctrl`   click-through loop, pill drag, edge snapping (Tauri)

pub mod config;
pub mod events;
pub mod geometry;
pub mod t3_client;
pub mod t3_model;
mod voice;
mod voice_key;
use voice_key::*;
mod voice_audio;
#[cfg(windows)]
mod mic_names;
#[cfg(windows)]
mod playback;
mod voice_endpoint;
mod voice_models;
mod voice_pauses;
pub mod window_ctrl;

use std::sync::Arc;

use serde::Serialize;
use serde_json::{json, Value};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Runtime, State, WebviewWindow, WindowEvent};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
use tauri_plugin_opener::OpenerExt;

use crate::config::{ConfigStore, PublicHudConfig};
use crate::events::{EventSink, EVT_HUD_ACTION, EVT_HUD_CONFIG};
use crate::geometry::{Edge, HitRect};
use crate::t3_client::{SendPromptResult, T3Shared};
use crate::t3_model::T3StatePayload;
use crate::window_ctrl::{WindowCtrl, MAIN_LABEL};

pub struct AppState {
    pub config: Arc<ConfigStore>,
    pub t3: Arc<T3Shared>,
    pub win: Arc<WindowCtrl>,
}

/// Routes the network loops' events to the webview.
struct AppSink<R: Runtime>(AppHandle<R>);

impl<R: Runtime> EventSink for AppSink<R> {
    fn emit_value(&self, event: &str, payload: Value) {
        if let Err(e) = self.0.emit(event, payload) {
            eprintln!("pulse: emit {event} failed: {e}");
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitialState {
    pub config: PublicHudConfig,
    pub t3: T3StatePayload,
}

fn emit_config<R: Runtime>(app: &AppHandle<R>, cfg: &PublicHudConfig) {
    let _ = app.emit(EVT_HUD_CONFIG, cfg);
}

fn emit_action<R: Runtime>(app: &AppHandle<R>, action: &str) {
    if let Some(state) = app.try_state::<AppState>() {
        match action {
            "collapse" => state.win.note_collapsed(),
            "toggle" | "open_card" | "quick_command" => state.win.note_expanded(),
            _ => {}
        }
    }
    let _ = app.emit(EVT_HUD_ACTION, json!({ "action": action }));
}

fn show_main<R: Runtime>(app: &AppHandle<R>, focus: bool) {
    if let Some(w) = app.get_webview_window(MAIN_LABEL) {
        if w.is_minimized().unwrap_or(false) {
            let _ = w.unminimize();
        }
        if !w.is_visible().unwrap_or(false) {
            let _ = w.show();
            if let Some(state) = app.try_state::<AppState>() {
                state.win.clear_ignore_cache();
            }
        }
        if focus {
            let _ = w.set_focus();
        }
    }
}

fn toggle_visibility<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window(MAIN_LABEL) {
        if w.is_visible().unwrap_or(false) {
            let _ = w.hide();
        } else {
            show_main(app, false);
        }
    }
}

// ------------------------------------------------------------------ commands

#[tauri::command]
fn get_initial_state(state: State<'_, AppState>) -> InitialState {
    InitialState { config: state.config.public(), t3: state.t3.state(&state.config) }
}

#[tauri::command]
fn set_hit_rect(window: WebviewWindow, state: State<'_, AppState>, rect: Option<HitRect>, expanded: bool, preserve_focus: Option<bool>, notice: Option<bool>) {
    let preserve = preserve_focus.unwrap_or(false);
    #[cfg(windows)]
    let cleared_noactivate = window_ctrl::preserve_voice_focus(&window, preserve);
    #[cfg(target_os = "linux")]
    window_ctrl::preserve_voice_focus(&window, preserve);
    #[cfg(target_os = "macos")]
    let _ = preserve;
    if notice == Some(true) { window_ctrl::raise_notice(&window); }
    #[cfg(windows)]
    if cleared_noactivate && expanded && !preserve && notice != Some(true) && window.is_visible().unwrap_or(false) {
        let _ = window.set_focus();
    }
    state.win.set_hit_rect(rect, expanded);
}

#[tauri::command]
async fn start_pill_drag(
    app: AppHandle, window: WebviewWindow, state: State<'_, AppState>, reduced_motion: bool,
    grab: Option<(f64, f64)>,
) -> Result<(), String> {
    window_ctrl::start_pill_drag(&window, &state.win, &state.config, reduced_motion, grab.unwrap_or_default(), |cfg| emit_config(&app, cfg)).await
}

#[tauri::command]
fn show_hud_menu(window: WebviewWindow, state: State<'_, AppState>) -> Result<(), String> {
    let _menu_guard = state.win.begin_menu(&window);
    let menu = hud_menu(window.app_handle()).map_err(|e| e.to_string())?;
    window.popup_menu(&menu).map_err(|e| e.to_string())
}

#[tauri::command]
async fn t3_pair(
    app: AppHandle,
    state: State<'_, AppState>,
    input: String,
    server_url: Option<String>,
) -> Result<PublicHudConfig, String> {
    let fallback = server_url.unwrap_or_else(|| state.config.snapshot().t3_base_url);
    let (base, token) = t3_model::parse_pairing_input(&input, &fallback);
    if token.is_empty() {
        return Err("Paste a complete T3 pairing link or enter a pairing code.".into());
    }
    if base.trim().is_empty() {
        return Err("Enter the server URL for this code or paste a full T3 pairing link.".into());
    }
    let base = config::normalize_base_url(&base)?;
    let access = t3_client::exchange_pairing_token(state.t3.http(), &base, &token).await?;
    let (cfg, _) = state.config.update(|c| {
        if c.t3_base_url != base {
            c.pinned_thread_id = None;
        }
        c.t3_base_url = base.clone();
        c.t3_bearer_token = Some(access);
    })?;
    emit_config(&app, &cfg);
    Ok(cfg)
}

#[tauri::command]
fn t3_thread_choices(state: State<'_, AppState>) -> Vec<t3_model::ThreadChoice> {
    if !state.config.snapshot().is_paired() { return Vec::new(); }
    state.t3.thread_choices()
}

/// User submissions and the opt-in automatic new thread destination.
#[tauri::command]
async fn t3_send_prompt(
    state: State<'_, AppState>,
    text: String,
    thread_id: Option<String>,
    create_new: Option<bool>,
) -> Result<SendPromptResult, String> {
    Ok(state.t3.send_prompt(&state.config, &text, thread_id.as_deref(), create_new.unwrap_or(false)).await)
}

#[tauri::command]
async fn open_t3_thread(app: AppHandle, state: State<'_, AppState>, thread_id: String) -> Result<(), String> {
    let url = state.t3.desktop_thread_url(&state.config, &thread_id).await?;
    app.opener().open_url(url, None::<&str>)
        .map_err(|_| "Could not open T3 Code. Launch the desktop app and try again.".to_string())
}

// ------------------------------------------------------------------ tray + shortcuts

fn snap_from_menu<R: Runtime>(app: &AppHandle<R>, edge: Edge) {
    let state = app.state::<AppState>();
    match window_ctrl::snap_window_edge(app, &state.win, &state.config, edge) {
        Ok(cfg) => emit_config(app, &cfg),
        Err(e) => eprintln!("pulse: snap failed: {e}"),
    }
}

fn hud_menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let item = |id: &str, label: &str| MenuItem::with_id(app, id, label, true, None::<&str>);
    let toggle = item("toggle", "Toggle")?;
    let show_hide = item("show_hide", "Show / Hide")?;
    let top = item("snap_top", "Snap Top")?;
    let bottom = item("snap_bottom", "Snap Bottom")?;
    let left = item("snap_left", "Snap Left")?;
    let right = item("snap_right", "Snap Right")?;
    let unlink = item("unlink", "Unlink T3")?;
    let quit = item("quit", "Quit")?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    Menu::with_items(app, &[
        &toggle, &show_hide, &sep1, &top, &bottom, &left, &right, &sep2, &unlink, &quit,
    ])
}

fn build_tray<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let menu = hud_menu(app)?;
    let mut builder = TrayIconBuilder::with_id("pulse-tray")
        .tooltip("Pulse")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                let app = tray.app_handle();
                show_main(app, true);
                emit_action(app, "toggle");
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

fn toggle_shortcut() -> Shortcut {
    Shortcut::new(Some(Modifiers::ALT), Code::Space)
}

fn quick_command_shortcut() -> Shortcut {
    Shortcut::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::Space)
}

#[tauri::command]
fn quit_pulse(app: AppHandle) {
    app.exit(0);
}

// The shortcut intentionally leaves focus in the destination window. Watch
// Escape only during a dictation started outside the widget.
#[cfg(windows)]
fn watch_voice_cancel<R: Runtime>(app: AppHandle<R>) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    tauri::async_runtime::spawn(async move {
        let start = std::time::Instant::now();
        let mut last_busy = None;
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(32)).await;
            let audio = app.state::<voice_audio::VoiceAudio>();
            let engine = app.state::<voice::VoiceEngine>();
            let busy = audio.is_recording() || engine.busy();
            // End of capture and start of recognition are separate IPC calls.
            if busy {
                last_busy = Some(std::time::Instant::now());
            } else if last_busy.map_or(start.elapsed().as_secs() >= 2, |t| t.elapsed().as_millis() >= 500) {
                break;
            }
            // SAFETY: Takes a virtual key code only. No keyboard events are recorded.
            if unsafe { GetAsyncKeyState(VK_ESCAPE as i32) } < 0 {
                let _ = app.emit("voice:hotkey", json!({"action":"cancel"}));
                engine.interrupt();
                // Signal this capture now. The ordered frontend cancel command
                // joins it; a detached cancellation could abort the next take.
                audio.signal_abort();
                break;
            }
        }
    });
}

fn handle_voice<R: Runtime>(app: &AppHandle<R>, pressed: bool) {
    let key = app.state::<VoiceKey>();
    if key.held.swap(pressed, std::sync::atomic::Ordering::AcqRel) == pressed {return;}
    if pressed {
        let audio = app.state::<voice_audio::VoiceAudio>();
        if !audio.is_recording() && !app.state::<voice::VoiceEngine>().busy() {
            audio.remember_target();
            show_main(app, false);
            #[cfg(windows)]
            watch_voice_cancel(app.clone());
        }
    }
    let action = if pressed { "press" } else { "release" };
    let _ = app.emit("voice:hotkey", json!({"action":action}));
}

fn handle_shortcut<R: Runtime>(app: &AppHandle<R>, shortcut: &Shortcut, state: ShortcutState) {
    let Some(voice) = app.state::<VoiceKey>().route(shortcut) else { return; };
    if voice {
        handle_voice(app, state == ShortcutState::Pressed);
        return;
    }
    if state != ShortcutState::Pressed {
        return;
    }
    let action = if *shortcut == quick_command_shortcut() {
        "quick_command"
    } else if *shortcut == toggle_shortcut() {
        "toggle"
    } else {
        return;
    };
    show_main(app, true);
    emit_action(app, action);
}

fn register_shortcuts<R: Runtime>(app: &AppHandle<R>) {
    voice_key::init(app);
    for (shortcut, label) in [(toggle_shortcut(), "Alt+Space"), (quick_command_shortcut(), "Alt+Shift+Space")] {
        if let Err(e) = app.global_shortcut().register(shortcut) {
            eprintln!("pulse: warning: could not register {label} ({e}); continuing without it");
        }
    }
}

// ------------------------------------------------------------------ entry point

/// rustls 0.23 needs a process-wide crypto provider. We pick ring on purpose: aws-lc-rs
/// (the post-quantum default) needs CMake + NASM and breaks the Linux -> MSVC cross build.
/// rustls 0.23.48 marked ring's provider deprecated only because it lacks PQ key exchange;
/// classic X25519/P-256 TLS 1.2/1.3 is exactly what the Tailscale endpoints speak.
#[allow(deprecated)]
fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub fn run() {
    #[cfg(windows)]
    if playback::helper_requested() { return; }
    install_crypto_provider();

    tauri::Builder::default()
        .manage(VoiceKey::default())
        .manage(voice_audio::VoiceAudio::default())
        .manage(voice::VoiceEngine::default())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app, true);
            emit_action(app, "open_card");
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| handle_shortcut(app, shortcut, event.state))
                .build(),
        )
        .on_menu_event(|app, event| match event.id.as_ref() {
            "toggle" => {
                show_main(app, true);
                emit_action(app, "toggle");
            }
            "show_hide" => toggle_visibility(app),
            "snap_top" => snap_from_menu(app, Edge::Top),
            "snap_bottom" => snap_from_menu(app, Edge::Bottom),
            "snap_left" => snap_from_menu(app, Edge::Left),
            "snap_right" => snap_from_menu(app, Edge::Right),
            "unlink" => match app.state::<AppState>().config.update(|c| {
                c.t3_bearer_token = None;
                c.pinned_thread_id = None;
            }) {
                Ok((cfg, _)) => emit_config(app, &cfg),
                Err(e) => eprintln!("pulse: unlink failed: {e}"),
            },
            "quit" => app.exit(0),
            _ => {}
        })
        .setup(|app| {
            let handle = app.handle().clone();
            let mut ready = app.state::<voice::VoiceEngine>().readiness();
            let ui = handle.clone();
            tauri::async_runtime::spawn(async move {
                while ready.changed().await.is_ok() {
                    let warm = *ready.borrow_and_update();
                    let _ = ui.emit("voice:nano-ready", warm);
                }
            });
            let config = Arc::new(ConfigStore::load_default());
            let state = AppState {
                t3: Arc::new(T3Shared::new()),
                win: Arc::new(WindowCtrl::new()),
                config,
            };
            let sink: Arc<dyn EventSink> = Arc::new(AppSink(handle.clone()));

            tauri::async_runtime::spawn(t3_client::run_t3_loop(
                Arc::clone(&state.t3),
                Arc::clone(&sink),
                Arc::clone(&state.config),
                state.config.subscribe_t3(),
            ));
            tauri::async_runtime::spawn(window_ctrl::run_hit_test_loop(handle.clone(), Arc::clone(&state.win)));

            let config = Arc::clone(&state.config);
            let win = Arc::clone(&state.win);
            app.manage(state);

            window_ctrl::restore_position(&handle, &win, &config);
            show_main(&handle, !config.snapshot().is_paired());
            if let Err(e) = build_tray(&handle) {
                eprintln!("pulse: warning: tray icon unavailable ({e})");
            }
            register_shortcuts(&handle);
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != MAIN_LABEL {
                return;
            }
            match event {
                WindowEvent::Moved(_) => {
                    if let Some(state) = window.try_state::<AppState>() {
                        state.win.note_moved();
                    }
                }
                WindowEvent::ScaleFactorChanged { .. } => {
                    if let Some(state) = window.try_state::<AppState>() {
                        if let Some(webview) = window.app_handle().get_webview_window(MAIN_LABEL) {
                            if let Some(cfg) = window_ctrl::resnap_after_dpi_change(&webview, &state.win, &state.config) {
                                emit_config(window.app_handle(), &cfg);
                            }
                        }
                    }
                }
                WindowEvent::Focused(true) => {
                    if let Some(state) = window.try_state::<AppState>() {
                        state.win.note_expanded();
                    }
                }
                WindowEvent::Focused(false) => {
                    if window.try_state::<AppState>().map_or(true, |s| !s.win.suppress_blur_collapse()) {
                        emit_action(window.app_handle(), "collapse");
                    }
                }
                WindowEvent::CloseRequested { .. } => {
                    window.app_handle().exit(0);
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            voice_key::voice_shortcut_ready,
            voice_key::voice_get_shortcut,
            voice_key::voice_set_shortcut,
            voice_key::voice_capture_shortcut,
            quit_pulse,
            voice_models::voice_models,
            voice_audio::voice_mics,
            voice_models::voice_download,
            voice_models::voice_cancel_download,
            voice_audio::voice_begin,
            voice_audio::voice_end,
            voice_audio::voice_deliver,
            voice::voice_nano_ready,
            voice::voice_cancel,
            voice::voice_transcribe,
            voice::voice_unload,
            get_initial_state,
            set_hit_rect,
            start_pill_drag,
            show_hud_menu,
            t3_pair,
            t3_thread_choices,
            t3_send_prompt,
            open_t3_thread,
        ])
        .run(tauri::tauri_build_context!())
        .expect("error while running Pulse");
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod webview_smoke;
