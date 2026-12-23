use std::collections::HashMap;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::state::AppState;

#[derive(Clone, Debug)]
pub struct RealtimeEvent {
    pub event: String,
    pub data: Value,
}

#[derive(Clone)]
pub struct Realtime {
    sender: broadcast::Sender<RealtimeEvent>,
}

impl Realtime {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(256);
        Self { sender }
    }

    pub fn publish(&self, event: &str, data: Value) {
        let _ = self.sender.send(RealtimeEvent {
            event: event.to_string(),
            data,
        });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<RealtimeEvent> {
        self.sender.subscribe()
    }

    pub fn restart_clients(&self) {
        self.publish("__immich_disconnect", Value::Null);
    }
}

pub async fn socket_io(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(_query): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    let maintenance_authenticated = crate::maintenance::authenticated_username(&state, &headers)
        .await
        .ok()
        .flatten()
        .is_some();
    ws.on_upgrade(move |socket| handle_socket(socket, state, maintenance_authenticated))
}

async fn handle_socket(socket: WebSocket, state: AppState, maintenance_authenticated: bool) {
    let (mut sender, mut receiver) = socket.split();
    let sid = uuid::Uuid::new_v4().simple().to_string();
    let open_packet = json!({
        "sid": sid,
        "upgrades": [],
        "pingInterval": 25000,
        "pingTimeout": 20000,
        "maxPayload": 1000000
    });
    if sender
        .send(Message::Text(format!("0{open_packet}").into()))
        .await
        .is_err()
    {
        return;
    }

    let mut events = state.realtime.subscribe();
    let mut connected = false;

    loop {
        tokio::select! {
            message = receiver.next() => {
                let Some(Ok(message)) = message else { break };
                match message {
                    Message::Text(text) => {
                        let text: &str = &text;
                        if text == "2" {
                            if sender.send(Message::Text("3".into())).await.is_err() {
                                break;
                            }
                        } else if text == "40" {
                            connected = true;
                            let ack = format!("40{{\"sid\":\"{sid}\"}}");
                            if sender.send(Message::Text(ack.into())).await.is_err() {
                                break;
                            }
                            let version_payload = json!([
                                "on_server_version",
                                crate::routes_server::version_payload()
                            ])
                            .to_string();
                            let _ = sender
                                .send(Message::Text(format!("42{version_payload}").into()))
                                .await;
                            if let Ok(status) = crate::maintenance::current_status(
                                &state,
                                maintenance_authenticated,
                            )
                            .await
                            {
                                let payload = json!(["MaintenanceStatusV1", status]).to_string();
                                let _ = sender
                                    .send(Message::Text(format!("42{payload}").into()))
                                    .await;
                            }
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            event = events.recv(), if connected => {
                match event {
                    Ok(event) => {
                        if event.event == "__immich_disconnect" {
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            break;
                        }
                        let data = if event.event == "MaintenanceStatusV1" && !maintenance_authenticated {
                            crate::maintenance::public_status(event.data)
                        } else {
                            event.data
                        };
                        let payload = json!([event.event, data]).to_string();
                        if sender.send(Message::Text(format!("42{payload}").into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}
