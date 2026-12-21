//! Exercise the embedded release bundle and real IPC in a private webview.
//! No config file, live connections, single-instance lock or tray.
use super::*;
use std::time::Duration;

// Only the hidden test app registers these fixtures. No audio, keyboard
// or clipboard calls are made while testing the fallback to a T3 draft.
#[tauri::command]
fn sample_tap(app: AppHandle) {
    for action in ["press", "release"] {
        app.emit("voice:hotkey", json!({ "action": action })).unwrap();
    }
}

#[tauri::command]
fn voice_begin() {}

#[tauri::command]
fn voice_end() -> Value { json!({ "durationMs": 1500 }) }

#[tauri::command]
fn voice_transcribe() -> Value { json!({ "text": "Open, uh, T3 Code." }) }

#[tauri::command]
fn voice_deliver(destination: String, text: String) -> Result<String, String> {
    if destination == "auto" && text == "Open T3 Code." {
        Ok("copied".into())
    } else {
        Err("Unexpected test transcript or destination".into())
    }
}

// A normal smoke test never launches another application. Both variables
// must be supplied to exercise the real desktop handoff on a known thread.
#[tauri::command]
fn sample_notice(app: AppHandle, state: State<'_, AppState>, handoff: bool) -> bool {
    let target = std::env::var("PULSE_TEST_ENVIRONMENT")
        .ok()
        .zip(std::env::var("PULSE_TEST_THREAD").ok());
    let id = match (handoff, target) {
        (true, Some((env, thread))) => {
            state.t3.set_environment(env, Some("Test server".into()));
            thread
        }
        (true, None) => return false,
        (false, _) => "test".into(),
    };
    let before = json!({"status":"running"});
    let after = json!({"status":"completed","id":id,"title":"Build check"});
    let event = t3_model::transition_events(&before, &after).remove(0);
    app.emit(events::EVT_T3_EVENT, event).unwrap();
    if !handoff {
        let approval = json!({
            "status":"waiting","id":"second","title":"Publish check",
            "pendingRuntimeRequest":{"id":"g1", "kind":"approval"}
        });
        let review = t3_model::transition_events(&before, &approval).remove(0);
        app.emit(events::EVT_T3_EVENT, review).unwrap();
        // Simulate a missed transition. Only the running thread's shell
        // snapshot announces its asynchronous question.
        let mut store = t3_model::ShellStore::default();
        store.apply(&json!({"kind":"snapshot","snapshot":{"threads":[{
            "id":"ask","title":"Question while running","status":"running",
            "pendingRuntimeRequest":{"id":"async-1","kind":"user_input","blocking":false}
        }]}}));
        app.emit(events::EVT_T3_STATE, json!({
            "connected":true,"paired":true,"projects":[],"threads":store.summaries(None)
        })).unwrap();
    }
    true
}

#[tauri::command]
fn sample_activity(app: AppHandle) {
    let now = chrono::Utc::now().to_rfc3339();
    let sample = json!({
        "connected": true, "paired": true,
        "projects": [{"id":"project","title":"Sample Project","icon":{"kind":"monogram","color":"violet","glyph":"SP"}}],
        "environmentLabel": "Test server",
        "threads": [{
            "projectId": "project", "projectTitle": "Sample Project", "provider":"codex",
            "pullRequest":{"label":"+2","state":"open"}, "issue":"42",
            "id": "test", "title": "Build check", "status": "running",
            "group":{"id":"test-group","name":"Release","icon":{"kind":"lucide","glyph":"activity","color":"blue"}},
            "section":"open","running": true, "waiting": false, "workingSince": now, "updatedAt": now
        }, {
            "id":"runner","title":"In progress","section":"working","projectId":"project",
            "running":true,"waiting":false,"status":"running","workingSince":now,"updatedAt":now
        }, {
            "id":"settled","title":"Closed example","section":"settled","projectId":"project",
            "running":false,"waiting":false,"status":"completed","updatedAt":now
        }]
    });
    app.emit(events::EVT_HUD_HOVER, json!({ "inside": true }))
        .unwrap();
    app.emit(events::EVT_T3_STATE, sample).unwrap();
    emit_action(&app, "open_card");
}

#[tauri::command]
async fn check_motion(
    window: WebviewWindow,
    samples: usize,
    duration: String,
    reduced: bool,
) -> Result<(), String> {
    eprintln!(
        "Webview opening: {samples} distinct outlines, duration {duration}, reduced={reduced}"
    );
    #[cfg(target_os = "linux")]
    {
        if !window.is_visible().unwrap_or(false) || (!reduced && samples < 3) {
            return Err("WebKit failed to animate the card".into());
        }
    }
    #[cfg(windows)]
    {
        if window.is_visible().unwrap_or(true) {
            return Err("The test window must remain hidden".into());
        }
        let monitor = window.current_monitor().map_err(|e| e.to_string())?.ok_or("No test monitor")?;
        let work = monitor.work_area();
        let pointer = (work.position.x + 4, work.position.y + work.size.height as i32 / 2);
        let mut previewed = false;
        let sample = async {
            let start = std::time::Instant::now();
            let mut positions = std::collections::BTreeSet::new();
            while start.elapsed() < geometry::DOCK_DURATION {
                tokio::time::sleep(Duration::from_millis(12)).await;
                if let Ok(p) = window.outer_position() {
                    positions.insert((p.x, p.y));
                }
            }
            positions.len()
        };
        let drag = window_ctrl::follow_pointer(&window, Edge::Bottom, (0.0, 0.0), false,
            |elapsed| Some((pointer, elapsed < geometry::DOCK_DURATION + Duration::from_millis(45))),
            |edge| previewed = edge == Edge::Left);
        let (result, count) = tokio::join!(drag, sample);
        let (_, edge) = result?;
        if !previewed || edge != Edge::Left || window.outer_position().map_err(|e| e.to_string())?.x != work.position.x {
            return Err("Hidden window did not snap to the expected edge.".into());
        }
        eprintln!("Native dock: {count} distinct positions");
        if count < 3 {
            return Err("Windows skipped the docking animation".into());
        }
    }
    Ok(())
}

