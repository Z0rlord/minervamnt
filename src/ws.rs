//! NUT-17: WebSocket subscriptions at `/v1/ws`.
//!
//! Wallets subscribe with JSON-RPC `subscribe` commands for quote state
//! (bolt11/bolt12 mint and melt quotes) and proof state (NUT-07). The mint
//! first sends the current state of each subscribed object, then every
//! later change as a `subscribe` notification.

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::Response;
use serde_json::{json, Value};
use std::collections::HashMap;

use crate::api::AppState;
use crate::types::*;

/// `GET /v1/ws` upgrade handler.
pub async fn ws_upgrade(ws: WebSocketUpgrade, State(b): State<AppState>) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, b))
}

struct Subscription {
    kind: String,
    filters: Vec<String>,
}

async fn handle_socket(mut socket: WebSocket, backend: AppState) {
    let mut subs: HashMap<String, Subscription> = HashMap::new();
    let mut events = backend.subscribe_events();

    loop {
        tokio::select! {
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        for out in handle_request(&text, &backend, &mut subs).await {
                            if socket.send(Message::Text(out.into())).await.is_err() {
                                return;
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => return,
                    Some(Ok(_)) => {} // ping/pong/binary: nothing to do
                    Some(Err(_)) => return,
                }
            }
            event = events.recv() => {
                let Ok(event) = event else { continue }; // lagged: drop
                let matching: Vec<String> = subs
                    .iter()
                    .filter(|(_, s)| s.kind == event.kind && s.filters.iter().any(|f| *f == event.filter))
                    .map(|(id, _)| id.clone())
                    .collect();
                for sub_id in matching {
                    let note = notification(&sub_id, event.payload.clone());
                    if socket.send(Message::Text(note.into())).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

/// Handle one JSON-RPC request; returns the messages to send back (the
/// response, then the current-state notifications for a new subscription).
async fn handle_request(
    text: &str,
    backend: &AppState,
    subs: &mut HashMap<String, Subscription>,
) -> Vec<String> {
    let req: WsRequest = match serde_json::from_str(text) {
        Ok(r) => r,
        Err(_) => return vec![error_response(Value::Null, -32700, "parse error")],
    };
    match req.method.as_str() {
        "subscribe" => {
            let params: WsSubscribeParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(e) => return vec![error_response(req.id.into(), -32602, &e.to_string())],
            };
            if !WS_KINDS.contains(&params.kind.as_str()) {
                return vec![error_response(
                    req.id.into(),
                    -32602,
                    &format!("unknown subscription kind: {}", params.kind),
                )];
            }
            subs.insert(
                params.sub_id.clone(),
                Subscription {
                    kind: params.kind.clone(),
                    filters: params.filters.clone(),
                },
            );
            let mut out = vec![ok_response(req.id, &params.sub_id)];
            // The mint MUST first send the current state of each subscribed
            // object. Unknown ids are skipped: the subscription stays live
            // and notifies on the first later change.
            for filter in &params.filters {
                if let Some(payload) = current_state(backend, &params.kind, filter).await {
                    out.push(notification(&params.sub_id, payload));
                }
            }
            out
        }
        "unsubscribe" => {
            let params: WsUnsubscribeParams = match serde_json::from_value(req.params.clone()) {
                Ok(p) => p,
                Err(e) => return vec![error_response(req.id.into(), -32602, &e.to_string())],
            };
            subs.remove(&params.sub_id);
            vec![ok_response(req.id, &params.sub_id)]
        }
        other => vec![error_response(
            req.id.into(),
            -32601,
            &format!("unknown method: {other}"),
        )],
    }
}

/// Current state of one subscribed object, as the notification payload.
async fn current_state(backend: &AppState, kind: &str, filter: &str) -> Option<Value> {
    match kind {
        "proof_state" => {
            let resp = backend
                .check_state(CheckStateRequest {
                    ys: vec![filter.to_string()],
                })
                .await
                .ok()?;
            resp.states.into_iter().next().map(|s| json!(s))
        }
        "bolt11_mint_quote" => backend.get_mint_quote(filter).await.ok().map(|r| json!(r)),
        "bolt11_melt_quote" => backend.get_melt_quote(filter).await.ok().map(|r| json!(r)),
        "bolt12_mint_quote" => backend
            .get_mint_quote_bolt12(filter)
            .await
            .ok()
            .map(|r| json!(r)),
        "bolt12_melt_quote" => backend
            .get_melt_quote_bolt12(filter)
            .await
            .ok()
            .map(|r| json!(r)),
        _ => None,
    }
}

fn ok_response(id: i64, sub_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "result": { "status": "OK", "subId": sub_id },
        "id": id,
    })
    .to_string()
}

fn error_response(id: Value, code: i64, message: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "error": { "code": code, "message": message },
        "id": id,
    })
    .to_string()
}

