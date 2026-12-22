//! IPC event names shared with the frontend, and the sink the network loops emit
//! through. The loops only see `EventSink`, so they compile and test without Tauri.

pub const EVT_T3_STATE: &str = "t3:state";
pub const EVT_T3_EVENT: &str = "t3:event";
pub const EVT_T3_DISMISS: &str = "t3:dismiss";
pub const EVT_HUD_CONFIG: &str = "hud:config";
pub const EVT_HUD_ACTION: &str = "hud:action";
pub const EVT_HUD_HOVER: &str = "hud:hover";

pub trait EventSink: Send + Sync + 'static {
    fn emit_value(&self, event: &str, payload: serde_json::Value);
}

/// Serializes `payload` and emits it; a value that cannot be encoded is dropped with a log line.
pub fn emit<S: serde::Serialize>(sink: &dyn EventSink, event: &str, payload: &S) {
    match serde_json::to_value(payload) {
        Ok(v) => sink.emit_value(event, v),
        Err(e) => eprintln!("pulse: cannot encode {event}: {e}"),
    }
}

#[cfg(test)]
pub mod test_sink {
    use super::EventSink;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct RecordingSink {
        pub events: Mutex<Vec<(String, serde_json::Value)>>,
    }

    impl RecordingSink {
        pub fn named(&self, name: &str) -> Vec<serde_json::Value> {
            self.events.lock().unwrap().iter().filter(|(n, _)| n == name).map(|(_, v)| v.clone()).collect()
        }
    }

    impl EventSink for RecordingSink {
        fn emit_value(&self, event: &str, payload: serde_json::Value) {
            self.events.lock().unwrap().push((event.to_string(), payload));
        }
    }
}