#[tauri::command]
fn smoke_finished(app: AppHandle) {
    app.exit(0);
}

#[tauri::command]
fn smoke_failed(app: AppHandle, reason: String) {
    eprintln!("Webview smoke failed: {reason}");
    app.exit(1);
}

#[test]
#[ignore = "requires a fresh frontend and WebView2 or a private Linux X11 display"]
fn embedded_hud() {
    install_crypto_provider();
    let mut ctx = tauri::tauri_build_context!();
    ctx.config_mut().identifier.push_str(".smoke");
    let window = &mut ctx.config_mut().app.windows[0];
    window.visible = cfg!(target_os = "linux");
    window.always_on_top = false;
    window.focus = false;
    let config = config::StoredConfig {
        t3_base_url: "http://127.0.0.1:1".into(),
        t3_bearer_token: Some("synthetic".into()),
        ..Default::default()
    };
    let app = tauri::Builder::default()
        .any_thread()
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(VoiceKey::default())
        .manage(voice_audio::VoiceAudio::default())
        .manage(voice::VoiceEngine::default())
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            config: Arc::new(ConfigStore::new(None, config)),
            t3: Arc::new(T3Shared::new()),
            win: Arc::new(WindowCtrl::new()),
        })
        .setup(|app| {
            #[cfg(windows)]
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetWindowLongPtrW, GWL_EXSTYLE, WS_EX_TRANSPARENT,
            };
            voice_key::init(app.handle());
            assert!(hud_menu(app.handle())?.get("quit").is_some());
            #[cfg(windows)]
            {
                let window = app.get_webview_window(MAIN_LABEL).unwrap();
                let state = app.state::<AppState>();
                let ctrl = &state.win;
                for edge in [Edge::Top, Edge::Left, Edge::Right, Edge::Bottom] {
                    window_ctrl::snap_window_edge(app.handle(), ctrl, &state.config, edge)?;
                    let monitor = window.current_monitor()?.expect("test monitor");
                    let work = monitor.work_area();
                    let pos = window.outer_position()?;
                    let size = window.inner_size()?;
                    let dx = pos.x - work.position.x;
                    let dy = pos.y - work.position.y;
                    let span_x = work.size.width as i32 - size.width as i32;
                    let span_y = work.size.height as i32 - size.height as i32;
                    let error_twice = if edge.vertical() {
                        2 * dy - span_y
                    } else {
                        2 * dx - span_x
                    };
                    assert_eq!(error_twice, 0, "{edge:?} is off center");
                    match edge {
                        Edge::Top => assert_eq!(dy, 0),
                        Edge::Bottom => assert_eq!(dy, span_y),
                        Edge::Left => assert_eq!(dx, 0),
                        Edge::Right => assert_eq!(dx, span_x),
                    }
                    eprintln!("{edge:?} center error: {} px", f64::from(error_twice) / 2.0);
                }
                let hwnd = window.hwnd()?.0;
                for ignore in [true, false] {
                    ctrl.apply_ignore(&window, ignore);
                    // SAFETY: this live window owns the handle for the entire check.
                    let flags = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
                    assert_eq!(flags as u32 & WS_EX_TRANSPARENT != 0, ignore);
                    assert!(!window.is_visible()?);
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            voice_key::voice_shortcut_ready,
            voice_key::voice_get_shortcut,
            voice_key::voice_set_shortcut,
            voice_key::voice_capture_shortcut,
            voice_models::voice_models,
            voice_audio::voice_mics,
            voice::voice_nano_ready,
            voice::voice_cancel,
            sample_tap,
            voice_begin,
            voice_end,
            voice_transcribe,
            voice_deliver,
            t3_thread_choices,
            voice::voice_unload,
            get_initial_state,
            set_hit_rect,
            sample_activity,
            sample_notice,
            open_t3_thread,
            check_motion,
            smoke_failed,
            smoke_finished
        ])
        .on_page_load(|view, load| {
            if load.event() == tauri::webview::PageLoadEvent::Finished {
                view.eval(include_str!("../../tests/webview-smoke.js"))
                    .unwrap();
            }
        })
        .build(ctx)
        .unwrap();
    let handle = app.handle().clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(30));
        handle.exit(2);
    });
    assert_eq!(app.run_return(|_, _| {}), 0);
}