fn notification(sub_id: &str, payload: Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "subscribe",
        "params": { "subId": sub_id, "payload": payload },
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ark_client::MockArkClient;
    use crate::blind_signer::build_blind_signer;
    use crate::mint_backend::MintBackend;
    use crate::pol::PolLedger;
    use crate::receipts::{ReceiptSigner, ReceiptStore};
    use crate::spent_store::SpentSecretStore;
    use crate::vtxo_inventory::VtxoInventory;
    use crate::AppConfig;
    use std::sync::Arc;

    fn test_backend() -> Arc<MintBackend> {
        let config: AppConfig = toml::from_str(include_str!("../config.toml")).expect("config");
        let ark = Arc::new(MockArkClient::new(config.ark.default_vtxo_expiry));
        let signer = build_blind_signer(&config.signatory).expect("signer");
        Arc::new(MintBackend::new(
            config,
            ark,
            signer,
            VtxoInventory::open_in_memory().unwrap(),
            PolLedger::open_in_memory().unwrap(),
            SpentSecretStore::open_in_memory().unwrap(),
            ReceiptStore::open_in_memory().unwrap(),
            ReceiptSigner::dev(),
            None,
        ))
    }

    #[tokio::test]
    async fn subscribe_sends_ok_then_current_state() {
        let b = test_backend();
        let quote = b
            .mint_quote(MintQuoteBolt11Request {
                amount: 64,
                unit: "sat".into(),
                description: None,
                pubkey: None,
            })
            .await
            .unwrap();

        let mut subs = HashMap::new();
        let req = json!({
            "jsonrpc": "2.0",
            "method": "subscribe",
            "params": {
                "kind": "bolt11_mint_quote",
                "subId": "sub-1",
                "filters": [quote.quote],
            },
            "id": 0,
        })
        .to_string();
        let out = handle_request(&req, &b, &mut subs).await;
        assert_eq!(out.len(), 2);
        let ack: Value = serde_json::from_str(&out[0]).unwrap();
        assert_eq!(ack["result"]["status"], "OK");
        assert_eq!(ack["result"]["subId"], "sub-1");
        let note: Value = serde_json::from_str(&out[1]).unwrap();
        assert_eq!(note["method"], "subscribe");
        assert_eq!(note["params"]["subId"], "sub-1");
        assert_eq!(note["params"]["payload"]["quote"], quote.quote);
        assert_eq!(note["params"]["payload"]["state"], "PAID");

        // Unknown quote: subscription accepted, no initial notification.
        let req = json!({
            "jsonrpc": "2.0",
            "method": "subscribe",
            "params": { "kind": "bolt11_mint_quote", "subId": "sub-2", "filters": ["nope"] },
            "id": 1,
        })
        .to_string();
        let out = handle_request(&req, &b, &mut subs).await;
        assert_eq!(out.len(), 1);

        // Unknown kind is rejected.
        let req = json!({
            "jsonrpc": "2.0",
            "method": "subscribe",
            "params": { "kind": "bogus", "subId": "sub-3", "filters": [] },
            "id": 2,
        })
        .to_string();
        let out = handle_request(&req, &b, &mut subs).await;
        let err: Value = serde_json::from_str(&out[0]).unwrap();
        assert_eq!(err["error"]["code"], -32602);

        // Unsubscribe acks and drops the subscription.
        let req = json!({
            "jsonrpc": "2.0",
            "method": "unsubscribe",
            "params": { "subId": "sub-1" },
            "id": 3,
        })
        .to_string();
        let out = handle_request(&req, &b, &mut subs).await;
        let ack: Value = serde_json::from_str(&out[0]).unwrap();
        assert_eq!(ack["result"]["status"], "OK");
        assert!(!subs.contains_key("sub-1"));
        assert!(subs.contains_key("sub-2"));
    }

    #[tokio::test]
    async fn state_changes_emit_events_with_full_payloads() {
        let b = test_backend();
        let mut rx = b.subscribe_events();

        let quote = b
            .mint_quote(MintQuoteBolt11Request {
                amount: 8,
                unit: "sat".into(),
                description: None,
                pubkey: None,
            })
            .await
            .unwrap();
        let ev = rx.recv().await.unwrap();
        assert_eq!(ev.kind, "bolt11_mint_quote");
        assert_eq!(ev.filter, quote.quote);
        assert_eq!(ev.payload["state"], "PAID");

        // Issuing flips the quote to ISSUED with a fresh event.
        b.mint(MintBolt11Request {
            quote: quote.quote.clone(),
            outputs: vec![BlindedMessage {
                amount: 8,
                id: KEYSET_ID.to_string(),
                b: "02blinded".into(),
            }],
            signature: None,
        })
        .await
        .unwrap();
        let ev = rx.recv().await.unwrap();
        assert_eq!(ev.kind, "bolt11_mint_quote");
        assert_eq!(ev.payload["state"], "ISSUED");

        // A swap emits a SPENT proof state keyed by the input's Y.
        let y = SpentSecretStore::y_of("ws-secret").unwrap();
        b.swap(SwapRequest {
            inputs: vec![Proof {
                amount: 1,
                id: KEYSET_ID.to_string(),
                secret: "ws-secret".into(),
                c: "02sig".into(),
            }],
            outputs: vec![BlindedMessage {
                amount: 1,
                id: KEYSET_ID.to_string(),
                b: "02blinded-x".into(),
            }],
        })
        .await
        .unwrap();
        let ev = rx.recv().await.unwrap();
        assert_eq!(ev.kind, "proof_state");
        assert_eq!(ev.filter, y);
        assert_eq!(ev.payload["state"], "SPENT");
        assert_eq!(ev.payload["Y"], y);
    }
}
